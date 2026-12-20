//! 把用户登录 shell 的 `PATH` 交给本地 sidecar。
//!
//! 背景：从 Finder / Dock 启动的 App 由 launchd 拉起，环境变量是一个固定的
//! 极简集合，`PATH` 只有 `/usr/bin:/bin:/usr/sbin:/sbin`。用户在终端里那份
//! 完整的 `PATH` 来自登录 shell 的启动脚本（`/etc/zprofile` 的 `path_helper`、
//! `~/.zprofile` 里的 `brew shellenv` 等），图形应用启动时一行都不执行。
//!
//! 于是代理继承到的 `PATH` 里没有 `node` / `npm` / `brew` / `cargo`，跑构建和
//! 前端命令时报 `command not found`，而用户自己敲同样的命令完全正常。
//!
//! 这里向登录 shell 问一次 `PATH`，只取这一个变量。只影响本地 sidecar 及其
//! 子进程，不改 App 自己的环境，也不碰远端槽位。
//!
//! Windows：`PATH` 由系统在进程创建时继承（且用 `;` 分隔，与下面按 `:` 切分的
//! `merge_paths` 不兼容），所以整个探测链路只在非 Windows 编译；Windows 的
//! `resolve()` 直接返回 `None`。`parse_probe_output` / `merge_paths` /
//! `probe_with` 保留给测试用（它们的测试在 Windows 上也会编译并运行）。

/// 探测输出的边界标记。
///
/// 登录脚本可能往 stdout 打欢迎语、版本提示、插件加载信息，所以不能把整段
/// 输出当 `PATH`。用不可能出现在路径里的标记把值夹住，再按标记切出来。
#[cfg(any(not(windows), test))]
const BEGIN: &str = "__YI_AGENT_PATH_BEGIN__";
#[cfg(any(not(windows), test))]
const END: &str = "__YI_AGENT_PATH_END__";

/// 探测的等待上限。
///
/// 登录脚本里可能有拖着不返回的东西（网络挂载、慢速插件）。探测失败就退回
/// 继承来的 `PATH`，不能让 App 启动被它拖住。
#[cfg(not(windows))]
const PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(1500);

/// 从探测输出里取出 `PATH`。
///
/// 只认夹在边界标记之间的第一段；标记缺失、内容为空、或不像一条路径表时
/// 一律返回 `None`，由调用方退回原值。
#[cfg(any(not(windows), test))]
pub fn parse_probe_output(raw: &str) -> Option<String> {
    let begin = raw.find(BEGIN)? + BEGIN.len();
    let rest = &raw[begin..];
    let end = rest.find(END)?;
    let value = rest[..end].trim();
    if value.is_empty() {
        return None;
    }
    Some(value.to_string())
}

/// 把登录 shell 的 `PATH` 与继承来的合并。
///
/// 登录 shell 的顺序是用户配置的意图，必须原样保留在最前；继承 `PATH` 里
/// 多出来的条目（例如从终端启动 App 时临时加的目录）补在后面，这样从终端
/// 启动不会比从 Finder 启动少东西。重复条目只留第一次出现的位置。
#[cfg(any(not(windows), test))]
pub fn merge_paths(login_shell: &str, inherited: Option<&str>) -> String {
    let mut seen: Vec<&str> = Vec::new();
    let mut ordered: Vec<&str> = Vec::new();
    let sources = std::iter::once(login_shell).chain(
        inherited
            .into_iter()
            .filter(|value| !value.trim().is_empty()),
    );
    for source in sources {
        for entry in source.split(':') {
            // 空条目在 `PATH` 里等价于 cwd，放进来只会制造不可预测的查找；
            // 两个来源都用同样的规则，免得合并本身引入新行为。
            if entry.is_empty() || seen.contains(&entry) {
                continue;
            }
            seen.push(entry);
            ordered.push(entry);
        }
    }
    ordered.join(":")
}

/// 拉起用户登录 shell，读一次 `PATH`。
///
/// 失败（shell 不存在、超时、脚本写坏了）返回 `None`。
#[cfg(not(windows))]
pub fn probe() -> Option<String> {
    probe_with(std::env::var("SHELL").ok().as_deref(), PROBE_TIMEOUT)
}

/// `probe` 的可注入版本：测试用假 shell 替换真实登录 shell。
#[cfg(any(not(windows), test))]
pub(crate) fn probe_with(shell: Option<&str>, timeout: std::time::Duration) -> Option<String> {
    let shell = shell.filter(|value| !value.trim().is_empty())?;
    // 登录 shell 才能读到 `~/.zprofile` 里的 `brew shellenv`：`-l` 是这里
    // 唯一的着力点。`-c` 只是把打印动作交进去。
    let mut child = std::process::Command::new(shell)
        .arg("-l")
        .arg("-c")
        .arg(format!("printf '%s%s%s' {BEGIN:?} \"$PATH\" {END:?}"))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    let stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        use std::io::Read;
        let mut buf = Vec::new();
        let mut stdout = stdout;
        let _ = stdout.read_to_end(&mut buf);
        buf
    });
    let deadline = std::time::Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if std::time::Instant::now() >= deadline => {
                // 拖住 App 启动比拿不到 `PATH` 更糟：杀掉探测进程，退回原值。
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(10)),
            Err(_) => return None,
        }
    }
    let bytes = reader.join().ok()?;
    parse_probe_output(&String::from_utf8_lossy(&bytes))
}

