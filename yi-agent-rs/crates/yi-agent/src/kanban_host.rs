//! `yi-agent kanban-host`:单项目无头看板宿主(隐藏子命令)。
//!
//! 存在的理由:用户在一个**没有桌面端在线**的终端里 `/kanban start`,看板卡片
//! 仍然需要被推进。本模块提供那条路径上的三件东西:
//!
//! 1. [`acquire_tui_kanban_lease`] —— TUI 启动时拿一把 `tui-kanban.lease` 的
//!    **共享锁**,活多久持多久。它是「还有 TUI 想看这个看板吗」的唯一信号。
//! 2. [`spawn_kanban_host_detached`] —— 把宿主拉起来并立刻脱离 TUI 的进程组,
//!    使 TUI 退出后它还能把收尾做完(排空、让位、停 daemon)。
//! 3. [`run_kanban_host`] —— 宿主本体:单实例、唤醒项目 daemon、跑单项目驱动
//!    循环,并按退出原因决定要不要停 daemon。
//!
//! 三把锁的路径**全部**经 [`crate::runtime_directory_for`] 解析。它最终落到
//! [`yi_agent_store::scope::runtime_directory`],会读 `YI_AGENT_RUNTIME_DIR`。
//! 这是隔离实例的关键:TUI、宿主、桌面端 app-server 的驱动循环、监督器起的
//! daemon 必须看到**同一批**文件,否则各持各的锁,互斥与租约就都成了摆设。

use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::Context as _;

use crate::config::Cli;
use yi_agent_app_server::{
    SingleProjectDriverConfig, SingleProjectExitReason, serve_single_project_driver,
};
use yi_agent_store::flock::{self, FileLock};

/// 在 `runtime_dir` 下取 TUI 的共享租约。
///
/// 共享(`LOCK_SH`)是刻意的:同一项目可以同时开多个 TUI 窗口,每个窗口各持一份,
/// 全部退出后内核才真正放锁——这正是「还有没有人需要这个看板」的判据。
///
/// 返回 `None` 表示取不到(目录不可写等)。调用方**不应**因此拒绝启动 TUI:
/// 租约只影响「无桌面端时看板还能不能继续跑」,不该影响终端本身能不能用。
pub(crate) fn acquire_tui_kanban_lease_at(runtime_dir: &Path) -> Option<FileLock> {
    flock::acquire_shared(&flock::tui_kanban_lease_path(runtime_dir)).ok()
}

/// 按项目的运行目录取 TUI 共享租约。
pub(crate) fn acquire_tui_kanban_lease(workdir: &Path) -> Option<FileLock> {
    let runtime_dir = crate::runtime_directory_for(workdir);
    acquire_tui_kanban_lease_at(&runtime_dir)
}

/// 拉起一个脱离当前 TUI 的无头看板宿主。
///
/// `setsid()` 是关键:TUI 退出时会给自己所在的进程组发信号,宿主若还在组里就会被
/// 一起带走,排空与让位都来不及做。新会话(以及随之脱离的进程组)让宿主活到它自己
/// 决定退出为止。
pub(crate) fn spawn_kanban_host_detached(project: &Path) -> Result<(), String> {
    let exe = std::env::current_exe()
        .map_err(|error| format!("无法定位 yi-agent 可执行文件：{error}"))?;
    let mut command = Command::new(exe);
    command
        .arg("kanban-host")
        .arg("--project")
        .arg(project)
        // 三个标准流都断开:宿主是后台进程,任何一端连着终端都会在终端关闭时
        // 收到 SIGTTIN/SIGTTOU,或在缓冲区写满后阻塞。
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        // SAFETY: `setsid` 是 async-signal-safe 的,且这是 `pre_exec` 允许的动作
        // (只调用系统调用,不分配、不加锁、不碰 stdio)。
        unsafe {
            command.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
    }

    // Windows 没有 setsid:CREATE_NEW_PROCESS_GROUP 让宿主不随 TUI 的进程组
    // 一起退出,DETACHED_PROCESS 与 CREATE_NO_WINDOW 让它不继承控制台、不弹窗。
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NEW_PROCESS_GROUP | DETACHED_PROCESS | CREATE_NO_WINDOW);
    }

    command
        .spawn()
        .map(|_child| ())
        .map_err(|error| format!("无法启动看板宿主：{error}"))
}

