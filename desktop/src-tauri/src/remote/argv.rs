//! 把 server 变成一条 ssh 命令行。
//!
//! **这是全项目唯一拼远端 shell 的地方**。因此本文件必须保持纯函数：不读环境、
//! 不读文件、不起进程，输入的每个字段都已校验过，输出可以直接断言。
//!
//! v2 模型下远端没有「项目目录」概念：ssh 起来的只是 app-server，cwd 由远端
//! 用户自己挑（`workspace/*` 走绝对路径）。因此这里既没有 `cd`，也没有
//! `env YI_AGENT_HOME`，更没有 `--relay`。

use std::path::Path;

use super::profile::{host_is_safe, version_is_safe, ProfileError, RemoteServer};

/// 远端二进制的 shell 表达式（未加引号，`$HOME` 需要由远端 shell 展开）。
pub fn remote_binary_expr(version: &str) -> String {
    format!("$HOME/.yi-agent/bin/{version}/yi-agent")
}

/// Unix `ControlMaster` 连接复用的三个 `-o` 选项（纯函数）。
///
/// - `ControlMaster=auto`：已有 master 就复用它，没有就顺手起一个；
/// - `ControlPath=<mux>`：Unix domain socket 路径（由 `install::mux_socket_path` 生成）；
/// - `ControlPersist=60`：最后一次会话结束后 master 还能再撑 60 秒，
///   让「探测 → 上传 → 解压 → 启动」这一串几乎必然连续的 ssh 共用同一条连接。
///
/// 只拼参数，不碰文件系统：`argv.rs` 保持纯函数。
pub(crate) fn control_master_options(mux: &Path) -> Vec<String> {
    vec![
        "-o".to_string(),
        "ControlMaster=auto".to_string(),
        "-o".to_string(),
        format!("ControlPath={}", mux.to_string_lossy()),
        "-o".to_string(),
        "ControlPersist=60".to_string(),
    ]
}

/// 拼出**传给 `ssh` 的参数**（不含 `ssh` 本身）。
///
/// 最后一个是完整的远端命令串：ssh 会把 host 之后的所有 argv 用空格拼起来交给
/// 远端 shell，所以这里刻意只放**一个**元素，避免参数被重复分词。
pub fn remote_argv(server: &RemoteServer, version: &str) -> Result<Vec<String>, ProfileError> {
    remote_argv_with_mux(server, version, None)
}

