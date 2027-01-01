//! 把 server 变成一条 ssh 命令行。
//!
//! **这是全项目唯一拼远端 shell 的地方**。因此本文件必须保持纯函数：不读环境、
//! 不读文件、不起进程，输入的每个字段都已校验过，输出可以直接断言。
//!
//! v2 模型下远端没有「项目目录」概念：ssh 起来的只是 app-server，cwd 由远端
//! 用户自己挑（`workspace/*` 走绝对路径）。因此这里既没有 `cd`，也没有
//! `env YI_AGENT_HOME`，更没有 `--relay`。
//!
//! 远端 app-server 是**常驻** daemon（`--listen unix://<sock>`，由 `attach` 在
//! 远端机器上自己派生）：桌面端只会 `attach`（或 `attach --replace` 换掉旧进程）
//! 与 `stop`，因此这里从不给远端指定 `--listen`。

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
///
/// 生产路径走 [`remote_argv_with_options`]（要按槽位传 `replace`）；这一对不带
/// options 的签名保留为纯函数的稳定入口，单测直接钉它们。
#[allow(dead_code)]
pub fn remote_argv(server: &RemoteServer, version: &str) -> Result<Vec<String>, ProfileError> {
    remote_argv_with_options(server, version, None, false)
}

/// 同 [`remote_argv`]，但给了 `mux` 就追加 `ControlMaster` 连接复用选项。
///
/// Windows 调用方传 `None`（`mux_socket_path` 在 Windows 返回 `None`）。
#[allow(dead_code)]
pub fn remote_argv_with_mux(
    server: &RemoteServer,
    version: &str,
    mux: Option<&Path>,
) -> Result<Vec<String>, ProfileError> {
    remote_argv_with_options(server, version, mux, false)
}

/// 同 [`remote_argv_with_mux`]，`replace == true` 时追加 `--replace`。
///
/// `--replace` 的含义：远端 `attach` 若发现已有同版本常驻进程在跑，仍要优雅地
/// 停掉它再拉起一个新的（用户要求强制重装后必须跑的是刚上传的那份二进制）。
/// 只给**强制重装后的第一次** spawn 用；监督循环的自动重连必须回到 `false`，
/// 否则一次网络闪断就会重启一个本来健康的常驻进程。
pub fn remote_argv_with_options(
    server: &RemoteServer,
    version: &str,
    mux: Option<&Path>,
    replace: bool,
) -> Result<Vec<String>, ProfileError> {
    let subcommand = if replace {
        "app-server attach --replace"
    } else {
        "app-server attach"
    };
    ssh_argv_for_subcommand(server, version, mux, subcommand)
}

/// 停止远端常驻 `app-server`：`app-server stop`（幂等，没在跑也返回 0）。
///
/// 与 [`remote_argv_with_options`] 共用 ssh 选项与安全校验——「停止」这条命令
/// 少一条 `StrictHostKeyChecking=yes` 就等于给陌生人一条能连的通道。
pub fn remote_stop_argv_with_mux(
    server: &RemoteServer,
    version: &str,
    mux: Option<&Path>,
) -> Result<Vec<String>, ProfileError> {
    ssh_argv_for_subcommand(server, version, mux, "app-server stop")
}

