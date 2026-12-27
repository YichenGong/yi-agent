use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use serde::Deserialize;

/// 清单解析失败的原因。
#[derive(Debug)]
pub enum ManifestError {
    Json(serde_json::Error),
    EmptyName,
    EmptyCommand,
    EmptySwitchKey,
}

impl std::fmt::Display for ManifestError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ManifestError::Json(error) => write!(f, "invalid manifest json: {error}"),
            ManifestError::EmptyName => write!(f, "manifest needs a non-empty name"),
            ManifestError::EmptyCommand => write!(f, "manifest needs a non-empty command"),
            ManifestError::EmptySwitchKey => write!(f, "manifest needs a non-empty switch_key"),
        }
    }
}

impl std::error::Error for ManifestError {}

/// 一个被托管进程的声明。字段皆通用，不含任何插件语义。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SupervisorManifest {
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
    pub switch_key: String,
    pub restart_backoff_ms: u64,
    pub restart_backoff_max_ms: u64,
    /// Whether turning the switch off should stop this process. Defaults to
    /// `true`.
    ///
    /// This used to carry the opposite advice: a process serving a query
    /// channel was told to set `false`, because stopping it would remove the
    /// only channel able to turn the switch back on ("a one-way door"). That
    /// assumed the host only ever flipped switches **through the plugin**.
    ///
    /// It no longer holds, for either kind of switch. A `flags.json` switch is
    /// written by the host itself (`flags/set`), which needs no running plugin.
    /// A project-level `preferences.json` switch is written by
    /// `yi-agent kanban on|off` (or by the plugin) and is likewise readable
    /// without the process being up. So a plugin may -- and, when its whole
    /// point is to stop, should -- set `true`. Set `false` only when the
    /// process genuinely must outlive its own switch, and say why in a comment.
    ///
    /// Note the ordering with [`Self::always_on`]: `always_on` decides whether
    /// the supervisor *starts* this process at all, and an `always_on` manifest
    /// never reaches the `stop_when_disabled` branch. Keeping the process alive
    /// across a pause is then the job of the process itself, not of this flag.
    pub stop_when_disabled: bool,
    /// Socket this process can be queried on, if it serves one. Generic: the
    /// field names no plugin and the daemon attaches no meaning to the answers.
    /// `None` means "not queryable", so an older manifest keeps loading.
    pub query_socket: Option<String>,
    /// Whether this process drives conversations: the host asks it (via the
    /// plugin query channel) for the next generic session action to perform.
    /// Generic on purpose -- it names no plugin and the host attaches no
    /// meaning to the action's contents beyond `launch`/`append`/`null`.
    /// Defaults to `false`, so an older manifest keeps loading.
    ///
    /// The default is enforced where the JSON is actually read, on
    /// [`RawManifest::session_driver`]; this struct is not itself a serde type.
    pub session_driver: bool,
    /// 是否无条件启用，不依赖 `flags.json` 与 `build_kind == "dev"`。
    /// 默认 `false`，只有已转正为默认功能的内建组件才设为 `true`。
    pub always_on: bool,
}

const DEFAULT_BACKOFF_MS: u64 = 1000;
const DEFAULT_BACKOFF_MAX_MS: u64 = 30_000;

/// A manifest that predates `stop_when_disabled` keeps the historical meaning:
/// off means stopped.
fn default_stop_when_disabled() -> bool {
    true
}

#[derive(Debug, Deserialize)]
struct RawManifest {
    name: String,
    command: String,
    #[serde(default)]
    args: Vec<String>,
    switch_key: String,
    restart_backoff_ms: Option<u64>,
    restart_backoff_max_ms: Option<u64>,
    #[serde(default = "default_stop_when_disabled")]
    stop_when_disabled: bool,
    query_socket: Option<String>,
    #[serde(default)]
    session_driver: bool,
    #[serde(default)]
    always_on: bool,
}