/// 同 [`remote_argv`]，但给了 `mux` 就追加 `ControlMaster` 连接复用选项。
///
/// Windows 调用方传 `None`（`mux_socket_path` 在 Windows 返回 `None`）。
pub fn remote_argv_with_mux(
    server: &RemoteServer,
    version: &str,
    mux: Option<&Path>,
) -> Result<Vec<String>, ProfileError> {
    if !host_is_safe(&server.host) {
        return Err(ProfileError::Host(server.host.clone()));
    }
    if !version_is_safe(version) {
        return Err(ProfileError::Version(version.to_string()));
    }

    let mut args = vec![
        // 非交互：不要弹密码提示，失败就退出（否则 Tauri 侧会挂在一个永远等不到
        // 输入的 ssh 上，表现为「连接中」永不结束）。
        "-o".to_string(),
        "BatchMode=yes".to_string(),
        // 连接超时，避免不可达主机把监督循环占住。
        "-o".to_string(),
        "ConnectTimeout=20".to_string(),
        // 指纹未信任时必须**失败**，而不是静默接受（那等于关掉主机校验）。
        // 失败后 stderr 里的 `Host key verification failed` 会被桥接层识别，
        // 引导用户点「信任此主机」。
        "-o".to_string(),
        "StrictHostKeyChecking=yes".to_string(),
    ];
    if let Some(mux) = mux {
        args.extend(control_master_options(mux));
    }
    if let Some(port) = server.port {
        args.push("-p".to_string());
        args.push(port.to_string());
    }
    args.push(server.host.clone());
    args.push(format!(
        "exec \"{}\" app-server --listen stdio://",
        remote_binary_expr(version)
    ));
    Ok(args)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server() -> RemoteServer {
        RemoteServer {
            id: "prod-gpu".into(),
            label: "prod gpu".into(),
            host: "dev@10.0.0.5".into(),
            port: None,
            remote_arch: Some("x86_64-unknown-linux-gnu".into()),
            binary_version: Some("0.1.19".into()),
            workspaces: Vec::new(),
        }
    }

    #[test]
    fn argv_is_options_host_then_one_command() {
        let argv = remote_argv(&server(), "0.1.19").unwrap();
        assert_eq!(argv.last().unwrap(), &argv[argv.len() - 1]);
        assert_eq!(argv[argv.len() - 2], "dev@10.0.0.5");
        let command = argv.last().unwrap();
        assert_eq!(
            command,
            "exec \"$HOME/.yi-agent/bin/0.1.19/yi-agent\" app-server --listen stdio://"
        );
    }

    /// 三个 `-o` 一条不少：BatchMode 防挂起、ConnectTimeout 防死角、
    /// StrictHostKeyChecking=yes 防静默接受陌生指纹。
    #[test]
    fn argv_pins_the_three_ssh_options() {
        let argv = remote_argv(&server(), "0.1.19").unwrap();
        for expected in [
            "BatchMode=yes",
            "ConnectTimeout=20",
            "StrictHostKeyChecking=yes",
        ] {
            assert!(
                argv.windows(2)
                    .any(|pair| pair[0] == "-o" && pair[1] == expected),
                "missing `-o {expected}`: {argv:?}"
            );
        }
        assert!(
            !argv.iter().any(|arg| arg == "StrictHostKeyChecking=no"),
            "never accept an untrusted fingerprint: {argv:?}"
        );
    }

    /// `-p` 只在配置了端口时出现，且用 ssh 的小写 `-p`。
    #[test]
    fn argv_adds_dash_p_only_when_a_port_is_set() {
        let argv = remote_argv(&server(), "0.1.19").unwrap();
        assert!(!argv.iter().any(|arg| arg == "-p"), "{argv:?}");

        let mut with_port = server();
        with_port.port = Some(2222);
        let argv = remote_argv(&with_port, "0.1.19").unwrap();
        let index = argv.iter().position(|arg| arg == "-p").expect("-p present");
        assert_eq!(argv[index + 1], "2222");
        assert_eq!(
            argv[index + 2],
            "dev@10.0.0.5",
            "the port must sit right before the host"
        );
    }

    /// 远端槽位**不带** `--relay`：那是本地 sidecar 为手机配对用的，
    /// 远端的 stdio 已经由 ssh 承载。
    #[test]
    fn argv_carries_no_relay_cd_or_home_override() {
        let mut with_port = server();
        with_port.port = Some(2222);
        for server in [server(), with_port] {
            let argv = remote_argv(&server, "0.1.19").unwrap();
            let command = argv.last().unwrap();
            assert!(!command.contains("--relay"), "{command}");
            assert!(!command.contains("cd "), "{command}");
            assert!(!command.contains("YI_AGENT_HOME"), "{command}");
        }
    }

    /// 远端只允许 stdio：一旦有人改成 ws/tcp，远端就自己开了个无鉴权端口。
    #[test]
    fn listen_is_always_stdio() {
        let argv = remote_argv(&server(), "0.1.19").unwrap();
        let command = argv.last().unwrap();
        assert!(command.contains("--listen stdio://"), "{command}");
        assert!(!command.contains("--listen ws://"), "{command}");
        assert!(!command.contains("--listen tcp://"), "{command}");
    }

    #[test]
    fn a_host_with_a_semicolon_is_rejected() {
        let mut bad = server();
        bad.host = "dev@10.0.0.5;id".into();
        assert!(
            remote_argv(&bad, "0.1.19").is_err(),
            "a semicolon would break out of the ssh argument"
        );
    }

    #[test]
    fn bad_hosts_are_rejected() {
        for bad_host in ["dev@10.0.0.5;id", "dev host", "-oProxyCommand=evil", ""] {
            let mut bad = server();
            bad.host = bad_host.into();
            assert!(
                matches!(remote_argv(&bad, "0.1.19"), Err(ProfileError::Host(_))),
                "`{bad_host}` must be rejected"
            );
        }
    }

    #[test]
    fn an_unsafe_version_is_rejected() {
        for bad_version in ["../../etc/passwd", "1;2", "1 2", ""] {
            assert!(
                matches!(
                    remote_argv(&server(), bad_version),
                    Err(ProfileError::Version(_))
                ),
                "`{bad_version}` must be rejected"
            );
        }
    }

    #[test]
    fn binary_expr_is_versioned_under_home() {
        assert_eq!(
            remote_binary_expr("0.1.19"),
            "$HOME/.yi-agent/bin/0.1.19/yi-agent"
        );
    }

    #[test]
    fn remote_argv_with_mux_appends_control_master_options() {
        let argv =
            remote_argv_with_mux(&server(), "0.1.30", Some(Path::new("/tmp/m.sock"))).unwrap();
        assert!(argv
            .windows(2)
            .any(|p| p[0] == "-o" && p[1] == "ControlMaster=auto"));
        assert!(argv
            .windows(2)
            .any(|p| p[0] == "-o" && p[1] == "ControlPath=/tmp/m.sock"));
        assert!(argv
            .windows(2)
            .any(|p| p[0] == "-o" && p[1] == "ControlPersist=60"));
    }

    /// 既有签名不带 mux；安全校验在带 mux 的版本里同样生效。
    #[test]
    fn remote_argv_defaults_to_no_mux_and_keeps_safety_checks() {
        let plain = remote_argv(&server(), "0.1.30").unwrap();
        assert!(
            !plain.iter().any(|arg| arg.contains("Control")),
            "{plain:?}"
        );
        let mut bad = server();
        bad.host = "dev@10.0.0.5;id".into();
        assert!(matches!(
            remote_argv_with_mux(&bad, "0.1.30", Some(Path::new("/tmp/m.sock"))),
            Err(ProfileError::Host(_))
        ));
        assert!(matches!(
            remote_argv_with_mux(
                &server(),
                "../../etc/passwd",
                Some(Path::new("/tmp/m.sock"))
            ),
            Err(ProfileError::Version(_))
        ));
    }
}