/// 校验 + 拼 ssh 选项 + 一条 `exec "<bin>" <subcommand>`。
///
/// attach / attach --replace / stop 三条命令共用这一份：ssh 选项与安全校验只在
/// 这里出现一次，漏选项或漏校验不会只发生在其中一条命令上。
fn ssh_argv_for_subcommand(
    server: &RemoteServer,
    version: &str,
    mux: Option<&Path>,
    subcommand: &str,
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
        "exec \"{}\" {subcommand}",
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
            "exec \"$HOME/.yi-agent/bin/0.1.19/yi-agent\" app-server attach"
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

    /// 桌面端**从不**让远端自己开监听口：远端常驻进程的 `--listen unix://<sock>`
    /// 由 `app-server attach` 在远端机器上自己派生，桌面这里只说「接上」或「停掉」。
    ///
    /// 这条钉住的是「桌面引不出 ws:// / tcp:// 监听」——那等于在远端开一个无鉴权
    /// 端口（spec §4.6）。
    #[test]
    fn desktop_only_ever_attaches_or_stops_never_listens() {
        for argv in [
            remote_argv(&server(), "0.1.19").unwrap(),
            remote_argv_with_mux(&server(), "0.1.19", None).unwrap(),
        ] {
            let command = argv.last().unwrap();
            assert!(command.ends_with("app-server attach"), "{command}");
            assert!(!command.contains("--listen"), "{command}");
        }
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

    /// 默认 `attach`；`replace == true` 时追加 `--replace`（强制重装后的那一次启动）。
    #[test]
    fn remote_argv_with_options_appends_replace_only_when_asked() {
        assert_eq!(
            remote_argv_with_options(&server(), "0.1.19", None, false)
                .unwrap()
                .last()
                .unwrap(),
            "exec \"$HOME/.yi-agent/bin/0.1.19/yi-agent\" app-server attach"
        );

        let mux = Path::new("/tmp/m.sock");
        let replaced = remote_argv_with_options(&server(), "0.1.19", Some(mux), true).unwrap();
        assert_eq!(
            replaced.last().unwrap(),
            "exec \"$HOME/.yi-agent/bin/0.1.19/yi-agent\" app-server attach --replace"
        );
        assert!(replaced
            .windows(2)
            .any(|p| p[0] == "-o" && p[1] == "ControlPath=/tmp/m.sock"));
        // `--replace` 只由这一个函数决定；stop 命令永远不带它。
        assert_eq!(
            replaced.last().unwrap().matches("--replace").count(),
            1,
            "{replaced:?}"
        );
    }

    /// 既有签名 `remote_argv_with_mux` 就是 `replace == false` 的那一档。
    #[test]
    fn remote_argv_with_mux_is_identical_to_options_without_replace() {
        let mux = Path::new("/tmp/m.sock");
        assert_eq!(
            remote_argv_with_mux(&server(), "0.1.19", Some(mux)).unwrap(),
            remote_argv_with_options(&server(), "0.1.19", Some(mux), false).unwrap()
        );
    }

    /// 停止远端常驻进程：`app-server stop`，同一套 ssh 选项与安全校验。
    #[test]
    fn remote_stop_argv_with_mux_runs_app_server_stop() {
        let mux = Path::new("/tmp/m.sock");
        let argv = remote_stop_argv_with_mux(&server(), "0.1.19", Some(mux)).unwrap();
        assert_eq!(
            argv.last().unwrap(),
            "exec \"$HOME/.yi-agent/bin/0.1.19/yi-agent\" app-server stop"
        );
        assert_eq!(argv[argv.len() - 2], "dev@10.0.0.5");
        for expected in [
            "BatchMode=yes",
            "ConnectTimeout=20",
            "StrictHostKeyChecking=yes",
            "ControlMaster=auto",
            "ControlPath=/tmp/m.sock",
            "ControlPersist=60",
        ] {
            assert!(
                argv.windows(2)
                    .any(|pair| pair[0] == "-o" && pair[1] == expected),
                "missing `-o {expected}`: {argv:?}"
            );
        }
        assert!(
            !argv.last().unwrap().contains("--replace"),
            "stop must never ask for a replacement"
        );
    }

    /// stop 与 attach 走同一道安全闸：非法主机/版本拼不出命令。
    #[test]
    fn remote_stop_argv_rejects_unsafe_host_and_version() {
        let mut bad = server();
        bad.host = "dev@10.0.0.5;id".into();
        assert!(matches!(
            remote_stop_argv_with_mux(&bad, "0.1.19", None),
            Err(ProfileError::Host(_))
        ));
        assert!(matches!(
            remote_stop_argv_with_mux(&server(), "../../etc/passwd", None),
            Err(ProfileError::Version(_))
        ));
    }

    /// stop 也带 `-p`（端口）：非默认端口的主机才连得上。
    #[test]
    fn remote_stop_argv_carries_the_port() {
        let mut with_port = server();
        with_port.port = Some(2222);
        let argv = remote_stop_argv_with_mux(&with_port, "0.1.19", None).unwrap();
        let index = argv.iter().position(|arg| arg == "-p").expect("-p present");
        assert_eq!(argv[index + 1], "2222");
        assert_eq!(argv[index + 2], "dev@10.0.0.5");
        assert!(!argv.iter().any(|arg| arg.contains("Control")), "{argv:?}");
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
