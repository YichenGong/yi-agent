//! 通用假插件：一个能区分「自述」与「正常运行」的测试替身。
//!
//! 这里**不引用本 crate 的任何类型**，所以 `yi-agent-runtime` 的源码级测试可以
//! 通过 `#[path]` 直接复用同一份文件，而不必给 supervisors 开一个生产测试 API。
//!
//! 每个项目一个临时目录：目录消失就是所有 helper 进程的回收 backstop。
//!
//! 两条 verb 分工：`manifest` / `hold` 由 `/bin/sh` 外壳直接做完（见
//! [`SHELL_TEMPLATE`]，自述是热路径，不该每次冷启动 `python3`），只有 `run`
//! 仍然落到 [`HELPER`] 去监听 query socket。

#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

/// 假插件的行为脚本（**只剩 `run` 走这里**）。
///
/// `manifest` 与 `hold` 两个 verb 由下面 [`SHELL_TEMPLATE`] 生成的纯 POSIX `sh`
/// 脚本直接实现：每次自述都 `exec python3` 的冷启动，在 76 条用例里累积成
/// 227 秒。这里的同名分支**不会被走到**，留着是 shell 实现逐字对照的语义参考；
/// 改动任何一边都必须同步另一边。
///
/// `run`（无 verb）走正常运行分支并监听 query socket；`manifest` verb 只自述，
/// 不写 run marker——两条路径必须能分开观测。
const HELPER: &str = r#"# coding: utf-8
import json, os, pathlib, socket, subprocess, sys, time
cfg = json.loads(pathlib.Path(sys.argv[1]).read_text(encoding="utf-8"))
root = pathlib.Path(cfg["root"])
def mark(key):
    p = pathlib.Path(cfg[key])
    t = p.with_name(p.name + ".tmp")
    t.write_text(str(os.getpid()), encoding="ascii")
    os.replace(t, p)
def hold():
    end = time.monotonic() + 60
    while root.exists() and time.monotonic() < end:
        time.sleep(0.01)
verb = sys.argv[2] if len(sys.argv) > 2 else "run"
if verb == "hold":
    mark("descendant_marker")
    hold()
    sys.exit(0)
if verb == "manifest":
    mark("manifest_marker")
    mode = cfg["mode"]
    if mode == "hang":
        hold()
        sys.exit(0)
    if mode in ("inherited", "inherited_closed"):
        sinks = {} if mode == "inherited" else {
            "stdout": subprocess.DEVNULL, "stderr": subprocess.DEVNULL,
        }
        subprocess.Popen([sys.executable, __file__, sys.argv[1], "hold"], **sinks)
        until = time.monotonic() + 20
        while not pathlib.Path(cfg["descendant_marker"]).exists():
            if not root.exists() or time.monotonic() >= until:
                sys.exit(72)
            time.sleep(0.01)
    if mode == "eof_live":
        os.close(1)
        os.close(2)
        hold()
        sys.exit(0)
    if mode == "noisy":
        sys.stderr.buffer.write(b"x" * (2 * 1024 * 1024))
        sys.stderr.flush()
    if mode == "continuous":
        end = time.monotonic() + 60
        while root.exists() and time.monotonic() < end:
            sys.stderr.buffer.write(b"x" * 4096)
            sys.stderr.flush()
        sys.exit(0)
    if mode == "nonzero":
        sys.stderr.write("cancelled is only plugin text\nsecond line\n")
        sys.exit(cfg["exit_code"])
    if mode == "invalid_utf8":
        sys.stdout.buffer.write(b"\xff")
        sys.exit(0)
    print(cfg["fresh"], flush=True)
    sys.exit(cfg["exit_code"])
mark("run_marker")
s = socket.socket(socket.AF_UNIX)
s.bind(cfg["query_socket"])
s.listen(16)
s.settimeout(0.1)
try:
    end = time.monotonic() + 60
    while root.exists() and time.monotonic() < end:
        try:
            c, _ = s.accept()
        except socket.timeout:
            continue
        with c:
            c.settimeout(1)
            try:
                data = c.makefile("rb").readline()
                if data:
                    c.sendall(b'{"ok":true}\n')
            except (OSError, socket.timeout):
                pass