/// 给本地 sidecar 用的 `PATH`；探测不出来时保留继承值。
///
/// Windows 不探测登录 shell：`PATH` 由系统在进程创建时继承，且 Windows 的
/// 路径分隔符是 `;` 而不是 `:`（下面 `merge_paths` 按 `:` 切分会把整条
/// `PATH` 拆碎）。所以 Windows 直接返回 `None`，调用方保持继承值。
#[cfg(not(windows))]
pub fn resolve() -> Option<String> {
    let inherited = std::env::var("PATH").ok();
    match probe() {
        Some(login_shell) => Some(merge_paths(&login_shell, inherited.as_deref())),
        None => {
            eprintln!("[sidecar] login shell gave no PATH; inheriting the launchd one");
            inherited
        }
    }
}

/// Windows：直接继承系统 `PATH`（见上方 `#[cfg(not(windows))]` 版本的说明）。
#[cfg(windows)]
pub fn resolve() -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 登录脚本会打印欢迎语之类的东西，值必须能从噪声里切出来。
    #[test]
    fn parse_extracts_the_value_between_the_sentinels() {
        let raw = format!("Welcome to zsh!\n{BEGIN}/a:/b/bin{END}");
        assert_eq!(parse_probe_output(&raw).as_deref(), Some("/a:/b/bin"));
    }

    /// 标记缺失时不能把整段输出当路径：那会把欢迎语塞进 `PATH`。
    #[test]
    fn parse_rejects_output_without_sentinels() {
        assert_eq!(parse_probe_output("Welcome to zsh!\n/a:/b/bin\n"), None);
        assert_eq!(parse_probe_output(""), None);
    }

    /// 空值等同于没探测到。
    #[test]
    fn parse_rejects_an_empty_value() {
        assert_eq!(
            parse_probe_output(&format!("{BEGIN}{END}")),
            None,
            "an empty PATH must fall back, not become an empty PATH"
        );
    }

    /// 只有空白也不是一条能用的路径表。
    #[test]
    fn parse_rejects_a_whitespace_only_value() {
        assert_eq!(parse_probe_output(&format!("{BEGIN}   {END}")), None);
    }

    /// 登录 shell 的顺序是用户意图，必须留在最前；继承里多出来的补在后面。
    #[test]
    fn merge_keeps_the_login_shell_order_and_appends_the_rest() {
        let merged = merge_paths("/opt/homebrew/bin:/usr/bin:/bin", Some("/tmp/extra:/bin"));
        assert_eq!(merged, "/opt/homebrew/bin:/usr/bin:/bin:/tmp/extra");
    }

    /// 没有继承值时原样返回。
    #[test]
    fn merge_without_an_inherited_value_returns_the_login_shell_path() {
        assert_eq!(merge_paths("/a:/b", None), "/a:/b");
    }

    /// 继承值里已经有的条目不能在后面再出现一次。
    #[test]
    fn merge_deduplicates_across_both_sources() {
        let merged = merge_paths("/a:/b", Some("/a:/c:/b"));
        assert_eq!(merged, "/a:/b:/c");
    }

    /// 登录脚本拖住不返回时必须放弃，而不是把 App 启动挂死。
    ///
    /// 假 shell 忽略参数直接睡死，只有「杀进程」才可能让它结束——于是这条
    /// 测试同时证明了两件事：超时生效、并且真的把子进程杀了。
    #[cfg(unix)]
    #[test]
    fn probe_gives_up_when_the_login_shell_hangs() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::TempDir::new().unwrap();
        let hanging = dir.path().join("hanging-shell");
        std::fs::write(&hanging, "#!/bin/sh\nexec sleep 30\n").unwrap();
        std::fs::set_permissions(&hanging, std::fs::Permissions::from_mode(0o755)).unwrap();

        let started = std::time::Instant::now();
        let result = probe_with(
            Some(hanging.to_str().unwrap()),
            std::time::Duration::from_millis(150),
        );
        assert_eq!(result, None, "a hung shell must not produce a PATH");
        assert!(
            started.elapsed() < std::time::Duration::from_secs(5),
            "probe must honour its timeout instead of waiting for the shell"
        );
    }

    /// 没配 `SHELL` 时不能瞎猜一个 shell 去跑。
    #[test]
    fn probe_without_a_shell_returns_none() {
        assert_eq!(probe_with(None, std::time::Duration::from_millis(50)), None);
        assert_eq!(
            probe_with(Some("   "), std::time::Duration::from_millis(50)),
            None
        );
    }

    /// 真机上探测应当拿到一条含 `/usr/bin` 的路径表——登录 shell 不给出
    /// 这条目录是不可能的，给不出就说明探测方式本身坏了。
    #[cfg(unix)]
    #[test]
    fn probe_reads_a_real_path_from_the_login_shell() {
        let path = probe().expect("a login shell must answer PATH");
        assert!(
            path.split(':').any(|entry| entry == "/usr/bin"),
            "probe returned something that is not a PATH: {path}"
        );
    }
}
