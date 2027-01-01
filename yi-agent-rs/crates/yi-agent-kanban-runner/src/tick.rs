//! 看板推进的纯文案部分。
//!
//! 会话的创建、对账与槽位记账仍不在插件主循环里：决策入口是
//! `BoardService::driver_step`（宿主经 `driver/next` 拉一拍），主循环只消费
//! inbox 与做收敛扫描。这里只剩「给会话的 objective 文案」——它由 `driver_step`
//! 随动作交给宿主，措辞本身是契约。

use std::path::Path;

/// 卡片会话**首轮**的 objective：把计划跑完、把集成选项摆给用户，并接管卡片状态。
///
/// 文案是跨进程契约（宿主不复刻，spec §4.3），三段措辞不能删：
/// `Never merge yourself`（合并要单独走名额，见 [`merge_objective`]）、
/// 并行偏好（`Prefer parallelism` 只给只读子代理；代码改动留在同一条 worktree 里，
/// 否则模型会为每个子任务造一份嵌套 worktree，把一次构建放大成 N 次）
/// 与「你负责这张卡的状态」。最后一段是本次改造的核心——看板不再猜，模型不写
/// 状态卡片就停在原处。
pub fn engagement_objective(card: &yi_agent_kanban_core::card::Card) -> String {
    engagement_objective_for_paths(
        &card.plan_path.display().to_string(),
        &card.spec_path.display().to_string(),
    )
}

/// [`engagement_objective`] 的「带看板落点」形态：`driver_step` 用它。
///
/// 比 [`engagement_objective`] 多一层保险——把这张卡的 `card_id` 与绝对
/// `state_dir` 写进兜底命令。`--self` 依赖 shell 被注入了环境变量，冷恢复或
/// shell 环境丢失时它就不灵；显式命令让模型在任何情况下都能写回状态。
pub fn engagement_objective_in(
    card: &yi_agent_kanban_core::card::Card,
    state_dir: &Path,
) -> String {
    engagement_objective_for_paths_in(
        &card.plan_path.display().to_string(),
        &card.spec_path.display().to_string(),
        &card.id.0,
        state_dir,
    )
}

/// [`engagement_objective`] 的路径形态：给「卡片已不在本拍快照里」的退化情形用。
pub fn engagement_objective_for_paths(plan_path: &str, spec_path: &str) -> String {
    engagement_objective_for_paths_in(plan_path, spec_path, "", Path::new(""))
}

/// 实现轮 objective 的完整形态：`card_id`/`state_dir` 非空时附上显式兜底命令。
///
/// 文案是跨进程契约（宿主不复刻，spec §4.3），三段措辞不能删：`Never merge
/// yourself`（合并要单独走名额）、并行偏好（`Prefer parallelism`，只给只读子代理：
/// 嵌套编译 worktree 会把一次构建放大成 N 次，所以代码改动必须留在这一条
/// worktree 里）、以及「你负责这张卡的状态」。第二段是本次改造的核心——看板
/// **不会**自动检测 `awaiting_merge`，必须由本会话在结束回合前主动写，且给出
/// `--self` 与显式 `--state-dir` 双保险。
pub fn engagement_objective_for_paths_in(
    plan_path: &str,
    spec_path: &str,
    card_id: &str,
    state_dir: &Path,
) -> String {
    let fallback = if !card_id.is_empty() && !state_dir.as_os_str().is_empty() {
        let quoted_card = shell_quote(card_id);
        let quoted_state = shell_quote(&state_dir.display().to_string());
        format!(
            " If those env vars are missing (for example after a session restore), run \
             `yi-agent kanban state {quoted_card} <state> --state-dir {quoted_state}`."
        )
    } else {
        String::new()
    };
    format!(
        "Implement the plan at {plan_path} following its spec at {spec_path}. \
         Work only in this worktree. When you need changes in another crate or file, edit them \
         here rather than touching the main checkout. Use \
         superpowers:subagent-driven-development (or superpowers:executing-plans) to execute \
         it, then superpowers:finishing-a-development-branch to present the integration \
         options to the user. Follow the plan strictly and verify before reporting done. \
         Never create nested git worktrees with separate build directories (such as \
         `.worktrees/sdd/*` or any nested worktree that triggers an independent `cargo` \
         build) inside this card's worktree. Prefer parallelism for read-only research and \
         exploration via read-only subagents; for code changes, work inside this single \
         worktree sequentially or across conflict-free modules unless a real dependency or \
         shared mutable state forces serial order. Never merge yourself — the board owns \
         the merge gate. If you are blocked, report BLOCKED.\n\n\
         You own this card's kanban state. The board cannot detect `awaiting_merge` \
         or any other state on its own, and never guesses it. Before ending your \
         turn, you MUST update the card state via CLI: run \
         `yi-agent kanban state --self <state>` (the plugin injects \
         SUPERPOWERS_KANBAN_CARD and SUPERPOWERS_KANBAN_STATE_DIR into your shell).{fallback} \
         Specifically: run `yi-agent kanban state --self awaiting_merge` as soon \
         as the plan implementation and verification are complete and ready for \
         review/merge; run `yi-agent kanban state --self needs_you --detail '<reason>'` \
         when you are waiting on a user decision or intervention; run \
         `yi-agent kanban state --self failed --detail '<reason>'` when an \
         environment blocker prevents progress; and only use `done` once the branch \
         is actually merged (do not write `done` in this implementation turn). \
         Only this main session updates card state; spawned subagents must NEVER \
         run `yi-agent kanban state`."
    )
}