finally:
    s.close()
"#;

/// 假插件的 `/bin/sh` 外壳：`manifest` / `hold` 两个 verb 的纯 POSIX 实现。
///
/// 逐字复刻 [`HELPER`] 的同名分支（顺序、字节、退出码都不能改），只是不再
/// 冷启动 `python3`；`run` 仍然是最后一条分支的 `exec python3`。
///
/// 占位符用 `@NAME@` 而不是 `format!` 的花括号：脚本里满是 `${1:-run}`，
/// 花括号转义只会让模板读不懂。所有路径都由 [`shell_quote`] 单引号包裹。
const SHELL_TEMPLATE: &str = r#"#!/bin/sh
# 假插件：`manifest` / `hold` 走纯 POSIX sh，只有 `run` 交给 python3。
# 行为逐字对齐 HELPER 里的同名分支；改一处必须对照另一处。
ROOT=@ROOT@
SELF=@SELF@
BODY=@BODY@
NOISY=@NOISY@
CHUNK=@CHUNK@
MANIFEST_MARKER=@MANIFEST_MARKER@
DESCENDANT_MARKER=@DESCENDANT_MARKER@
HELPER=@HELPER@
CONFIG=@CONFIG@
MODE=@MODE@
EXIT_CODE=@EXIT_CODE@

# 原子落 marker：临时文件 + rename，读者只会看到「不存在」或「完整 pid」。
mark() {
    printf '%s' "$$" > "${1}.tmp" && mv "${1}.tmp" "${1}"
}

# 目录消失是回收 backstop；0.05s x 1200 拍 ≈ 60s 上限，对齐 HELPER 的 60s 单调钟，
# 免得漏清理的夹具在原地空转。
hold() {
    n=0
    while [ -d "$ROOT" ] && [ "$n" -lt 1200 ]; do
        n=$((n + 1))
        sleep 0.05
    done
}

case "${1:-run}" in
hold)
    mark "$DESCENDANT_MARKER"
    hold
    exit 0
    ;;
manifest)
    mark "$MANIFEST_MARKER"
    case "$MODE" in
    hang)
        hold
        exit 0
        ;;
    inherited)
        # 后代继承 stdout/stderr：父进程退出后写端仍开着。
        "$SELF" hold &
        n=0
        while [ ! -e "$DESCENDANT_MARKER" ]; do
            if [ ! -d "$ROOT" ] || [ "$n" -ge 2000 ]; then exit 72; fi
            n=$((n + 1))
            sleep 0.01
        done
        ;;
    inherited_closed)
        "$SELF" hold >/dev/null 2>&1 &
        n=0
        while [ ! -e "$DESCENDANT_MARKER" ]; do
            if [ ! -d "$ROOT" ] || [ "$n" -ge 2000 ]; then exit 72; fi
            n=$((n + 1))
            sleep 0.01
        done
        ;;
    eof_live)
        exec 1>&- 2>&-
        hold
        exit 0
        ;;
    noisy)
        cat "$NOISY" >&2
        ;;
    continuous)
        n=0
        while [ -d "$ROOT" ] && [ "$n" -lt 1200 ]; do
            n=$((n + 1))
            cat "$CHUNK" >&2
        done
        exit 0
        ;;
    nonzero)
        printf 'cancelled is only plugin text\nsecond line\n' >&2
        exit "$EXIT_CODE"
        ;;
    invalid_utf8)
        printf '\377'
        exit 0
        ;;
    esac
    cat "$BODY"
    printf '\n'
    exit "$EXIT_CODE"
    ;;
*)
    exec python3 "$HELPER" "$CONFIG" "$@"
    ;;
esac
"#;

/// 一个假项目：临时目录 + 若干可安装的插件。
pub(crate) struct PluginFixture {
    root: tempfile::TempDir,
}