impl SupervisorManifest {
    pub fn parse(json: &str) -> Result<Self, ManifestError> {
        let raw: RawManifest = serde_json::from_str(json).map_err(ManifestError::Json)?;
        if raw.name.is_empty() {
            return Err(ManifestError::EmptyName);
        }
        if raw.command.is_empty() {
            return Err(ManifestError::EmptyCommand);
        }
        if raw.switch_key.is_empty() {
            return Err(ManifestError::EmptySwitchKey);
        }
        Ok(Self {
            name: raw.name,
            command: raw.command,
            args: raw.args,
            switch_key: raw.switch_key,
            restart_backoff_ms: raw.restart_backoff_ms.unwrap_or(DEFAULT_BACKOFF_MS),
            restart_backoff_max_ms: raw.restart_backoff_max_ms.unwrap_or(DEFAULT_BACKOFF_MAX_MS),
            stop_when_disabled: raw.stop_when_disabled,
            query_socket: raw.query_socket,
            session_driver: raw.session_driver,
            always_on: raw.always_on,
        })
    }

    /// 展开查询 socket 的占位符，并按**socket 通道**的规则做长度回退。未声明 → `None`。
    ///
    /// 深路径下直接拼接会超过 `sun_path` 上限，进程根本 bind 不上，调用方就会一直
    /// 答「服务不可用」。规则是哈希**展开后的直接路径**（不是目录），前缀
    /// `plugin-`：插件侧的 `yi-agent-kanban-ipc::socket::plugin_socket_for` 用
    /// 同一套规则，两边拿到同一个字符串才谈得上互通。
    ///
    /// `sun_path` 是 Unix 的地址长度上限；Windows 上路径会被映射到 Named Pipe，
    /// 长度不构成约束，因此限额只在 Unix 上施加（与插件侧 `cfg!(unix)` 一致）。
    pub fn query_socket_path(
        &self,
        workdir: &Path,
        state_dir: &Path,
        runtime_dir: &Path,
    ) -> Option<Result<PathBuf, SocketPathTooLong>> {
        let raw = self.query_socket.as_ref()?;
        let expanded = PathBuf::from(
            raw.replace("{workdir}", &workdir.to_string_lossy())
                .replace("{state_dir}", &state_dir.to_string_lossy())
                .replace("{runtime_dir}", &runtime_dir.to_string_lossy()),
        );
        Some(resolve_plugin_socket(&expanded))
    }

    /// 展开 `{workdir}` / `{state_dir}` / `{runtime_dir}` 占位。
    pub fn expand_args(&self, workdir: &Path, state_dir: &Path, runtime_dir: &Path) -> Vec<String> {
        let expand = |arg: &str| {
            arg.replace("{workdir}", &workdir.to_string_lossy())
                .replace("{state_dir}", &state_dir.to_string_lossy())
                .replace("{runtime_dir}", &runtime_dir.to_string_lossy())
        };
        self.args.iter().map(|arg| expand(arg)).collect()
    }
}

/// 查询 socket 回退后仍超长。
///
/// 与插件侧 `yi-agent-kanban-ipc::socket::SocketPathError` 是同一件事的两份
/// 实现——插件零 `yi-agent-*` 依赖，规则只能各自手写，靠跨端一致性测试锁住。
#[derive(Debug)]
pub struct SocketPathTooLong {
    pub path: String,
    pub limit: usize,
}

impl std::fmt::Display for SocketPathTooLong {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "query socket path is {} bytes after fallback, over the {}-byte limit: {}",
            self.path.len(),
            self.limit,
            self.path
        )
    }
}

impl std::error::Error for SocketPathTooLong {}

/// `sun_path` 上限（不含结尾 NUL）。与插件侧同值。
pub const MAX_SOCKET_PATH_BYTES: usize = 103;

/// 插件通道的 socket 规则：直通 → `$TMPDIR/plugin-<sha256(直接路径)[..16]>.sock` → 报错。
///
/// **不要**把它和 `yi-agent-store::ipc::socket_path_for` 合并：后者是 daemon 自己的
/// socket，前缀 `yi-agent-`、哈希 `runtime_dir`，用途不同。
fn resolve_plugin_socket(direct: &Path) -> Result<PathBuf, SocketPathTooLong> {
    // `sun_path` is a Unix address limit. On Windows the path is mapped onto
    // a Named Pipe by hashing, so its length is not a binding constraint.
    resolve_plugin_socket_for_platform(cfg!(unix), direct, &std::env::temp_dir())
}