/// 把一个 shell 参数安全地包起来（单引号 + 内部单引号转义）。
///
/// 合并指令里会带上分支名、两个目录和一个绝对 state-dir——它们都来自看板数据或
/// 用户输入，不能直接拼进命令。用 `sh -c` 的往返测试锁住这个行为。
pub fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\"'\"'"))
}

/// 实现卡续跑回合的 objective：**自包含**的一轮合并指令（spec §9）。
///
/// "自包含"是这次需求的硬要求。热会话（原会话还活着）可能仍然记得开发阶段的
/// 范围限制——"只在开发树里工作"、"Never merge yourself"。所以这段话必须：
///
/// - 明确说**本轮授权替代**那条旧的范围限制（但不替代任何权限/sandbox 规则）；
/// - 给出卡片 id、源分支、base、开发树、目标树、**绝对** state-dir，
///   不依赖 `state --self` 的环境变量（冷装配才注入 env，热会话没有）；
/// - 说清 daemon 已经持着名额，不要再 `merge-request`；
/// - 合并前记下 `PRE_MERGE=$(git rev-parse HEAD)`，合并后**同步**跑路径感知的合并门禁
///   `cd yi-agent-rs && just ci-merge "$PRE_MERGE"`；门禁失败且修不好就 `git reset --hard`
///   回滚到 `$PRE_MERGE` 并回报 `needs_you`，只有门禁过了才报 `done`；
/// - 要求合并与验证**同步等待**结束，不留还能写目标树的后台进程；
/// - 不 push、不删源分支、不删开发树（删了以后就无法冷恢复原会话）。
pub fn queued_merge_objective(
    card_id: &str,
    source: &str,
    base: &str,
    development_workdir: &Path,
    target_workdir: &Path,
    state_dir: &Path,
) -> String {
    let card = shell_quote(card_id);
    let source = shell_quote(source);
    let base = shell_quote(base);
    let development = shell_quote(&development_workdir.display().to_string());
    let target = shell_quote(&target_workdir.display().to_string());
    let state = shell_quote(&state_dir.display().to_string());
    format!(
        "This card ({card}) was authorized for merge by the user. This turn **replaces** the \
         earlier scope restriction that told you to work only in the development worktree and \
         never to merge; that restriction is now lifted for this card. It does **not** lift any \
         permission or sandbox rule: keep using the same approval flow as before, and if the \
         target tree cannot be authorized, stop and report needs_you instead of widening \
         access.\n\n\
         The development worktree {development} is where this conversation started; it is only \
         used to locate this session.\n\n\
         In the target worktree {target}, record `PRE_MERGE=$(git rev-parse HEAD)`, then take \
         {source} into {base}: run `git merge --no-ff {source}` (resolving any conflicts in place \
         and committing the merge commit); do not merge inside the development worktree.\n\
         The merge slot is already held by the daemon — do **not** call \
         `yi-agent kanban merge-request`.\n\
         Run the merge and the project's verification **synchronously** in {target}: \
         `cd yi-agent-rs && just ci-merge \"$PRE_MERGE\"`. Wait for the verification command and \
         any writers to exit before proceeding; do not leave background builds, tests, or git \
         processes running when you report the outcome.\n\
         If `just ci-merge \"$PRE_MERGE\"` fails and cannot be safely fixed in this turn, roll back \
         `{base}` in {target} with `git reset --hard \"$PRE_MERGE\"` and report \
         `yi-agent kanban state {card} needs_you --detail '<reason>' --state-dir {state}`.\n\
         Do not push, do not delete the source branch, and do not delete the development worktree.\n\
         When verification succeeds and `git merge-base --is-ancestor {source} {base}` succeeds, \
         report `yi-agent kanban state {card} done --state-dir {state}`.\n\
         Do not call `yi-agent kanban merge-finish` — the daemon releases the merge slot once your \
         turn ends."
    )
}