/// 一个已安装的假插件，以及测试需要观测/断言的路径。
pub(crate) struct FakePlugin {
    pub command: PathBuf,
    pub stored: PathBuf,
    /// 伪插件自述正文的原始字节（未补空白）。
    pub body: PathBuf,
    /// `manifest` verb 真正 `cat` 出来的字节，等于 [`Self::body`] 去掉末尾换行。
    /// [`PluginFixture::set_manifest_stdout_bytes`] 补空白补在这里。
    pub payload: PathBuf,
    pub manifest_marker: PathBuf,
    pub descendant_marker: PathBuf,
    pub run_marker: PathBuf,
    pub query_socket: PathBuf,
}

/// 把任意文本安全地塞进 `sh` 的单引号里。
fn sh_str(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

/// 把路径安全地塞进 `sh` 的单引号里。
fn shell_quote(path: &Path) -> String {
    sh_str(path.to_str().expect("fixture path is UTF-8"))
}

impl PluginFixture {
    pub(crate) fn new() -> Self {
        Self {
            root: tempfile::tempdir().expect("fixture tempdir"),
        }
    }

    pub(crate) fn workdir(&self) -> &Path {
        self.root.path()
    }

    /// 写一份「开关打开」的 flags，供 supervisor 测试注入。
    pub(crate) fn arm_flags(&self) -> PathBuf {
        let path = self.workdir().join("flags.json");
        std::fs::write(
            &path,
            r#"{"version":1,"flags":{"superpowers_kanban":true}}"#,
        )
        .unwrap();
        path
    }

    /// 装一个插件：磁盘上放**旧**清单（`stop_when_disabled=false`），插件自述
    /// 返回**新**清单（`true`）。两者 command 一致，只有那一处不同。
    pub(crate) fn plugin(
        &self,
        name: &str,
        mode: &str,
        payload_bytes: usize,
        exit_code: i32,
    ) -> FakePlugin {
        assert!(
            name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'),
            "fixture plugin names stay shell-safe"
        );
        let root = self.workdir();
        let manifests = root.join(".yi-agent/supervisors");
        std::fs::create_dir_all(&manifests).unwrap();
        let plugin = FakePlugin {
            command: root.join(format!("{name}.sh")),
            stored: manifests.join(format!("{name}.json")),
            body: root.join(format!("{name}.fresh.json")),
            payload: root.join(format!("{name}.fresh.payload")),
            manifest_marker: root.join(format!("{name}.manifest.pid")),
            descendant_marker: root.join(format!("{name}.descendant.pid")),
            run_marker: root.join(format!("{name}.run.pid")),
            query_socket: root.join(format!("{name}.sock")),
        };
        // Unix socket 路径有硬上限；这里不复制生产的哈希回退，太长就直接失败。
        assert!(
            plugin.query_socket.as_os_str().len() <= 103,
            "fixture socket path is too long for a Unix socket"
        );

        let fresh = serde_json::json!({
            "name": name,
            "command": plugin.command,
            "args": ["run", plugin.query_socket.to_str().unwrap(), "x".repeat(payload_bytes)],
            "switch_key": "superpowers_kanban",
            "stop_when_disabled": true,
            "restart_backoff_ms": 50,
            "restart_backoff_max_ms": 200,
            "query_socket": plugin.query_socket,
        });
        let mut stored = fresh.clone();
        stored["stop_when_disabled"] = serde_json::json!(false);
        std::fs::write(&plugin.stored, serde_json::to_vec(&stored).unwrap()).unwrap();
        // `body` 是**未补空白**的原稿，也是 `set_manifest_stdout_bytes` 的补齐源；
        // `payload` 是脚本真正 `cat` 的字节（原先由 python 的 `print(cfg["fresh"])`
        // 打出来），末尾换行由脚本自己补。
        let fresh_json = serde_json::to_vec(&fresh).unwrap();
        std::fs::write(&plugin.body, &fresh_json).unwrap();
        std::fs::write(&plugin.payload, &fresh_json).unwrap();

        // 大载荷共享：同一个 fixture 目录里只落一份，且只为真正会读它的模式落盘
        // （免得每条用例都白写 2 MiB）。
        let noisy = root.join("noisy.bin");
        let chunk = root.join("chunk4k.bin");
        if mode == "noisy" && !noisy.exists() {
            std::fs::write(&noisy, vec![b'x'; 2 * 1024 * 1024]).unwrap();
        }
        if mode == "continuous" && !chunk.exists() {
            std::fs::write(&chunk, vec![b'x'; 4096]).unwrap();
        }

        let helper = root.join(format!("{name}.py"));
        let config = root.join(format!("{name}.config.json"));
        std::fs::write(&helper, HELPER).unwrap();
        let cfg = serde_json::json!({
            "root": root,
            // 完整 JSON **字符串**：python 直接 print 它，得到原清单正文。
            "fresh": serde_json::to_string(&fresh).unwrap(),
            "mode": mode,
            "exit_code": exit_code,
            "manifest_marker": plugin.manifest_marker,
            "descendant_marker": plugin.descendant_marker,
            "run_marker": plugin.run_marker,
            "query_socket": plugin.query_socket,
        });
        std::fs::write(&config, serde_json::to_vec(&cfg).unwrap()).unwrap();
        // `manifest` / `hold` 由脚本自己做完；只有 `run` 落到最后的 `exec python3`，
        // exec 之后 python 就是直接 child，中间不留 `sh`。
        let script = SHELL_TEMPLATE
            .replace("@ROOT@", &shell_quote(root))
            .replace("@SELF@", &shell_quote(&plugin.command))
            .replace("@BODY@", &shell_quote(&plugin.payload))
            .replace("@NOISY@", &shell_quote(&noisy))
            .replace("@CHUNK@", &shell_quote(&chunk))
            .replace("@MANIFEST_MARKER@", &shell_quote(&plugin.manifest_marker))
            .replace(
                "@DESCENDANT_MARKER@",
                &shell_quote(&plugin.descendant_marker),
            )
            .replace("@HELPER@", &shell_quote(&helper))
            .replace("@CONFIG@", &shell_quote(&config))
            .replace("@MODE@", &sh_str(mode))
            .replace("@EXIT_CODE@", &exit_code.to_string());
        std::fs::write(&plugin.command, script).unwrap();
        std::fs::set_permissions(&plugin.command, std::fs::Permissions::from_mode(0o755)).unwrap();
        plugin
    }

    /// 把自述正文补空白到精确的 stdout 字节数。
    ///
    /// JSON 尾部空白合法；这样能精确控制「恰好等于上限」与「超一字节」。
    /// 脚本（原先的 `print`）还会追加一个换行，所以补齐到 `stdout_bytes - 1`
    /// 才是恰好 `stdout_bytes`。补好的一份同时写进脚本真正 `cat` 的 payload 文件
    /// 与 config 的 `fresh`，两条路径保持同一份字节。
    pub(crate) fn set_manifest_stdout_bytes(&self, plugin: &FakePlugin, stdout_bytes: usize) {
        let fresh = std::fs::read(&plugin.body).expect("fixture body");
        let mut text = String::from_utf8(fresh).expect("fixture body is UTF-8");
        let target = stdout_bytes.saturating_sub(1);
        if text.len() < target {
            text.reserve(target - text.len());
            text.extend(std::iter::repeat_n(' ', target - text.len()));
        }
        assert_eq!(
            text.len(),
            target,
            "padding must hit the byte target exactly"
        );
        std::fs::write(&plugin.payload, text.as_bytes()).expect("fixture payload");
        let config = plugin.command.parent().unwrap().join(format!(
            "{}.config.json",
            plugin.command.file_stem().unwrap().to_str().unwrap()
        ));
        let raw = std::fs::read(&config).expect("fixture config");
        let mut cfg: serde_json::Value = serde_json::from_slice(&raw).unwrap();
        cfg["fresh"] = serde_json::json!(text);
        std::fs::write(&config, serde_json::to_vec(&cfg).unwrap()).unwrap();
    }
}