/// 宿主本体。
///
/// 单实例由 `tui-kanban-host.lock` 保证:第二次 `/kanban start` 撞上已有的宿主
/// 就直接 `Ok(())`,幂等复用而不是并存两个驱动者。
pub(crate) fn run_kanban_host(cli: &Cli, project: &Path) -> anyhow::Result<()> {
    let project = project
        .canonicalize()
        .with_context(|| format!("无法解析项目路径：{}", project.display()))?;
    let runtime_dir = crate::runtime_directory_for(&project);
    // 与 app-server 同源:桌面端在线标识与 resident 表都在实例根下。
    let instance_home =
        yi_agent_store::paths::instance_home().unwrap_or_else(|| project.join(".yi-agent"));

    // 绑到命名局部而不是 `_`:锁必须活到本函数返回,提前 drop 就等于没锁。
    let _host_lock =
        match flock::try_acquire_exclusive(&flock::tui_kanban_host_lock_path(&runtime_dir)) {
            Ok(Some(lock)) => lock,
            // 已有宿主在跑:这是正常的幂等路径,静默 `exit 0`。
            Ok(None) => return Ok(()),
            Err(error) => {
                // 拿不到锁既不是「已有宿主」也不是「一切正常」。继续跑会让两个宿主
                // 并存(它们仍会被 session-driver.lock 串行化,但没必要多一个进程),
                // 所以如实报错而不是假装成功。
                return Err(error).with_context(|| {
                    format!(
                        "无法获取看板宿主锁：{}",
                        flock::tui_kanban_host_lock_path(&runtime_dir).display()
                    )
                });
            }
        };

    // 项目 daemon 承载 `superpowers-kanban` 插件。失败不阻止宿主启动:宿主自己
    // 也能通过 `daemon::ensure_running` 的下一次调用拉起来,而此刻报错退出会让
    // 用户的一次 `/kanban start` 变成静默失败。
    match yi_agent_supervisors::daemon::ensure_running(&project) {
        Ok(true) => {}
        Ok(false) => {
            tracing::warn!(
                project = %project.display(),
                "project daemon did not answer after ensure_running; continuing"
            );
        }
        Err(error) => {
            tracing::warn!(
                project = %project.display(),
                error = %error,
                "failed to start project daemon; continuing"
            );
        }
    }

    let (mut cfg, live_settings) = crate::config::load_lenient_with_binding(cli)?;
    cfg.workdir = project.clone();

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("无法创建看板宿主的 tokio 运行时")?;
    let exit_reason = runtime.block_on(serve_single_project_driver(
        SingleProjectDriverConfig {
            project: project.clone(),
            instance_home: instance_home.clone(),
            runtime_dir: runtime_dir.clone(),
            cfg,
            models_path: yi_agent_runtime::models::models_path(),
        },
        Some(live_settings),
    ));

    match exit_reason {
        // 桌面端接管:项目 daemon 与看板进程**零重启**,谁都不该在这里被动。
        SingleProjectExitReason::YieldedToDesktop => {}
        SingleProjectExitReason::Uninstalled | SingleProjectExitReason::AllTuisExited => {
            // 只有确认桌面端不在线才停 daemon。桌面端在线时它可能正在用同一个
            // daemon 服务别的窗口,甚至已经接手了这个项目——停掉就是打断用户的活。
            //
            // 探测**出错**时按「在线」处理(即不停):探不出来不等于不在线,而误停
            // 一个与桌面端共用的 daemon 会打断用户正在跑的任务,代价远大于留下一个
            // 本可收敛的进程(监督循环会按自身策略收尾)。
            let desktop_online = match flock::is_exclusive_held(&flock::app_server_lock_path(
                &instance_home,
            )) {
                Ok(held) => held,
                Err(error) => {
                    tracing::warn!(
                        instance_home = %instance_home.display(),
                        error = %error,
                        "cannot probe app-server.lock; assuming desktop online and leaving the daemon alone"
                    );
                    true
                }
            };
            if !desktop_online && let Err(error) = yi_agent_supervisors::daemon::stop(&project) {
                // 停不下来是收尾瑕疵,不该翻转退出码:用户要的结果(看板不再跑)
                // 已经达成,daemon 会由监督循环按自身策略收敛。
                tracing::warn!(
                    project = %project.display(),
                    error = %error,
                    "failed to stop project daemon after kanban-host exit"
                );
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tui_lease_holds_shared_lock_until_dropped() {
        let dir = tempfile::tempdir().unwrap();
        // 钉死到临时目录,而不是走环境变量解析器:这条测试要的是**锁语义**,
        // 不能让开发机上导出的 `YI_AGENT_RUNTIME_DIR` 把它指到真实 daemon 的
        // 租约文件上。
        let runtime_dir = dir.path().join("runtime");
        let lease_path = flock::tui_kanban_lease_path(&runtime_dir);

        let lease_a = acquire_tui_kanban_lease_at(&runtime_dir).expect("lease a");
        let lease_b = acquire_tui_kanban_lease_at(&runtime_dir).expect("lease b");
        assert!(
            flock::try_acquire_exclusive(&lease_path).unwrap().is_none(),
            "two live TUIs must block an exclusive probe"
        );

        drop(lease_a);
        assert!(
            flock::try_acquire_exclusive(&lease_path).unwrap().is_none(),
            "one live TUI must still block an exclusive probe"
        );

        drop(lease_b);
        assert!(
            flock::try_acquire_exclusive(&lease_path).unwrap().is_some(),
            "the last TUI dropping its lease must free the file"
        );
    }
}