/// 失联实现卡手动「恢复并继续」回合的 objective。
///
/// 明确说明这是用户手动触发的续跑：先检查当前 worktree 实际进度，不重复已完成并
/// 验证通过的工作，继续完成剩余计划并显式用 `--state-dir` 回写卡片状态。
pub fn stale_resume_objective(
    card_id: &str,
    plan_path: &str,
    spec_path: &str,
    state_dir: &Path,
) -> String {
    let card = shell_quote(card_id);
    let state = shell_quote(&state_dir.display().to_string());
    format!(
        "The user manually requested resuming this stale kanban implementation session \
         for card {card} (plan: {plan_path}, spec: {spec_path}). The previous host session \
         was unloaded or interrupted before the card finished.\n\n\
         First inspect the current worktree state (`git status`, `git log`, and existing \
         changes) to see what has already been completed and verified. Do not redo work \
         that is already committed and verified; continue executing the remaining tasks \
         in {plan_path} following {spec_path}, and run the required verification. Work \
         only in this worktree. Never merge yourself.\n\n\
         Before ending your turn, you MUST update the card state via CLI using explicit \
         card id and state directory (do not rely solely on `--self` after a cold restore):\n\
         - When implementation and verification are complete and ready for review/merge:\n  \
           `yi-agent kanban state {card} awaiting_merge --state-dir {state}`\n\
         - When you need a user decision or intervention:\n  \
           `yi-agent kanban state {card} needs_you --detail '<reason>' --state-dir {state}`\n\
         - When an environment blocker prevents progress:\n  \
           `yi-agent kanban state {card} failed --detail '<reason>' --state-dir {state}`\n\
         Do not write `done` in this implementation turn. Only this main session updates \
         card state; spawned subagents must NEVER call `yi-agent kanban state`."
    )
}

/// 独立合并卡的 objective：**另一段**文案。
///
/// 与实现轮分开是刻意的（spec §4.6）：同一条「Never merge yourself」若也用在
/// 合并轮上，合并就会被自己禁止。但它同样**不**授权裸 `git merge`——名额是
/// 项目级锁（`merge.lock`），同一时刻只允许一个进程合并，所以流程仍是
/// `merge-request` → 合并 → `merge-finish`，与用户在会话里发话时一致。
pub fn merge_objective(source: &str, base: &str, workdir: &Path) -> String {
    format!(
        "This card exists to merge the branch {source} into {base}. \
         Do not run git merge directly: first take the project merge slot with \
         `yi-agent kanban merge-request <card-id>`, then merge in the worktree it \
         returns ({workdir} is this session's tree, which may not be the right one). \
         Resolve any conflicts in place and commit the merge. \
         Do not push and do not delete the source branch. \
         Then release the slot with `yi-agent kanban merge-finish <card-id>` and \
         record the outcome with `yi-agent kanban state --self <state>`: `done` when \
         `git merge-base --is-ancestor {source} {base}` succeeds, otherwise \
         `needs_you` with the reason.",
        workdir = workdir.display(),
    )
}