/// 共用内核：`enforce_unix_limit` 为假时不施加任何长度约束，直接路径原样返回。
///
/// 与插件侧 `yi-agent-kanban-ipc::socket::plugin_socket_for` 的 `cfg!(unix)`
/// 判据一致；做成参数就能在任意平台上测到两条分支。
fn resolve_plugin_socket_for_platform(
    enforce_unix_limit: bool,
    direct: &Path,
    temp_dir: &Path,
) -> Result<PathBuf, SocketPathTooLong> {
    if !enforce_unix_limit || direct.as_os_str().len() <= MAX_SOCKET_PATH_BYTES {
        return Ok(direct.to_path_buf());
    }

    let digest = Sha256::digest(direct.as_os_str().as_encoded_bytes());
    let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    let fallback = temp_dir.join(format!("plugin-{}.sock", &hex[..16]));

    if fallback.as_os_str().len() > MAX_SOCKET_PATH_BYTES {
        return Err(SocketPathTooLong {
            path: fallback.display().to_string(),
            limit: MAX_SOCKET_PATH_BYTES,
        });
    }
    Ok(fallback)
}

/// 读清单目录：目录缺失→空；单个文件坏→跳过并记 warning（绝不 panic）。
/// 结果按 `name` 排序，保证调用方看到稳定的顺序。
pub fn load_manifests(dir: &Path) -> Vec<SupervisorManifest> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut manifests = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        match std::fs::read_to_string(&path) {
            Ok(text) => match SupervisorManifest::parse(&text) {
                Ok(manifest) => manifests.push(manifest),
                Err(error) => tracing::warn!(
                    path = %path.display(),
                    %error,
                    "skipping malformed supervisor manifest"
                ),
            },
            Err(error) => tracing::warn!(
                path = %path.display(),
                %error,
                "could not read supervisor manifest"
            ),
        }
    }
    manifests.sort_by(|left, right| left.name.cmp(&right.name));
    manifests
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    const SAMPLE: &str = r#"{
        "name": "demo",
        "command": "demo-bin",
        "args": ["--state", "{state_dir}", "--root", "{workdir}", "--rt", "{runtime_dir}"],
        "switch_key": "demo_on",
        "restart_backoff_ms": 500,
        "restart_backoff_max_ms": 4000
    }"#;

    #[test]
    fn a_manifest_parses_with_all_fields() {
        let manifest = SupervisorManifest::parse(SAMPLE).unwrap();
        assert_eq!(manifest.name, "demo");
        assert_eq!(manifest.command, "demo-bin");
        assert_eq!(manifest.switch_key, "demo_on");
        assert_eq!(manifest.restart_backoff_ms, 500);
        assert_eq!(manifest.restart_backoff_max_ms, 4000);
        // 缺省保持历史语义：开关关闭即停止。只有显式声明才改。
        assert!(
            manifest.stop_when_disabled,
            "没有该字段的旧清单必须仍按「关即停」处理"
        );
    }

    #[test]
    fn always_on_defaults_to_false_and_can_be_opted_in() {
        let default_json = r#"{"name":"m","command":"c","args":[],"switch_key":"k"}"#;
        let parsed = SupervisorManifest::parse(default_json).unwrap();
        assert!(!parsed.always_on, "always_on must default to false");

        let opt_in_json =
            r#"{"name":"m","command":"c","args":[],"switch_key":"k","always_on":true}"#;
        let parsed = SupervisorManifest::parse(opt_in_json).unwrap();
        assert!(parsed.always_on);
    }

    #[test]
    fn a_manifest_can_declare_that_it_survives_being_disabled() {
        // 声明查询通道的进程要能在开关关闭时继续运行，否则没人能把它打开。
        let json = r#"{"name":"m","command":"c","args":[],"switch_key":"k",
            "stop_when_disabled": false}"#;
        let manifest = SupervisorManifest::parse(json).unwrap();
        assert!(!manifest.stop_when_disabled);
    }

    #[test]
    fn placeholders_expand_to_the_given_directories() {
        let manifest = SupervisorManifest::parse(SAMPLE).unwrap();
        let args = manifest.expand_args(
            Path::new("/proj"),
            Path::new("/proj/.yi-agent/board"),
            Path::new("/proj/.yi-agent/runtime"),
        );
        assert_eq!(
            args,
            vec![
                "--state",
                "/proj/.yi-agent/board",
                "--root",
                "/proj",
                "--rt",
                "/proj/.yi-agent/runtime",
            ]
        );
    }

    #[test]
    fn defaults_apply_when_optional_fields_are_absent() {
        let json = r#"{"name":"m","command":"c","args":[],"switch_key":"k"}"#;
        let manifest = SupervisorManifest::parse(json).unwrap();
        assert_eq!(manifest.restart_backoff_ms, 1000);
        assert_eq!(manifest.restart_backoff_max_ms, 30000);
    }

    #[test]
    fn a_manifest_missing_a_required_field_is_rejected() {
        let json = r#"{"name":"m","args":[],"switch_key":"k"}"#;
        assert!(SupervisorManifest::parse(json).is_err());
    }

    #[test]
    fn load_manifests_skips_broken_files_and_sorts_by_name() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("b.json"), SAMPLE.replace("demo", "b")).unwrap();
        std::fs::write(dir.path().join("a.json"), SAMPLE.replace("demo", "a")).unwrap();
        std::fs::write(dir.path().join("broken.json"), "{ not json").unwrap();
        let names: Vec<String> = load_manifests(dir.path())
            .into_iter()
            .map(|m| m.name)
            .collect();
        assert_eq!(names, vec!["a".to_string(), "b".to_string()]);
    }

    #[test]
    fn a_missing_directory_yields_no_manifests() {
        assert!(load_manifests(Path::new("/definitely/not/here")).is_empty());
    }

    #[test]
    fn a_declared_query_socket_expands_its_placeholders() {
        let manifest = SupervisorManifest::parse(
            r#"{"name":"demo","command":"c","args":[],"switch_key":"k",
                "query_socket":"{state_dir}/demo.sock"}"#,
        )
        .unwrap();
        assert_eq!(
            manifest
                .query_socket_path(
                    Path::new("/proj"),
                    Path::new("/proj/.yi-agent/state"),
                    Path::new("/proj/.yi-agent/runtime"),
                )
                .expect("declared")
                .expect("short path stays"),
            std::path::PathBuf::from("/proj/.yi-agent/state/demo.sock")
        );
    }

    /// 读宿主与看板共用的 socket 契约（**与看板 `socket.rs` 是同一份文件**，
    /// 位于 `yi-agent-rs/kanban/contract/plugin-socket.json`）。
    ///
    /// 运行时读取而非 `include_str!`：看得是「两侧文件是否一致」，不是宿主的
    /// 构建前提；文件缺失就跳过，不把这条对照测试变成 supervisors 的编译依赖。
    fn contract() -> Option<String> {
        let path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../kanban/contract/plugin-socket.json");
        std::fs::read_to_string(path).ok()
    }

    fn contract_str(contract: &str, key: &str) -> String {
        let needle = format!("\"{key}\": \"");
        let start = contract.find(&needle).expect("contract key") + needle.len();
        contract[start..].split('"').next().unwrap().to_string()
    }

    fn contract_usize(contract: &str, key: &str) -> usize {
        let needle = format!("\"{key}\": ");
        let start = contract.find(&needle).expect("contract key") + needle.len();
        contract[start..]
            .split(|c: char| !c.is_ascii_digit())
            .next()
            .unwrap()
            .parse()
            .unwrap()
    }

    #[test]
    fn the_query_socket_matches_the_shared_contract() {
        let Some(contract) = contract() else {
            return; // 宿主单独 checkout：没有插件目录，无从对照。
        };
        // 契约里的模板与目录，还原出插件会去 bind 的直接路径。
        let template = contract_str(&contract, "query_socket_template");
        let state_dir = contract_str(&contract, "state_dir");
        let expanded = template.replace("{state_dir}", &state_dir);
        assert_eq!(
            expanded,
            contract_str(&contract, "expected_direct_path"),
            "契约自相矛盾：模板展开后应等于 expected_direct_path"
        );

        let manifest = SupervisorManifest::parse(&format!(
            r#"{{"name":"example-plugin","command":"c","args":[],"switch_key":"k",
                "query_socket":"{template}"}}"#
        ))
        .unwrap();

        let socket = manifest
            .query_socket_path(
                Path::new("/proj"),
                Path::new(&state_dir),
                Path::new("/proj/.yi-agent/runtime"),
            )
            .expect("declared")
            .expect("resolves");

        // 限额关闭（非 Unix）时原样返回直接路径。
        let expanded_path = PathBuf::from(&expanded);
        assert_eq!(
            resolve_plugin_socket_for_platform(false, &expanded_path, &std::env::temp_dir())
                .expect("no limit applies off Unix"),
            expanded_path,
            "限额关闭时长路径必须原样保留"
        );

        if cfg!(unix) {
            assert!(socket.as_os_str().len() <= contract_usize(&contract, "max_socket_path_bytes"));
            assert_eq!(socket.parent().unwrap(), std::env::temp_dir());
            assert_eq!(
                socket.file_name().unwrap().to_string_lossy(),
                contract_str(&contract, "expected_fallback_file_name"),
                "宿主转发表与插件将用不同的名字：这条路修了等于没修"
            );
        } else {
            // Windows：Named Pipe 不受 `sun_path` 限制，与插件侧一样原样返回。
            assert_eq!(
                socket, expanded_path,
                "非 Unix 上宿主与插件都必须原样使用直接路径"
            );
        }
    }

    /// 两条分支都能在任意平台上测到：限额开 → 回退到 `$TMPDIR/plugin-<hash>.sock`；
    /// 限额关（Windows）→ 直接路径原样返回。与插件侧 `resolve_for_platform` 同构。
    #[test]
    fn the_platform_limit_controls_whether_a_long_path_falls_back() {
        let direct = PathBuf::from(contract_str(
            &contract().expect("contract file is present"),
            "expected_direct_path",
        ));
        assert!(
            direct.as_os_str().len() > MAX_SOCKET_PATH_BYTES,
            "precondition: 直接路径必须越界"
        );

        // 短 temp dir 才能让回退结果落在 103 字节内（macOS 的 `$TMPDIR` 很长）。
        #[cfg(unix)]
        let temp = tempfile::Builder::new()
            .prefix("ms")
            .tempdir_in("/tmp")
            .unwrap();
        #[cfg(not(unix))]
        let temp = tempfile::tempdir().unwrap();
        let short_temp = temp.path();

        let with_limit = resolve_plugin_socket_for_platform(true, &direct, short_temp)
            .expect("fallback fits under short temp");
        assert_ne!(with_limit, direct);
        assert_eq!(with_limit.parent().unwrap(), short_temp);
        assert!(with_limit.as_os_str().len() <= MAX_SOCKET_PATH_BYTES);
        assert!(
            with_limit
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("plugin-")
        );

        let without_limit = resolve_plugin_socket_for_platform(false, &direct, short_temp)
            .expect("no limit applies off Unix");
        assert_eq!(without_limit, direct, "限额关闭时长路径必须原样保留");
    }

    #[test]
    fn a_manifest_without_a_query_socket_still_loads() {
        // Old manifests predate the field; loading them must not start failing.
        let manifest = SupervisorManifest::parse(SAMPLE).unwrap();
        assert_eq!(manifest.query_socket, None);
        assert!(
            manifest
                .query_socket_path(Path::new("/w"), Path::new("/s"), Path::new("/r"))
                .is_none()
        );
    }

    #[test]
    fn session_driver_defaults_to_false_for_a_manifest_without_the_field() {
        let json = r#"{
            "name": "demo",
            "command": "/bin/demo",
            "args": [],
            "switch_key": "demo",
            "restart_backoff_ms": 1000,
            "restart_backoff_max_ms": 30000,
            "stop_when_disabled": false
        }"#;
        let manifest = SupervisorManifest::parse(json).unwrap();
        assert!(!manifest.session_driver);
    }

    #[test]
    fn session_driver_is_read_when_present() {
        let json = r#"{
            "name": "demo",
            "command": "/bin/demo",
            "args": [],
            "switch_key": "demo",
            "restart_backoff_ms": 1000,
            "restart_backoff_max_ms": 30000,
            "stop_when_disabled": false,
            "session_driver": true
        }"#;
        let manifest = SupervisorManifest::parse(json).unwrap();
        assert!(manifest.session_driver);
    }
}