/// 旧名，保留以免动到既有调用方与既有测试。
///
/// 它是实现轮文案的别名：合并轮文案是**另一段**（[`merge_objective`]），
/// 这个函数永不返回它。`driver_step` 自己走 [`engagement_objective`]。
pub fn objective_for(card: &yi_agent_kanban_core::card::Card) -> String {
    engagement_objective(card)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Local, TimeZone};
    use yi_agent_kanban_core::board::Board;
    use yi_agent_kanban_core::card::CardId;

    fn board_with(ids: &[&str]) -> Board {
        let mut board = Board::new();
        for (index, id) in ids.iter().enumerate() {
            board.enqueue(
                CardId::new(*id),
                format!("{id}.spec.md").into(),
                format!("{id}.plan.md").into(),
                Local
                    .with_ymd_and_hms(2026, 10, 1, index as u32, 0, 0)
                    .single()
                    .unwrap(),
            );
        }
        board
    }

    #[test]
    fn the_objective_carries_the_plan_spec_and_constraints() {
        let board = board_with(&["a"]);
        let card = board.get(&CardId::new("a")).unwrap().clone();
        let objective = objective_for(&card);
        assert!(objective.contains("a.plan.md"));
        assert!(objective.contains("a.spec.md"));
        assert!(objective.contains("Never merge yourself"));
        assert!(objective.contains("BLOCKED"));
        assert!(objective.contains("Prefer parallelism"), "{objective}");
    }

    /// 带看板落点的实现轮文案：保留旧契约（`Never merge yourself` / `BLOCKED` /
    /// `Prefer parallelism`），同时要求主动回写 `awaiting_merge` / `needs_you` /
    /// `failed`，并在环境变量缺失时给出带显式 `--state-dir` 的兜底命令。
    #[test]
    fn engagement_objective_in_includes_explicit_state_dir_fallback_and_awaiting_merge_rule() {
        let board = board_with(&["card-1"]);
        let card = board.get(&CardId::new("card-1")).unwrap().clone();
        let objective = engagement_objective_in(
            &card,
            Path::new("/repo with space/.yi-agent/superpowers-kanban"),
        );

        assert!(objective.contains("Never merge yourself"), "{objective}");
        assert!(objective.contains("BLOCKED"), "{objective}");
        assert!(objective.contains("Prefer parallelism"), "{objective}");
        assert!(objective.contains("SUPERPOWERS_KANBAN_CARD"), "{objective}");
        assert!(
            objective.contains("SUPERPOWERS_KANBAN_STATE_DIR"),
            "{objective}"
        );
        assert!(
            objective.contains("yi-agent kanban state --self awaiting_merge"),
            "{objective}"
        );
        assert!(
            objective.contains(
                "yi-agent kanban state 'card-1' <state> --state-dir \
                 '/repo with space/.yi-agent/superpowers-kanban'"
            ),
            "{objective}"
        );
        assert!(objective.contains("needs_you"), "{objective}");
        assert!(objective.contains("failed"), "{objective}");
    }

    /// `state_dir` 含空格或单引号时，兜底命令必须经 `shell_quote` 转义，不能让
    /// 模型拿到一条会被 shell 拆开的命令（spec §4 测试策略）。
    #[test]
    fn engagement_objective_in_quotes_a_state_dir_with_spaces_and_quotes() {
        let board = board_with(&["card-1"]);
        let card = board.get(&CardId::new("card-1")).unwrap().clone();
        let objective = engagement_objective_in(&card, Path::new("/p/a'b c/.yi-agent/kanban"));
        assert!(
            objective.contains(
                "yi-agent kanban state 'card-1' <state> --state-dir \
                 '/p/a'\"'\"'b c/.yi-agent/kanban'"
            ),
            "{objective}"
        );
    }

    /// 实现轮文案是契约（宿主不复刻，spec §4.3）：改动会静默改变所有新会话的
    /// 行为，所以这里逐字钉住。旧约束（`Never merge yourself` / `BLOCKED`）必须
    /// 还在——新加的职责说明不能把它们挤掉。并行偏好同样钉住：它只陈述偏好，
    /// 不解除任何依赖，也不许被写成「无条件并行」。
    #[test]
    fn the_engagement_objective_is_verbatim() {
        let board = board_with(&["a"]);
        let card = board.get(&CardId::new("a")).unwrap().clone();
        assert_eq!(
            engagement_objective(&card),
            "Implement the plan at a.plan.md following its spec at a.spec.md. \
             Work only in this worktree. When you need changes in another crate or file, edit them \
             here rather than touching the main checkout. Use \
             superpowers:subagent-driven-development (or superpowers:executing-plans) to execute \
             it, then superpowers:finishing-a-development-branch to present the integration \
             options to the user. Follow the plan strictly and verify before reporting done. \
             Never create nested git worktrees with separate build directories (such as \
             `.worktrees/sdd/*` or any nested worktree that triggers an independent `cargo` \
             build) inside this card's worktree. Prefer parallelism for read-only research and \
             exploration via read-only subagents; for code changes, work inside this single \
             worktree sequentially or across conflict-free modules unless a real dependency or \
             shared mutable state forces serial order. Never merge yourself — the board owns \
             the merge gate. If you are blocked, report BLOCKED.\n\n\
             You own this card's kanban state. The board cannot detect `awaiting_merge` \
             or any other state on its own, and never guesses it. Before ending your \
             turn, you MUST update the card state via CLI: run \
             `yi-agent kanban state --self <state>` (the plugin injects \
             SUPERPOWERS_KANBAN_CARD and SUPERPOWERS_KANBAN_STATE_DIR into your shell). \
             Specifically: run `yi-agent kanban state --self awaiting_merge` as soon \
             as the plan implementation and verification are complete and ready for \
             review/merge; run `yi-agent kanban state --self needs_you --detail '<reason>'` \
             when you are waiting on a user decision or intervention; run \
             `yi-agent kanban state --self failed --detail '<reason>'` when an \
             environment blocker prevents progress; and only use `done` once the branch \
             is actually merged (do not write `done` in this implementation turn). \
             Only this main session updates card state; spawned subagents must NEVER \
             run `yi-agent kanban state`."
        );
    }

    /// 嵌套编译 worktree 会把一次构建变成 N 次：模型照着「dispatch subagents in
    /// parallel」在卡片 worktree 里再造 `.worktrees/sdd/t1..t5`，每个都触发一份
    /// 独立的 `cargo` 构建，磁盘与 CPU 一起被放大。文案必须显式禁止，并把并行
    /// 限定在只读子代理上（spec §3.3）。
    #[test]
    fn the_engagement_objective_forbids_nested_compiling_worktrees() {
        let msg = engagement_objective_for_paths_in(
            "docs/superpowers/specs/x.md",
            "docs/superpowers/plans/x.md",
            "card-1",
            Path::new("/p/.yi-agent/superpowers-kanban"),
        );
        assert!(msg.contains("Never create nested git worktrees"));
        assert!(msg.contains(".worktrees/sdd/*"));
        assert!(msg.contains("read-only subagents"));
        assert!(msg.contains("inside this single worktree"));
    }

    /// 模型必须知道「状态归你管」这件事，且知道**怎么**管（动词名 + 环境变量）。
    /// 只写「请维护状态」而不给命令，等于没写。
    #[test]
    fn the_objective_tells_the_session_it_owns_the_card_state() {
        let board = board_with(&["a"]);
        let card = board.get(&CardId::new("a")).unwrap().clone();
        let objective = engagement_objective(&card);
        assert!(objective.contains("yi-agent kanban state"), "{objective}");
        assert!(objective.contains("--self"), "{objective}");
        assert!(objective.contains("SUPERPOWERS_KANBAN_CARD"), "{objective}");
        assert!(objective.contains("Never merge yourself"), "{objective}");
        assert!(objective.contains("BLOCKED"), "{objective}");
    }

    /// 并行偏好不能变成「无条件并行」：文案必须把并行限定在只读子代理（研究/探索），
    /// 代码改动留在同一条 worktree 里，并给出串行的例外（真依赖 / 共享可变状态）。
    /// 否则模型会把有依赖的任务也拆开并行，甚至为每个子任务造一份嵌套 worktree
    /// （每份都要独立 `cargo` 构建，代价被放大 N 倍）。
    /// 也不许与「别自己合并」冲突——并行是开发阶段的事，合并仍走名额。
    #[test]
    fn the_parallel_preference_keeps_its_exceptions() {
        let board = board_with(&["a"]);
        let card = board.get(&CardId::new("a")).unwrap().clone();
        let objective = engagement_objective(&card);
        assert!(objective.contains("Prefer parallelism"), "{objective}");
        assert!(
            objective.contains("for read-only research and exploration via read-only subagents"),
            "并行只给只读子代理: {objective}"
        );
        assert!(
            objective.contains("inside this single worktree sequentially"),
            "代码改动不许另开 worktree: {objective}"
        );
        assert!(
            objective.contains("dependency or shared mutable state"),
            "必须留下串行的例外: {objective}"
        );
        assert!(objective.contains("Never merge yourself"), "{objective}");
    }

    /// 合并轮是**另一段**文案：明确要求执行合并、指名 source/base/workdir，
    /// 且不再带着「别合并」那句自相矛盾的约束。
    #[test]
    fn the_merge_objective_asks_for_the_merge_and_names_source_base_and_workdir() {
        let objective = merge_objective("kanban/card-1", "main", Path::new("/w/card-1"));
        assert!(objective.contains("kanban/card-1"), "{objective}");
        assert!(objective.contains("main"), "{objective}");
        assert!(objective.contains("/w/card-1"), "{objective}");
        assert!(objective.to_lowercase().contains("merge"), "{objective}");
        assert!(
            !objective.contains("Never merge yourself"),
            "合并轮不能被上一段的禁令捆住：{objective}"
        );
        // 但也不能授权裸 merge：名额是项目级锁，绕过去就会两条分支同改主检出。
        assert!(objective.contains("merge-request"), "{objective}");
        assert!(objective.contains("merge-finish"), "{objective}");
        assert!(
            objective.contains("Do not run git merge directly"),
            "{objective}"
        );
        // 本地动作的边界仍要说清楚。
        assert!(objective.contains("Do not push"), "{objective}");
        assert!(
            !objective.contains("delete the source branch. When")
                || objective.contains("do not delete the source branch"),
            "{objective}"
        );
    }

    fn flat(text: &str) -> String {
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    /// 续跑指令必须自包含:明确 card id、两个目录、绝对 state-dir,且要求
    /// 同步等待——不能留还能写目标树的后台进程（spec §9）。
    #[test]
    fn merge_authorization_is_explicit_and_location_safe() {
        let text = queued_merge_objective(
            "card-1",
            "kanban/card-1",
            "main",
            Path::new("/w/dev"),
            Path::new("/w/base tree"),
            Path::new("/p/.yi-agent/kanban"),
        );
        assert!(text.contains("card-1"));
        assert!(text.contains("--state-dir '/p/.yi-agent/kanban'"));
        assert!(text.contains("'/w/base tree'"));
        assert!(text.contains("'/w/dev'"));
        assert!(!text.contains("<card-id>"));
        assert!(!text.contains("state --self"));
        assert!(!text.contains("release the slot with"));
        let flat = flat(&text);
        assert!(flat.contains("merge slot is already held"), "{flat}");
        assert!(
            flat.contains("do **not** call `yi-agent kanban merge-request`"),
            "{flat}"
        );
        // 同步等待是硬要求:后台进程能写目标树就等于没合完。
        assert!(flat.contains("**synchronously**"), "{flat}");
        // 本轮授权替代旧的范围限制,但不替代权限/sandbox。
        assert!(
            flat.contains("replaces the earlier scope restriction")
                || flat.contains("**replaces** the earlier scope restriction"),
            "{flat}"
        );
        assert!(
            flat.contains("does **not** lift any permission or sandbox rule"),
            "{flat}"
        );
        assert!(flat.contains("Do not push"), "{flat}");
        assert!(
            flat.contains("do not delete the development worktree"),
            "{flat}"
        );
        // 合并前记下 HEAD，合并后跑路径感知的合并门禁，失败则回滚并回报 needs_you。
        assert!(text.contains("PRE_MERGE=$(git rev-parse HEAD)"), "{text}");
        assert!(text.contains("git merge --no-ff 'kanban/card-1'"), "{text}");
        assert!(
            text.contains("cd yi-agent-rs && just ci-merge \"$PRE_MERGE\""),
            "{text}"
        );
        assert!(text.contains("git reset --hard \"$PRE_MERGE\""), "{text}");
        assert!(
            text.contains(
                "yi-agent kanban state 'card-1' needs_you --detail '<reason>' --state-dir '/p/.yi-agent/kanban'"
            ),
            "{text}"
        );
    }

    #[test]
    fn stale_resume_objective_includes_continuation_and_explicit_state_commands() {
        let objective = stale_resume_objective(
            "card-1",
            "docs/superpowers/plans/p.md",
            "docs/superpowers/specs/s.md",
            Path::new("/repo/.yi-agent/superpowers-kanban"),
        );
        assert!(
            objective.contains("docs/superpowers/plans/p.md"),
            "{objective}"
        );
        assert!(
            objective.contains("docs/superpowers/specs/s.md"),
            "{objective}"
        );
        assert!(objective.contains("Never merge yourself"), "{objective}");
        assert!(
            objective.contains(
                "yi-agent kanban state 'card-1' awaiting_merge --state-dir '/repo/.yi-agent/superpowers-kanban'"
            ),
            "{objective}"
        );
        assert!(
            objective.contains(
                "yi-agent kanban state 'card-1' needs_you --detail '<reason>' --state-dir '/repo/.yi-agent/superpowers-kanban'"
            ),
            "{objective}"
        );
        assert!(
            objective.contains(
                "yi-agent kanban state 'card-1' failed --detail '<reason>' --state-dir '/repo/.yi-agent/superpowers-kanban'"
            ),
            "{objective}"
        );
    }

    /// 单引号、空格、`$` 都必须原样到达 shell,不能被解释或截断。
    ///
    /// 仅 Unix：`sh` 与 POSIX 单引号引用语法都是 Unix 约定。
    #[cfg(unix)]
    #[test]
    fn shell_quoting_survives_a_real_shell_round_trip() {
        for value in [
            "plain",
            "with space",
            "quote's here",
            "$HOME and $(id)",
            "semi;colon and other-command",
            "back slash",
        ] {
            let quoted = shell_quote(value);
            let output = std::process::Command::new("sh")
                .arg("-c")
                .arg(format!("printf %s {quoted}"))
                .output()
                .expect("sh runs");
            assert!(output.status.success(), "sh failed for {value:?}");
            assert_eq!(
                String::from_utf8_lossy(&output.stdout),
                value,
                "quoting must round-trip {value:?}"
            );
        }
    }

    /// 一条含注入内容的参数不能真的执行里面的命令。
    ///
    /// 仅 Unix：需要真实 `sh` 来验证引用；`shell_quote` 本身的纯函数性质在
    /// 各平台都仍被其他测试覆盖。
    #[cfg(unix)]
    #[test]
    fn shell_quoting_does_not_execute_injected_commands() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("marker");
        let attack = format!("x; touch {}", marker.display());
        let quoted = shell_quote(&attack);
        let output = std::process::Command::new("sh")
            .arg("-c")
            .arg(format!("printf %s {quoted}"))
            .output()
            .expect("sh runs");
        assert_eq!(String::from_utf8_lossy(&output.stdout), attack);
        assert!(
            !marker.exists(),
            "an injected command must stay literal text"
        );
    }

    /// 两段文案必须真的不同——否则「拆开」只是改名。
    #[test]
    fn the_two_objectives_are_distinct_texts() {
        let board = board_with(&["a"]);
        let card = board.get(&CardId::new("a")).unwrap().clone();
        assert_ne!(
            engagement_objective(&card),
            merge_objective("kanban/a", "main", Path::new("/w/a"))
        );
    }
}
