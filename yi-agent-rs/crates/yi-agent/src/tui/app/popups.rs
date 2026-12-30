use super::*;

/// `/model` 选择器的模式。
///
/// - `Session`：裸 `/model` 打开的统一入口面板（切换本会话模型 + 管理动作）。
/// - `Default` / `Subagent`：修改全局默认 / 子 agent 指针的子选择器。
///   subagent 可以「跟随全局默认」（写 `None`），默认模型没有「不设」这个状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ModelPickerKind {
    Session,
    Default,
    Subagent,
    /// 角色列表（高级：按角色覆写子 agent 模型）。
    SubagentRoles,
    /// 单个角色的模型选择子面板。
    SubagentRole(yi_agent_core::subagent::SubagentRole),
}

/// `Session` 面板末尾的管理动作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ModelPickerAction {
    AddModel,
    OpenSetDefault,
    OpenSetSubagent,
    OpenSetSubagentRoles,
}

/// 选择器中的可选项。强类型替代哨兵字符串，避免与真实模型名冲突。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PickerItem {
    Model {
        name: String,
        provider: String,
        model: String,
        is_default: bool,
        is_subagent: bool,
        is_current: bool,
    },
    FollowGlobal,
    Action(ModelPickerAction),
    /// 角色列表中的一行，携带当前绑定的条目名（`None` = 跟随子 agent 默认）。
    Role {
        role: yi_agent_core::subagent::SubagentRole,
        current: Option<String>,
    },
}

/// subagent / session 选择器中「跟随全局默认」项的展示文案。
pub(crate) const FOLLOW_GLOBAL_LABEL: &str = "（跟随全局默认）";

/// 角色选择器里「不覆写、跟随子 agent 默认」的展示文案。
pub(crate) const FOLLOW_SUBAGENT_LABEL: &str = "（跟随子 agent 默认）";

/// 一条模型条目相对当前清单的三个**正交**状态。
///
/// 默认与子 agent 是持久配置，`is_current` 是本会话选择——三者可以落在三条
/// 不同条目上，所以是三个独立布尔而不是一个枚举。`is_current` 在会话没有覆盖
/// （`current_ref == None`，启动时或刚 `/model default`）时回落到清单默认，
/// 因为此时生效的就是默认条目。
pub(crate) fn model_marks(
    entry: &yi_agent_runtime::models::ModelEntry,
    catalog: &yi_agent_runtime::models::ModelCatalog,
    current_ref: Option<&str>,
) -> (bool, bool, bool) {
    let is_default = catalog.default_model.as_deref() == Some(entry.name.as_str());
    let is_subagent = catalog.subagent_model.as_deref() == Some(entry.name.as_str());
    let is_current = match current_ref {
        Some(name) => entry.name == name,
        None => is_default,
    };
    (is_default, is_subagent, is_current)
}

/// 判断本次主视图按键是否将触发 `/model` 命令，需要预先从磁盘刷新模型清单。
///
/// 覆盖两种入口：直接敲 `/model ...` 回车，或在命令补全弹窗选中 `model`
/// （例如只敲了 `/mod`）直接回车。
pub(crate) fn should_reload_models_for_enter(
    in_side: bool,
    key: KeyEvent,
    buffer: &str,
    popup: Option<&CommandPopup>,
) -> bool {
    !in_side
        && key.code == KeyCode::Enter
        && (buffer.split_whitespace().next() == Some("/model")
            || popup
                .and_then(|p| p.selected())
                .is_some_and(|c| c.name() == "model"))
}

/// `/model` 选择器：上下选、Enter 确认、Esc 取消。
pub(crate) struct ModelPicker {
    pub(crate) kind: ModelPickerKind,
    pub(crate) items: Vec<PickerItem>,
    pub(crate) selected: usize,
    /// 子选择器（`Default`/`Subagent`）由 `Session` 面板进入时为 `true`，
    /// 按 `Esc` 返回 `Session` 面板而非直接关闭。
    pub(crate) return_to_session: bool,
}

impl ModelPicker {
    pub(crate) fn new(
        kind: ModelPickerKind,
        catalog: &yi_agent_runtime::models::ModelCatalog,
    ) -> Self {
        Self::new_subpicker(kind, catalog, false)
    }

    pub(crate) fn new_subpicker(
        kind: ModelPickerKind,
        catalog: &yi_agent_runtime::models::ModelCatalog,
        return_to_session: bool,
    ) -> Self {
        debug_assert!(!matches!(
            kind,
            ModelPickerKind::Session | ModelPickerKind::SubagentRoles
        ));
        let mut items: Vec<PickerItem> = Vec::new();
        if matches!(
            kind,
            ModelPickerKind::Subagent | ModelPickerKind::SubagentRole(_)
        ) {
            items.push(PickerItem::FollowGlobal);
        }
        for entry in &catalog.models {
            let (is_default, is_subagent, _) = model_marks(entry, catalog, None);
            items.push(PickerItem::Model {
                name: entry.name.clone(),
                provider: entry.provider.as_str().to_string(),
                model: entry.model.clone(),
                is_default,
                is_subagent,
                is_current: false,
            });
        }
        // 预选当前值：打开就落在第一项会让「按一下 Enter」变成一次误改。
        let current = match kind {
            ModelPickerKind::Default => catalog.default_model.clone(),
            ModelPickerKind::Subagent => catalog.subagent_model.clone(),
            ModelPickerKind::SubagentRole(role) => catalog.subagent_role_models.get(&role).cloned(),
            // `debug_assert!` 已在入口拦下这两条路径；release 构建里若真走到这里，
            // 静默选第 0 项会变成一次误改，故宁可响亮地失败。
            ModelPickerKind::Session | ModelPickerKind::SubagentRoles => {
                unreachable!("new_subpicker is not used for the Session/roles picker")
            }
        };
        let selected = current
            .and_then(|name| {
                items.iter().position(
                    |item| matches!(item, PickerItem::Model { name: n, .. } if n == &name),
                )
            })
            .unwrap_or(0);
        Self {
            kind,
            items,
            selected,
            return_to_session,
        }
    }

    /// 裸 `/model` 的统一入口面板。
    ///
    /// 与 `new_subpicker` 分开而不是加个分支：条目的组成规则完全不同——这里
    /// 除了模型还要「跟随全局默认」和三个管理动作，且要按会话覆盖预选。
    pub(crate) fn new_session(
        catalog: &yi_agent_runtime::models::ModelCatalog,
        current_model_ref: Option<&str>,
    ) -> Self {
        if catalog.models.is_empty() {
            return Self {
                kind: ModelPickerKind::Session,
                items: vec![
                    PickerItem::Action(ModelPickerAction::AddModel),
                    PickerItem::Action(ModelPickerAction::OpenSetSubagentRoles),
                ],
                selected: 0,
                return_to_session: false,
            };
        }
        let mut items: Vec<PickerItem> = Vec::with_capacity(catalog.models.len() + 5);
        for entry in &catalog.models {
            let (is_default, is_subagent, is_current) =
                model_marks(entry, catalog, current_model_ref);
            items.push(PickerItem::Model {
                name: entry.name.clone(),
                provider: entry.provider.as_str().to_string(),
                model: entry.model.clone(),
                is_default,
                is_subagent,
                is_current,
            });
        }
        items.push(PickerItem::FollowGlobal);
        items.push(PickerItem::Action(ModelPickerAction::AddModel));
        items.push(PickerItem::Action(ModelPickerAction::OpenSetDefault));
        items.push(PickerItem::Action(ModelPickerAction::OpenSetSubagent));
        items.push(PickerItem::Action(ModelPickerAction::OpenSetSubagentRoles));

        let selected = items
            .iter()
            .position(|item| {
                matches!(
                    item,
                    PickerItem::Model {
                        is_current: true,
                        ..
                    }
                )
            })
            .unwrap_or(0);
        Self {
            kind: ModelPickerKind::Session,
            items,
            selected,
            return_to_session: false,
        }
    }

    /// 角色列表（`/model` 高级子面板）。每行携带当前绑定的条目名。
    pub(crate) fn new_subagent_roles(
        catalog: &yi_agent_runtime::models::ModelCatalog,
        return_to_session: bool,
    ) -> Self {
        let items = yi_agent_core::subagent::SubagentRole::ALL
            .iter()
            .map(|role| PickerItem::Role {
                role: *role,
                current: catalog.subagent_role_models.get(role).cloned(),
            })
            .collect();
        Self {
            kind: ModelPickerKind::SubagentRoles,
            items,
            selected: 0,
            return_to_session,
        }
    }

    pub(crate) fn move_up(&mut self) {
        self.selected = self.selected.saturating_sub(1);
    }

    pub(crate) fn move_down(&mut self) {
        if self.selected + 1 < self.items.len() {
            self.selected += 1;
        }
    }

    pub(crate) fn selected_item(&self) -> Option<&PickerItem> {
        self.items.get(self.selected)
    }

    /// 外层 `None` = 无可选模型（清单为空或选中了动作项）；内层 `None` = 清除指针（跟随全局默认）。
    pub(crate) fn selected_name(&self) -> Option<Option<String>> {
        match self.selected_item()? {
            PickerItem::FollowGlobal => Some(None),
            PickerItem::Model { name, .. } => Some(Some(name.clone())),
            PickerItem::Action(_) | PickerItem::Role { .. } => None,
        }
    }
}

/// 当前浮在最上层的东西：命令补全弹窗、运行时选择弹窗、子 agent 列表、
/// trace 流、运行时提示。同一时刻通常只有一个非空，但它们各自独立开关。
pub(crate) struct PopupStack {
    pub(crate) popup: Option<CommandPopup>,
    pub(crate) runtime_popup: RuntimePopup,
    pub(crate) subagent_children: SubagentListState,
    /// The live trace streams, one at most, for whichever task the subagent tab
    /// is showing. Created lazily so a session that never opens the tab never
    /// pays for a socket.
    pub(crate) trace_streams: Option<crate::tui::trace::TraceStreams>,
    /// The socket cache, background action channel, and snapshot poller behind
    /// the subagent tab.
    pub(crate) trace_runtime: TraceRuntime,
    /// `/model add` 的向导。与 `runtime_popup` 平级：都是「吃掉所有按键的
    /// 模态」，但向导只处理自己的状态机。
    pub(crate) model_wizard: Option<crate::tui::model_wizard::ModelWizard>,
    /// 进行中的连接测试。至多一个：向导同一时刻只有一次探测。
    pub(crate) model_probe: Option<ModelProbe>,
    /// `set-default` / `set-subagent` 的选择器。
    pub(crate) model_picker: Option<ModelPicker>,
}

impl PopupStack {
    pub(crate) fn new() -> Self {
        Self {
            popup: None,
            runtime_popup: RuntimePopup::None,
            subagent_children: SubagentListState::default(),
            trace_streams: None,
            trace_runtime: TraceRuntime::default(),
            model_wizard: None,
            model_probe: None,
            model_picker: None,
        }
    }
}

/// Keep an open Agents tab consistent after the snapshot was refreshed: adopt
/// the new children and re-clamp the cursor/filter against them.
pub(crate) fn reconcile_open_agents(popup_stack: &mut PopupStack) {
    if let RuntimePopup::Agents(agents) = &mut popup_stack.runtime_popup {
        agents.children = popup_stack.subagent_children.clone();
        agents.list.reconcile(&agents.children);
    }
}

pub(crate) fn dispatch_saved_model(
    command: crate::DriverControl,
    channel: &tokio::sync::mpsc::Sender<crate::DriverControl>,
    session: &mut SessionUi,
    history: &mut HistoryState,
    width: u16,
) {
    let selected = match &command {
        crate::DriverControl::SetModel(name) => name.clone(),
        _ => None,
    };
    match channel.try_send(command) {
        Ok(()) => session.current_model_ref = selected,
        Err(_) => history.push(
            HistoryCell::Separator {
                label: Some(format!(
                    "模型已保存，但模型切换未下发（driver 未就绪）；请用 /model {} 重试",
                    selected.as_deref().unwrap_or("default"),
                )),
            },
            width,
        ),
    }
}

/// 一次进行中的连接测试。
///
/// 只持有 receiver：drop 掉它就没人收结果了，而 `test_connection` 自带 15 秒
/// 上限，任务自己会结束，不会泄漏线程。
pub(crate) struct ModelProbe {
    pub(crate) rx: tokio::sync::oneshot::Receiver<yi_agent_runtime::onboarding::ConnectionOutcome>,
}

/// [`handle_wizard_action`] 的结果。
///
/// 把「保存成功」「保存失败」「其它动作」拆成显式字段，主循环才能**只在
/// 保存成功时**关闭向导：以前只有 `Option<DriverControl>`，写盘失败与
/// 「测试通过但无需切换」返回的都是 `None`，主循环无从分辨，只能一律当
/// 成功处理，连写盘失败也把向导关掉。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct WizardActionOutcome {
    /// 这一条动作是否真的落盘成功。只有 `WizardAction::Save` 成功时为真。
    pub(crate) saved: bool,
    /// 保存成功后需要下发给 driver 的命令（首次设默认时为 `SetModel`）。
    pub(crate) command: Option<crate::DriverControl>,
    /// 保存失败的原因，供向导内展示；成功或非保存动作时为 `None`。
    pub(crate) save_error: Option<String>,
}

/// 处理向导返回的动作，回报落盘结果与需要下发的 driver 命令。
///
/// 只有「测试通过并落盘成功」这一条路径 `saved == true`；写盘失败时
/// `saved == false` 且带上 `save_error`（调用方据此保持向导打开）。其余动作
/// （关掉、取消探测、发起探测）都只是向导内部状态，不碰盘、不碰 driver。
pub(crate) fn handle_wizard_action(
    action: crate::tui::model_wizard::WizardAction,
    _catalog: &yi_agent_runtime::models::ModelCatalog,
    models_path: &std::path::Path,
    probe: &mut Option<ModelProbe>,
    history: &mut HistoryState,
    width: u16,
) -> WizardActionOutcome {
    use crate::tui::model_wizard::WizardAction;
    let none = WizardActionOutcome::default();
    match action {
        WizardAction::Pending | WizardAction::Close => none,
        WizardAction::CancelProbe => {
            // 丢弃 receiver：没人收结果，文件一个字节都不写。
            *probe = None;
            none
        }
        WizardAction::Probe(settings) => {
            let handle = tokio::runtime::Handle::current();
            let (tx, rx) = tokio::sync::oneshot::channel();
            handle.spawn(async move {
                let outcome = yi_agent_runtime::onboarding::test_connection(&settings).await;
                let _ = tx.send(outcome);
            });
            *probe = Some(ModelProbe { rx });
            none
        }
        WizardAction::Save(settings) => {
            // 是否首次设默认必须与追加一起在锁内判断，不能用旧清单快照推断。
            match yi_agent_runtime::models::append_model_with_outcome(
                models_path,
                yi_agent_runtime::models::ModelEntry {
                    // 显示名 = 模型标识。`append_model` 自己处理重名后缀，
                    // 它返回的名字才是盘上的真名。
                    name: settings.model.clone(),
                    provider: yi_agent_runtime::models::ModelProvider::parse(&settings.provider)
                        .unwrap_or(yi_agent_runtime::models::ModelProvider::Openai),
                    api_url: settings.api_url.clone(),
                    model: settings.model.clone(),
                    api_key: settings.api_key.clone(),
                    api_style: None,
                    reasoning_effort: None,
                    reasoning_capabilities: None,
                    context_length: None,
                    max_tokens: None,
                    limits: None,
                },
                yi_agent_runtime::models::DefaultPolicy::IfUnset,
            ) {
                Ok(outcome) => {
                    let saved_name = outcome.name;
                    if !outcome.became_default {
                        history.push(
                            HistoryCell::Separator {
                                label: Some(format!(
                                    "已保存模型「{saved_name}」。本会话仍用当前模型；要切过去用 `/model {saved_name}`"
                                )),
                            },
                            width,
                        );
                        WizardActionOutcome {
                            saved: true,
                            command: None,
                            save_error: None,
                        }
                    } else {
                        history.push(
                            HistoryCell::Separator {
                                label: Some(format!("已保存模型「{saved_name}」并设为默认")),
                            },
                            width,
                        );
                        // 首次配置：本会话直接用它，否则用户会以为「加完却用不了」。
                        WizardActionOutcome {
                            saved: true,
                            command: Some(crate::DriverControl::SetModel(Some(saved_name))),
                            save_error: None,
                        }
                    }
                }
                Err(error) => {
                    history.push(
                        HistoryCell::Separator {
                            label: Some(format!("保存失败: {error}")),
                        },
                        width,
                    );
                    WizardActionOutcome {
                        saved: false,
                        command: None,
                        save_error: Some(error.to_string()),
                    }
                }
            }
        }
    }
}
impl TuiApp {
    /// 把一次连接测试的结果落到向导上，并在测试通过时落盘。
    ///
    /// 保存成功才重载清单并关闭向导；保存失败时向导**保持打开**、原因写进
    /// 向导状态供确认页展示，用户不用重填就能重试。抽成 TuiApp 方法而不是
    /// 留在 `run` 循环里，是因为这里是本交互唯一的断言点，测试要能直接驱动
    /// 它（`run` 需要真实终端与完整事件脚本）。
    pub(crate) fn finish_model_probe(
        &mut self,
        outcome: &yi_agent_runtime::onboarding::ConnectionOutcome,
        history_width: u16,
    ) {
        let Some(wizard) = self.popups.model_wizard.as_mut() else {
            return;
        };
        wizard.apply_probe_result(outcome);
        if !outcome.ok {
            return;
        }
        // 测试通过即保存：这是「验证后才落盘」的一次性流程，
        // 没有「测过了但先不存」这个中间态。
        let action = crate::tui::model_wizard::WizardAction::Save(wizard.settings());
        let result = handle_wizard_action(
            action,
            self.models.catalog(),
            self.models.path(),
            &mut self.popups.model_probe,
            &mut self.main_history,
            history_width,
        );
        if let Some(command) = result.command {
            dispatch_saved_model(
                command,
                &self.env.channels.control,
                &mut self.session,
                &mut self.main_history,
                history_width,
            );
        }
        if result.saved {
            // 写入后立刻重读：下一帧的 `/model` 列表必须能看到它。
            self.models.reload();
            self.popups.model_wizard = None;
        } else if let Some(error) = result.save_error {
            // 写盘失败：不重载、不关闭，把原因回灌给向导，用户原地重试。
            if let Some(wizard) = self.popups.model_wizard.as_mut() {
                wizard.set_save_error(error);
            }
        }
    }
}
/// 选 Ctrl+P 第一次落在哪个标签页，取决于此刻真的有什么在跑。
///
/// Bash 优先于受管进程，受管进程优先于子 agent：第一个有活跃计数的标签页获胜，
/// 全空时仍打开 Bash，让 Ctrl+P 永不成为空操作。子 agent 只有在它是**唯一**
/// 在跑的东西时（例如根 agent 在等子 agent、别的都没有）才作为落点。这条规则
/// 钉住 `(0,0,2) -> Agents`、`(1,0,2) -> BashTasks`、`(0,1,2) -> Processes`
/// 以及全空落 BashTasks。
pub(crate) fn choose_initial_runtime_tab(
    bash_count: usize,
    process_count: usize,
    subagent_count: usize,
) -> RuntimeTab {
    if bash_count > 0 {
        RuntimeTab::BashTasks
    } else if process_count > 0 {
        RuntimeTab::Processes
    } else if subagent_count > 0 {
        RuntimeTab::Agents
    } else {
        RuntimeTab::BashTasks
    }
}

/// 顶层 runtime 弹窗：Bash 任务页 + 受管进程页，Tab 切换。
/// 各自包住每页自己的状态机。
#[derive(Debug)]
pub(crate) enum RuntimePopup {
    None,
    Bash(BashPopup),
    Processes(ProcessPopup),
    Agents(Box<AgentsPopup>),
    Kanban(Box<KanbanPopup>),
}

/// The subagent tab: the child list, the open detail, and the small amount of
/// state the two actions need before the background worker can carry them out.
#[derive(Debug)]
pub(crate) struct AgentsPopup {
    pub(crate) list: TraceListPopup,
    pub(crate) detail: Option<TraceDetailPopup>,
    pub(crate) children: SubagentListState,
    /// An action the user asked for and the loop has not dispatched yet.
    pub(crate) pending: Option<TraceAction>,
    /// True while a message is being typed into the open detail.
    pub(crate) composing: bool,
    /// The token of a cancel preview waiting for `y` / `n`. Holding the token
    /// is what makes the second press a confirmation rather than a fresh
    /// preview.
    pub(crate) awaiting_cancel: Option<String>,
    /// The preview behind `awaiting_cancel`, so the footer can say how much a
    /// confirm would cancel and `r` can flip the scope without re-asking.
    pub(crate) cancel_preview: Option<CancelPreviewInfo>,
    /// The scope to request for the next cancel preview. `false` is this task
    /// only; `r` on the preview flips it. Persists across previews so the
    /// user's choice sticks until they change it.
    pub(crate) cancel_recursive: bool,
    /// What is in flight in the background, shown in the footer. `None` when no
    /// action is pending, so a stale label never outlives its request.
    pub(crate) busy_label: Option<String>,
    /// The task whose action is currently in flight. A reply for any other
    /// task is stale; its guard still clears `busy_label` only when it matches
    /// this, so a label can never stick if the user switched tasks mid-action.
    pub(crate) in_flight_task: Option<String>,
    /// The result of the last action, shown in the footer so it is not silent.
    pub(crate) status: Option<String>,
}

impl AgentsPopup {
    pub(crate) fn new(children: SubagentListState) -> Self {
        // Seed the cursor on the first visible row so Enter works immediately,
        // exactly as the pre-tree list did with its index-based selection.
        let mut list = TraceListPopup::new();
        list.reconcile(&children);
        Self {
            list,
            detail: None,
            children,
            pending: None,
            composing: false,
            awaiting_cancel: None,
            cancel_preview: None,
            cancel_recursive: false,
            busy_label: None,
            in_flight_task: None,
            status: None,
        }
    }

    /// Whether `task_id` is the task the detail is showing right now. An
    /// outcome for any other task is stale and must not touch this tab.
    pub(crate) fn is_current_task(&self, task_id: &str) -> bool {
        self.detail
            .as_ref()
            .is_some_and(|detail| detail.task_id() == task_id)
    }

    /// Drop any per-task action state when the detail switches off `task_id`:
    /// a pending confirmation belongs to the task that produced it, and a
    /// busy label must not follow the user to a different task. The in-flight
    /// task stays recorded so a late reply can still clear the (now-stale)
    /// label without touching the new task's state.
    pub(crate) fn clear_action_state(&mut self) {
        self.awaiting_cancel = None;
        self.cancel_preview = None;
        self.composing = false;
        self.busy_label = None;
    }

    /// Fold a background snapshot in without moving the cursor off its task.
    ///
    /// The list is navigation state keyed by `task_id`, so a refresh must
    /// re-derive rows from the new snapshot and then re-clamp the cursor: a
    /// removed row falls back to its nearest still-visible ancestor, but a row
    /// that merely changed state keeps the cursor where the user left it.
    pub(crate) fn apply_snapshot(&mut self, children: SubagentListState) {
        self.children = children;
        self.list.reconcile(&self.children);
        if let Some(detail) = &mut self.detail {
            // A drill-down whose task left the snapshot has nothing left to
            // show; drop back to the list rather than render a ghost header.
            let task_id = detail.task_id().to_string();
            if self.children.get(&task_id).is_none()
                && !detail
                    .stack()
                    .iter()
                    .any(|id| self.children.get(id).is_some())
            {
                self.detail = None;
            }
        }
    }
}

impl RuntimePopup {
    pub(crate) fn is_none(&self) -> bool {
        matches!(self, Self::None)
    }

    /// Route a paste into an open subagent detail's compose field when the user
    /// is composing a message there. Returns `true` when the paste was consumed
    /// (so it must not also land in the main prompt), `false` otherwise.
    pub(crate) fn route_agents_compose_paste(&mut self, text: &str) -> bool {
        let RuntimePopup::Agents(agents) = self else {
            return false;
        };
        if !agents.composing {
            return false;
        }
        let Some(detail) = agents.detail.as_mut() else {
            return false;
        };
        detail.input_push_str(text);
        true
    }

    pub(crate) fn blocks_text_input(&self) -> bool {
        !matches!(self, Self::None)
    }

    pub(crate) fn switch_tab(&mut self, process_ids: Vec<String>, children: SubagentListState) {
        *self = match self.tab().map(RuntimeTab::next) {
            Some(RuntimeTab::Processes) => {
                Self::Processes(ProcessPopup::List(ProcessListPopup::new()))
            }
            Some(RuntimeTab::BashTasks) => Self::Bash(BashPopup::List(ListPopup::new(process_ids))),
            Some(RuntimeTab::Agents) => Self::Agents(Box::new(AgentsPopup::new(children))),
            Some(RuntimeTab::Kanban) => Self::Kanban(Box::new(KanbanPopup::new_loading())),
            None => Self::None,
        };
    }

    pub(crate) fn tab(&self) -> Option<RuntimeTab> {
        match self {
            Self::None => None,
            Self::Bash(_) => Some(RuntimeTab::BashTasks),
            Self::Processes(_) => Some(RuntimeTab::Processes),
            Self::Agents(_) => Some(RuntimeTab::Agents),
            Self::Kanban(_) => Some(RuntimeTab::Kanban),
        }
    }
}

pub(crate) fn switch_runtime_tab(
    runtime_popup: &mut RuntimePopup,
    task_registry: &RunningTaskRegistry,
    children: &SubagentListState,
) {
    let ids = task_registry.list().iter().map(|t| t.id.clone()).collect();
    runtime_popup.switch_tab(ids, children.clone());
}

/// Refresh the managed-process snapshot list and, for each process, read its
/// buffered output. Called on process events and when the popup opens.
pub(crate) fn refresh_process_snapshots(
    process_manager: &yi_agent_tools::ProcessManager,
    process_snapshots: &mut Vec<yi_agent_tools::ManagedProcessSnapshot>,
    process_outputs: &mut std::collections::HashMap<String, yi_agent_tools::ProcessReadResult>,
) {
    *process_snapshots = process_manager.list();
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        for snapshot in process_snapshots.iter() {
            if let Ok(output) = handle.block_on(process_manager.read(
                yi_agent_tools::ProcessSelector::Id(snapshot.process_id.clone()),
                None,
                64 * 1024,
            )) {
                process_outputs.insert(snapshot.process_id.clone(), output);
            }
        }
    }
}

pub(crate) fn render_runtime_popup(
    f: &mut ratatui::Frame<'_>,
    runtime_popup: &RuntimePopup,
    task_registry: &RunningTaskRegistry,
    process_snapshots: &[yi_agent_tools::ManagedProcessSnapshot],
    process_outputs: &std::collections::HashMap<String, yi_agent_tools::ProcessReadResult>,
    area: ratatui::layout::Rect,
    theme: TuiTheme,
) {
    match runtime_popup {
        RuntimePopup::None => {}
        RuntimePopup::Bash(bash_popup) => {
            render_existing_bash_popup(f, bash_popup, task_registry, area, theme);
        }
        RuntimePopup::Processes(ProcessPopup::List(p)) => {
            f.render_widget(Clear, area);
            // `Clear` above stays so the raised surface fills a cleared cell
            // instead of ghosting.
            f.render_widget(
                crate::tui::process_popup::render_process_list_popup_with(
                    p,
                    process_snapshots,
                    area,
                    theme,
                ),
                area,
            );
        }
        RuntimePopup::Processes(ProcessPopup::Detail(p)) => {
            if let Some(process) = process_snapshots
                .iter()
                .find(|p2| p2.process_id == p.process_id)
            {
                f.render_widget(Clear, area);
                f.render_widget(
                    crate::tui::process_popup::render_process_detail_popup_with(
                        p,
                        process,
                        process_outputs.get(&p.process_id),
                        area,
                        theme,
                    ),
                    area,
                );
            }
        }
        RuntimePopup::Kanban(kanban) => {
            render_kanban_popup_with(f, kanban, area, theme);
        }
        RuntimePopup::Agents(agents) => {
            f.render_widget(Clear, area);
            match &agents.detail {
                None => {
                    f.render_widget(
                        render_subagent_list_with(&agents.list, &agents.children, area, theme),
                        area,
                    );
                }
                Some(detail) => {
                    let prompt = crate::tui::trace::DetailPrompt {
                        composing: agents.composing,
                        cancel_preview: agents.cancel_preview.as_ref(),
                        busy_label: agents.busy_label.as_deref(),
                        status: agents.status.as_deref(),
                    };
                    crate::tui::trace::render_subagent_detail_with(
                        f,
                        detail,
                        &agents.children,
                        &prompt,
                        area,
                        theme,
                    );
                }
            }
        }
        RuntimePopup::Processes(ProcessPopup::ConfirmKill(ck)) => {
            if let Some(process) = process_snapshots
                .iter()
                .find(|p| p.process_id == ck.process_id)
            {
                f.render_widget(Clear, area);
                let detail = ProcessDetailPopup::new(ck.process_id.clone());
                f.render_widget(
                    crate::tui::process_popup::render_process_detail_popup_with(
                        &detail,
                        process,
                        process_outputs.get(&ck.process_id),
                        area,
                        theme,
                    ),
                    area,
                );
                render_kill_confirmation_overlay(f, area, "kill this managed process?");
            }
        }
    }
}

/// Render the bash-tasks tab (list / detail / kill-confirm) into `area`.
pub(crate) fn render_existing_bash_popup(
    f: &mut ratatui::Frame<'_>,
    bash_popup: &BashPopup,
    task_registry: &RunningTaskRegistry,
    area: ratatui::layout::Rect,
    theme: TuiTheme,
) {
    match bash_popup {
        BashPopup::List(p) => {
            let list_area = ratatui::layout::Rect {
                x: area.x + 2,
                y: area.y + 1,
                width: area.width.saturating_sub(4),
                height: area
                    .height
                    .saturating_sub(2)
                    .min((p.task_ids.len() as u16 + 2).max(6)),
            };
            f.render_widget(Clear, list_area);
            f.render_widget(
                crate::tui::bash_popup::render_list_popup_with(p, task_registry, list_area, theme),
                list_area,
            );
        }
        BashPopup::Detail(p) => {
            if let Some(task) = task_registry.get(&p.task_id) {
                f.render_widget(Clear, area);
                f.render_widget(
                    crate::tui::bash_popup::render_detail_popup_with(p, task, area, theme),
                    area,
                );
            }
        }
        BashPopup::ConfirmKill(ck) => {
            if let Some(task) = task_registry.get(&ck.task_id) {
                f.render_widget(Clear, area);
                let detail = DetailPopup::new(ck.task_id.clone());
                f.render_widget(
                    crate::tui::bash_popup::render_detail_popup_with(&detail, task, area, theme),
                    area,
                );
            }
            render_kill_confirmation_overlay(f, area, "kill this process?");
        }
        BashPopup::None => {}
    }
}

pub(crate) fn render_kill_confirmation_overlay(
    f: &mut ratatui::Frame<'_>,
    area: ratatui::layout::Rect,
    prompt: &str,
) {
    let box_w = 40u16.min(area.width.saturating_sub(4));
    let box_h = 4u16;
    let box_x = area.x + (area.width.saturating_sub(box_w)) / 2;
    let box_y = area.y + (area.height.saturating_sub(box_h)) / 3;
    let box_area = ratatui::layout::Rect {
        x: box_x,
        y: box_y,
        width: box_w,
        height: box_h,
    };
    f.render_widget(Clear, box_area);
    f.render_widget(
        ratatui::widgets::Paragraph::new(vec![
            ratatui::text::Line::raw(prompt.to_string()),
            ratatui::text::Line::raw(""),
            ratatui::text::Line::raw("[y] confirm   [n/esc] cancel"),
        ])
        .block(
            ratatui::widgets::Block::default()
                .borders(ratatui::widgets::Borders::ALL)
                .title("confirm"),
        ),
        box_area,
    );
}

#[cfg(test)]
pub(crate) fn handle_runtime_popup_key_for_test(
    key: KeyEvent,
    runtime_popup: &mut RuntimePopup,
    bash_ids: &[String],
    processes: &[yi_agent_tools::ManagedProcessSnapshot],
) {
    // Drive the REAL handler (including its Tab guard): a hardcoded Tab shortcut
    // here would let a regression in the guard pass the tab-switch tests.
    let mut registry = RunningTaskRegistry::new();
    for id in bash_ids {
        registry.on_tool_call(id, "bash", "true", 120);
    }
    let outputs = std::collections::HashMap::new();
    let (kill_tx, _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let _ = handle_runtime_popup_key(
        key,
        runtime_popup,
        &registry,
        &kill_tx,
        processes,
        &outputs,
        &SubagentListState::default(),
        80,
        24,
    );
}

/// `handle_runtime_popup_key` 的另一半输出：弹窗本身不做 I/O，需要事件循环
/// 代劳的意图由这里向上返回。
///
/// 收成结构体而不是再加一个 `Option` 返回值：两个字段共用一次调用，分开返回
/// 会让调用点误以为只有其中之一可能发生。
#[derive(Debug, Default)]
pub(crate) struct RuntimePopupKeyOutcome {
    /// 用户确认了托管进程 kill：要发给 driver 的进程 id。
    pub(crate) kill_process: Option<String>,
    /// 看板弹窗产出的写操作意图，交给事件循环异步执行。
    pub(crate) kanban_action: Option<KanbanAction>,
}

/// Route a key to the active runtime popup. Returns the side effects the loop
/// must carry out (a confirmed process kill and/or a kanban write action).
#[allow(clippy::too_many_arguments)]
pub(crate) fn handle_runtime_popup_key(
    key: KeyEvent,
    runtime_popup: &mut RuntimePopup,
    task_registry: &RunningTaskRegistry,
    kill_tx: &tokio::sync::mpsc::Sender<String>,
    processes: &[yi_agent_tools::ManagedProcessSnapshot],
    process_outputs: &std::collections::HashMap<String, yi_agent_tools::ProcessReadResult>,
    children: &SubagentListState,
    detail_width: u16,
    detail_height: u16,
) -> RuntimePopupKeyOutcome {
    let mut outcome = RuntimePopupKeyOutcome::default();
    match runtime_popup {
        RuntimePopup::None => {}
        RuntimePopup::Bash(bash_popup) => {
            if key.code == KeyCode::Tab {
                switch_runtime_tab(runtime_popup, task_registry, children);
            } else {
                handle_bash_popup_key(
                    key,
                    bash_popup,
                    task_registry,
                    kill_tx,
                    detail_width,
                    detail_height,
                );
                if matches!(bash_popup, BashPopup::None) {
                    *runtime_popup = RuntimePopup::None;
                }
            }
        }
        RuntimePopup::Processes(ProcessPopup::List(p)) => match key.code {
            KeyCode::Tab => {
                switch_runtime_tab(runtime_popup, task_registry, children);
            }
            KeyCode::Up => p.move_up(),
            KeyCode::Down => p.move_down(processes.len()),
            KeyCode::Enter => {
                if let Some(id) = p.selected_id(processes) {
                    *runtime_popup = RuntimePopup::Processes(ProcessPopup::Detail(
                        ProcessDetailPopup::new(id.to_string()),
                    ));
                }
            }
            KeyCode::Esc | KeyCode::Char('q') => *runtime_popup = RuntimePopup::None,
            _ => {}
        },
        RuntimePopup::Processes(ProcessPopup::Detail(d)) => match key.code {
            KeyCode::Tab => {
                switch_runtime_tab(runtime_popup, task_registry, children);
            }
            KeyCode::Char('k') => {
                *runtime_popup =
                    RuntimePopup::Processes(ProcessPopup::ConfirmKill(ConfirmProcessKillPopup {
                        process_id: d.process_id.clone(),
                    }));
            }
            KeyCode::Esc | KeyCode::Char('q') => {
                *runtime_popup =
                    RuntimePopup::Processes(ProcessPopup::List(ProcessListPopup::new()));
            }
            KeyCode::Up => {
                let max = process_detail_max_scroll(
                    d,
                    processes,
                    process_outputs,
                    detail_width,
                    detail_height,
                );
                d.scroll_up_from_bottom(1, max);
            }
            KeyCode::Down => {
                let max = process_detail_max_scroll(
                    d,
                    processes,
                    process_outputs,
                    detail_width,
                    detail_height,
                );
                d.scroll_down(1, max);
            }
            KeyCode::Char('f') => d.scroll_to_bottom(),
            _ => {}
        },
        RuntimePopup::Processes(ProcessPopup::ConfirmKill(ck)) => match key.code {
            KeyCode::Char('n') | KeyCode::Esc => {
                *runtime_popup = RuntimePopup::Processes(ProcessPopup::Detail(
                    ProcessDetailPopup::new(ck.process_id.clone()),
                ));
            }
            KeyCode::Char('y') => {
                let process_id = ck.process_id.clone();
                *runtime_popup =
                    RuntimePopup::Processes(ProcessPopup::List(ProcessListPopup::new()));
                outcome.kill_process = Some(process_id);
                return outcome;
            }
            _ => {}
        },
        RuntimePopup::Agents(agents) => {
            // Tab must not switch tabs while the user is typing a message or
            // confirming a cancel: a stray Tab there would silently move them
            // to another tab and lose the pending intervention. Swallow it
            // rather than risk the switch.
            if key.code == KeyCode::Tab {
                // `awaiting_cancel` is the state `handle_agents_key` actually
                // gates the confirm keys on, so it must also block the tab
                // switch (a preview object alone is not enough).
                if agents.composing
                    || agents.cancel_preview.is_some()
                    || agents.awaiting_cancel.is_some()
                {
                    return outcome;
                }
                switch_runtime_tab(runtime_popup, task_registry, children);
                return outcome;
            }
            if handle_agents_key(key, agents, children, detail_width, detail_height) {
                *runtime_popup = RuntimePopup::None;
            }
        }
        RuntimePopup::Kanban(kanban) => match kanban.handle_key(key) {
            KanbanKeyResult::Handled => {}
            KanbanKeyResult::Close => *runtime_popup = RuntimePopup::None,
            KanbanKeyResult::SwitchTab => {
                switch_runtime_tab(runtime_popup, task_registry, children);
            }
            // 弹窗本身不做 I/O：把意图交还事件循环，由它丢进后台线程。
            KanbanKeyResult::Action(action) => {
                outcome.kanban_action = Some(action);
            }
        },
    }
    outcome
}

/// Keys for the subagent tab. Returns true when the tab should close.
///
/// The list level navigates; the detail level is read-only apart from the two
/// interventions the design allows: a message (`m`, Enter to submit) and a
/// cancel (`k`, confirmed with `y`). Neither touches the socket here: the action
/// is recorded and the event loop carries it out, which keeps this function
/// testable without a daemon.
/// Open the subagent tab on one task's detail, from wherever it was asked for.
///
/// The tab owns the detail, so opening it means switching the popup to the
/// Agents tab and drilling straight to the task. The child list is replaced with
/// the snapshot the caller just read, so the detail's drill-down agrees with it.
pub(crate) fn open_agent_detail(
    runtime_popup: &mut RuntimePopup,
    children: &SubagentListState,
    task_id: String,
) {
    let mut agents = AgentsPopup::new(children.clone());
    agents.detail = Some(TraceDetailPopup::new(task_id));
    *runtime_popup = RuntimePopup::Agents(Box::new(agents));
}

pub(crate) fn handle_agents_key(
    key: KeyEvent,
    agents: &mut AgentsPopup,
    // The tab is the authority on its own snapshot (`agents.children`), which the
    // poller keeps current. The caller's copy is kept in the signature for API
    // stability but is no longer read here.
    _children: &SubagentListState,
    detail_width: u16,
    detail_height: u16,
) -> bool {
    // A clone of the snapshot so the cursor's `&mut self` and the state's
    // `&self` never overlap. The children are a snapshot; a clone per keypress
    // is cheap next to the socket fetches around it. Both the detail and the
    // list below read this one view, so they agree on what is on screen.
    let children_view = agents.children.clone();
    if let Some(detail) = &mut agents.detail {
        // A pending cancel confirmation takes every key, so a stray `m` cannot
        // quietly turn into a message while the daemon is asking to confirm.
        if let Some(token) = agents.awaiting_cancel.clone() {
            let task_id = detail.task_id().to_string();
            match key.code {
                KeyCode::Char('y') | KeyCode::Char('Y') => {
                    agents.awaiting_cancel = None;
                    agents.pending = Some(crate::tui::trace::TraceAction::Cancel {
                        task_id,
                        confirmation_token: Some(token),
                    });
                }
                // `r` re-scopes the cancel and asks the daemon for a fresh
                // preview: the token from the old preview is not valid for a
                // different set of tasks.
                KeyCode::Char('r') | KeyCode::Char('R') => {
                    let recursive = !agents
                        .cancel_preview
                        .as_ref()
                        .is_some_and(|preview| preview.recursive);
                    agents.awaiting_cancel = None;
                    agents.cancel_preview = None;
                    agents.cancel_recursive = recursive;
                    agents.pending = Some(crate::tui::trace::TraceAction::Cancel {
                        task_id,
                        confirmation_token: None,
                    });
                }
                _ => {
                    agents.awaiting_cancel = None;
                    agents.cancel_preview = None;
                    agents.status = Some("已取消该次操作".into());
                }
            }
            return false;
        }

        // Composing a message: the detail view owns the text until Enter.
        if agents.composing {
            match key.code {
                KeyCode::Enter => {
                    let text = detail.take_input();
                    agents.composing = false;
                    if text.trim().is_empty() {
                        agents.status = Some("消息为空，未发送".into());
                    } else {
                        agents.pending = Some(crate::tui::trace::TraceAction::SendMessage {
                            task_id: detail.task_id().to_string(),
                            text,
                        });
                    }
                }
                KeyCode::Esc => {
                    detail.take_input();
                    agents.composing = false;
                }
                KeyCode::Backspace => detail.input_backspace(),
                // A bare character (or Shift+char for uppercase/symbols) is
                // text. Ctrl/Alt combinations are commands, not literal input;
                // inserting them would send junk like "a" for Ctrl+a.
                KeyCode::Char(ch)
                    if key.modifiers.is_empty() || key.modifiers == KeyModifiers::SHIFT =>
                {
                    detail.input_push(ch)
                }
                _ => {}
            }
            return false;
        }

        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => {
                let popped = detail.pop();
                if !popped {
                    agents.detail = None;
                }
                agents.status = None;
                // Leaving/switching the task drops its pending confirmation and
                // in-flight label: they belong to the task being left.
                agents.clear_action_state();
            }
            KeyCode::Char('m') => {
                agents.composing = true;
                detail.take_input();
            }
            KeyCode::Char('k') => {
                // A fresh cancel always starts scoped to this task only; `r` is
                // the explicit per-preview opt-in to recurse.
                agents.cancel_recursive = false;
                agents.pending = Some(crate::tui::trace::TraceAction::Cancel {
                    task_id: detail.task_id().to_string(),
                    confirmation_token: None,
                });
            }
            KeyCode::Enter => {
                let task_id = detail.task_id().to_string();
                let targets = crate::tui::trace::drill_targets(&children_view, &task_id);
                match targets.len() {
                    0 => agents.status = Some("该任务没有可进入的子任务".into()),
                    1 => {
                        let child = targets[0].task_id.clone();
                        detail.push(child);
                        agents.status = None;
                        agents.clear_action_state();
                    }
                    n => {
                        agents.status = Some(format!("该任务有 {n} 个下级子任务，按数字键进入"));
                    }
                }
            }
            // `1`-`9` drill straight into that indexed child. Only the keys
            // that name a visible row act; anything past the count is a hint,
            // never an index panic.
            KeyCode::Char(c @ '1'..='9') => {
                let task_id = detail.task_id().to_string();
                let targets = crate::tui::trace::drill_targets(&children_view, &task_id);
                let index = (c as u8 - b'1') as usize;
                match targets.get(index) {
                    Some(target) => {
                        let child = target.task_id.clone();
                        detail.push(child);
                        agents.status = None;
                        agents.clear_action_state();
                    }
                    None => {
                        agents.status = Some(format!(
                            "没有第 {} 个下级子任务（共 {} 个）",
                            index + 1,
                            targets.len()
                        ));
                    }
                }
            }
            // `c` flips the children bar between auto/collapsed and expanded.
            KeyCode::Char('c') => {
                let task_id = detail.task_id().to_string();
                let count = crate::tui::trace::drill_targets(&children_view, &task_id).len();
                if count == 0 {
                    agents.status = Some("该任务没有下级子任务".into());
                } else {
                    detail.toggle_children_expanded(count);
                }
            }
            // Scrolling is over the TRACE body, not the whole popup. Clamp and
            // page-step against the same viewport the renderer draws, or the
            // user could never reach the top of a long trace and PageUp/Down
            // would skip unread lines.
            KeyCode::Up => {
                let (w, h) = trace_viewport(detail, &children_view, detail_width, detail_height);
                detail.feed_mut().scroll_clamped(-1, w, h);
            }
            KeyCode::Down => {
                let (w, h) = trace_viewport(detail, &children_view, detail_width, detail_height);
                detail.feed_mut().scroll_clamped(1, w, h);
            }
            // A page scrolls by one viewport (the trace body height), not one
            // line; the clamp keeps it from running past either end.
            KeyCode::PageUp => {
                let (w, h) = trace_viewport(detail, &children_view, detail_width, detail_height);
                detail.feed_mut().scroll_clamped(-(h as isize), w, h);
            }
            KeyCode::PageDown => {
                let (w, h) = trace_viewport(detail, &children_view, detail_width, detail_height);
                detail.feed_mut().scroll_clamped(h as isize, w, h);
            }
            KeyCode::Char('g') => detail.feed_mut().scroll_to_top(),
            KeyCode::Char('G') => detail.feed_mut().scroll_to_bottom(),
            _ => {}
        }
        return false;
    }

    match key.code {
        KeyCode::Up | KeyCode::Char('k') => agents.list.move_up(&children_view),
        KeyCode::Down | KeyCode::Char('j') => agents.list.move_down(&children_view),
        // Space toggles the selected parent's fold; ← / → collapse / expand it.
        KeyCode::Char(' ') => agents.list.toggle_collapse(&children_view),
        KeyCode::Left => agents.list.collapse_selected(&children_view),
        KeyCode::Right => agents.list.expand_selected(&children_view),
        // `f` flips the active-only filter the list header advertises.
        KeyCode::Char('f') => agents.list.toggle_active_only(&children_view),
        KeyCode::Enter => {
            if let Some(task_id) = agents.list.selected_id(&children_view) {
                agents.detail = Some(TraceDetailPopup::new(task_id.to_string()));
            }
        }
        KeyCode::Esc | KeyCode::Char('q') => return true,
        _ => {}
    }
    false
}

/// The trace body's inner `(width, height)` for the detail drawn in the runtime
/// popup area `(area_width, area_height)`.
///
/// The detail owns the popup's whole area; the trace sits below its header and
/// optional children bar and above its dynamic footer, inside a border. This
/// wraps [`crate::tui::trace::detail_trace_viewport`] so the key/mouse handlers can
/// size their scroll clamp and page step with one call.
pub(crate) fn trace_viewport(
    detail: &TraceDetailPopup,
    children: &SubagentListState,
    area_width: u16,
    area_height: u16,
) -> (u16, u16) {
    let prompt = crate::tui::trace::DetailPrompt::default();
    crate::tui::trace::detail_trace_viewport(
        detail,
        children,
        &prompt,
        ratatui::layout::Rect::new(0, 0, area_width, area_height),
    )
}

/// A background action's reply, tagged with the task it belongs to so a reply
/// that arrives after the user switched tasks is dropped instead of applied to
/// the wrong detail.
#[derive(Debug)]
pub(crate) enum TraceActionOutcome {
    MessageSent(Result<String, String>),
    CancelPreviewReady {
        task_id: String,
        recursive: bool,
        result: Result<CancelPreviewInfo, String>,
    },
    CancelConfirmed {
        task_id: String,
        result: Result<String, String>,
    },
}

/// The background action channel: dispatched from the frame loop, drained by it
/// on the next frame.
#[derive(Debug)]
pub(crate) struct TraceOutcomeChannel {
    pub(crate) tx: tokio::sync::mpsc::UnboundedSender<TraceActionOutcome>,
    pub(crate) rx: tokio::sync::mpsc::UnboundedReceiver<TraceActionOutcome>,
}

impl TraceOutcomeChannel {
    pub(crate) fn new() -> Self {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        Self { tx, rx }
    }
}

/// The resolved daemon socket, cached with a retry deadline.
///
/// A session with no running daemon would otherwise resolve and attempt one
/// connection per frame. Resolution is cheap but the failing `connect()` is
/// not; a short backoff makes the miss cost one attempt per interval instead.
/// A resolved path is trusted for the rest of the session: it is derived from
/// the instance home and the project runtime directory, neither of which moves
/// under a live TUI.
#[derive(Debug, Default)]
pub(crate) struct TraceSocketCache {
    pub(crate) resolved: Option<std::path::PathBuf>,
    pub(crate) retry_at: Option<std::time::Instant>,
}

impl TraceSocketCache {
    /// Resolve the socket now, or `None` while the backoff from the last miss
    /// is still running.
    pub(crate) fn get_or_resolve(
        &mut self,
        workdir: &std::path::Path,
    ) -> Option<std::path::PathBuf> {
        self.get_or_resolve_with(|| trace_socket_for(workdir))
    }

    /// The seam behind [`Self::get_or_resolve`]: the resolver is injectable so a
    /// test can pin the result and count how often it is consulted without
    /// touching process-wide environment or the real socket layout.
    pub(crate) fn get_or_resolve_with(
        &mut self,
        resolve: impl FnOnce() -> Option<std::path::PathBuf>,
    ) -> Option<std::path::PathBuf> {
        if let Some(path) = &self.resolved {
            return Some(path.clone());
        }
        if let Some(retry_at) = self.retry_at
            && std::time::Instant::now() < retry_at
        {
            return None;
        }
        match resolve() {
            Some(path) => {
                self.resolved = Some(path.clone());
                self.retry_at = None;
                Some(path)
            }
            None => {
                self.retry_at = Some(std::time::Instant::now() + TRACE_SOCKET_RETRY_BACKOFF);
                None
            }
        }
    }
}

/// How long a missing daemon is left alone before the socket is resolved again.
pub(crate) const TRACE_SOCKET_RETRY_BACKOFF: std::time::Duration =
    std::time::Duration::from_secs(2);

/// Resolve the daemon socket for `workdir`, or `None` when it cannot be named.
///
/// The pre-task code handed the *workdir* to `IpcTraceSource`, which then
/// connect()ed to a directory. This is the single place that turns a workdir
/// into the `.sock` the daemon actually listens on.
pub(crate) fn trace_socket_for(workdir: &std::path::Path) -> Option<std::path::PathBuf> {
    crate::runtime_socket_for(workdir).ok()
}

/// [`trace_socket_for`] with the instance home passed explicitly, so a test can
/// pin the layout without mutating process-wide environment variables.
#[cfg(test)]
pub(crate) fn trace_socket_for_with_home(
    workdir: &std::path::Path,
    instance_home: Option<&std::path::Path>,
) -> Result<std::path::PathBuf, yi_agent_store::ipc::IpcError> {
    let runtime_dir = crate::runtime_directory_for(workdir);
    let home = match instance_home {
        Some(home) => home.to_path_buf(),
        None => yi_agent_store::scope::instance_home_for_sockets()
            .ok_or(yi_agent_store::ipc::IpcError::InstanceHomeUnavailable)?,
    };
    Ok(yi_agent_store::scope::daemon_socket(&runtime_dir, &home))
}

/// Everything the subagent tab needs from the daemon that outlives one frame.
#[derive(Debug, Default)]
pub(crate) struct TraceRuntime {
    pub(crate) socket: TraceSocketCache,
    pub(crate) outcomes: Option<TraceOutcomeChannel>,
    pub(crate) poller: Option<SubagentPollerHandle>,
    /// The socket the current `TraceStreams` was built from. `TraceStreams`
    /// does not expose its source, so this is how the loop notices the socket
    /// moved (instance switch) and rebuilds.
    pub(crate) built_socket: Option<std::path::PathBuf>,
}

impl TraceRuntime {
    /// Take the newest snapshot the poller has produced, if any arrived.
    pub(crate) fn latest_snapshot(&mut self) -> Option<SubagentListState> {
        self.poller
            .as_mut()
            .and_then(SubagentPollerHandle::take_latest)
    }

    /// Start the poller once, if a root is attached and a runtime exists.
    pub(crate) fn ensure_poller(&mut self, workdir: &std::path::Path) {
        if self.poller.is_some() {
            return;
        }
        if crate::tui::subagents::current_attached_root().is_none() {
            return;
        }
        if let Some(handle) = SubagentPollerHandle::start(workdir.to_path_buf()) {
            self.poller = Some(handle);
        }
    }

    /// Tell the poller whether the popup is open, so it picks its interval.
    pub(crate) fn set_popup_open(&mut self, open: bool) {
        if let Some(poller) = self.poller.as_ref() {
            poller.set_popup_open(open);
        }
    }

    /// Stop the background poller and drop its handle.
    pub(crate) fn stop_background(&mut self) {
        if let Some(poller) = self.poller.take() {
            poller.stop();
        }
    }
}

/// One background snapshot poller for the subagent tab.
///
/// Started only when a root is attached and a tokio runtime is available. It
/// calls the blocking `ListTaskSummaries` IPC on a blocking worker, never on an
/// async worker, and pushes the newest snapshot back over a channel. The poll
/// interval is 500ms while the popup is open and 1.5s while it is closed, so a
/// closed tab still feeds the status bar without polling at full rate.
#[derive(Debug)]
pub(crate) struct SubagentPollerHandle {
    pub(crate) popup_open: Arc<AtomicBool>,
    pub(crate) stop: Arc<AtomicBool>,
    pub(crate) rx: tokio::sync::mpsc::UnboundedReceiver<SubagentListState>,
    /// Kept in tests so a snapshot can be injected without a daemon or a
    /// spawned task; unused in production where the task owns the sender.
    #[cfg(test)]
    pub(crate) tx: tokio::sync::mpsc::UnboundedSender<SubagentListState>,
}

impl SubagentPollerHandle {
    /// Spawn the poller, or `None` when there is no tokio runtime to spawn on.
    pub(crate) fn start(workdir: std::path::PathBuf) -> Option<Self> {
        let handle = tokio::runtime::Handle::try_current().ok()?;
        let popup_open = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        #[cfg(test)]
        let test_tx = tx.clone();
        let open_flag = Arc::clone(&popup_open);
        let stop_flag = Arc::clone(&stop);
        handle.spawn(async move {
            while !stop_flag.load(Ordering::Relaxed) {
                let delay = if open_flag.load(Ordering::Relaxed) {
                    SUBAGENT_POLL_OPEN
                } else {
                    SUBAGENT_POLL_CLOSED
                };
                tokio::time::sleep(delay).await;
                if stop_flag.load(Ordering::Relaxed) {
                    break;
                }
                // `subagent_children_at` is blocking Unix-socket IPC: keep it
                // off the async worker.
                let dir = workdir.clone();
                let snapshot = tokio::task::spawn_blocking(move || {
                    // A detached session has no children to poll for; skip the
                    // IPC entirely instead of reporting a misleading empty list.
                    crate::tui::subagents::current_attached_root()?;
                    match trace_socket_for(&dir) {
                        Some(socket) => Some(subagent_children_at(&socket)),
                        None => Some(SubagentListState::default()),
                    }
                })
                .await;
                let Ok(snapshot) = snapshot else {
                    break;
                };
                let Some(snapshot) = snapshot else {
                    continue;
                };
                if stop_flag.load(Ordering::Relaxed) {
                    break;
                }
                if tx.send(snapshot).is_err() {
                    break;
                }
            }
        });
        Some(Self {
            popup_open,
            stop,
            rx,
            #[cfg(test)]
            tx: test_tx,
        })
    }

    /// Tell the poller whether the popup is open, so it can pick its interval.
    pub(crate) fn set_popup_open(&self, open: bool) {
        self.popup_open.store(open, Ordering::Relaxed);
    }

    /// The newest snapshot, dropping any older ones still queued.
    pub(crate) fn take_latest(&mut self) -> Option<SubagentListState> {
        let mut latest = None;
        while let Ok(snapshot) = self.rx.try_recv() {
            latest = Some(snapshot);
        }
        latest
    }

    /// Ask the loop to exit. The task checks the flag between IPC calls, so it
    /// never outlives the view for long and never blocks the exit.
    pub(crate) fn stop(self) {
        self.stop.store(true, Ordering::Relaxed);
    }

    /// A handle backed by nothing: no task, no runtime. Tests push snapshots in
    /// with [`Self::push_snapshot`] to exercise the frame loop's drain path.
    #[cfg(test)]
    pub(crate) fn detached() -> Self {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        Self {
            popup_open: Arc::new(AtomicBool::new(false)),
            stop: Arc::new(AtomicBool::new(false)),
            rx,
            tx,
        }
    }

    /// Queue one snapshot as if the poller had just produced it.
    #[cfg(test)]
    pub(crate) fn push_snapshot(&self, snapshot: SubagentListState) {
        let _ = self.tx.send(snapshot);
    }
}

/// How often the snapshot poller runs while the popup is open / closed.
pub(crate) const SUBAGENT_POLL_OPEN: std::time::Duration = std::time::Duration::from_millis(500);
pub(crate) const SUBAGENT_POLL_CLOSED: std::time::Duration =
    std::time::Duration::from_millis(1_500);

/// Dispatch an action to a blocking worker so the frame loop never blocks on a
/// Unix-socket round trip.
pub(crate) fn dispatch_trace_action(
    action: TraceAction,
    recursive: bool,
    socket: Option<std::path::PathBuf>,
    tx: &tokio::sync::mpsc::UnboundedSender<TraceActionOutcome>,
) {
    let Some(socket) = socket else {
        let _ = tx.send(failed_outcome(action, recursive));
        return;
    };
    let tx = tx.clone();
    // `sync_trace_streams` normally runs inside the TUI's tokio runtime, but a
    // synchronous test or a no-runtime caller must not panic here. Without a
    // handle, fail the action immediately so the caller still gets a terminal
    // outcome and its `busy_label` clears.
    match tokio::runtime::Handle::try_current() {
        Ok(handle) => {
            handle.spawn_blocking(move || {
                let outcome = run_trace_action(action, recursive, &socket);
                let _ = tx.send(outcome);
            });
        }
        Err(_) => {
            let _ = tx.send(failed_outcome(action, recursive));
        }
    }
}

/// The outcome for an action that could not even reach a socket.
pub(crate) fn failed_outcome(action: TraceAction, recursive: bool) -> TraceActionOutcome {
    let error = || "无法连接 daemon".to_string();
    match action {
        TraceAction::SendMessage { .. } => TraceActionOutcome::MessageSent(Err(error())),
        TraceAction::Cancel {
            task_id,
            confirmation_token: None,
        } => TraceActionOutcome::CancelPreviewReady {
            task_id,
            recursive,
            result: Err(error()),
        },
        TraceAction::Cancel {
            task_id,
            confirmation_token: Some(_),
        } => TraceActionOutcome::CancelConfirmed {
            task_id,
            result: Err(error()),
        },
    }
}

/// The blocking half of [`dispatch_trace_action`]: do the IPC and map the reply
/// straight onto an outcome. Runs on a blocking worker only.
pub(crate) fn run_trace_action(
    action: TraceAction,
    recursive: bool,
    socket: &std::path::Path,
) -> TraceActionOutcome {
    match action {
        TraceAction::SendMessage { task_id, text } => {
            TraceActionOutcome::MessageSent(daemon_user_message_at(socket, &task_id, &text))
        }
        TraceAction::Cancel {
            task_id,
            confirmation_token: None,
        } => TraceActionOutcome::CancelPreviewReady {
            task_id: task_id.clone(),
            recursive,
            result: preview_cancel_info_at(socket, &task_id, recursive),
        },
        TraceAction::Cancel {
            task_id,
            confirmation_token: Some(token),
        } => TraceActionOutcome::CancelConfirmed {
            task_id: task_id.clone(),
            result: daemon_cancel_at(socket, &task_id, recursive, Some(&token)),
        },
    }
}

/// Apply one background reply to the tab.
///
/// The guard is the point: a reply for a task that is no longer on screen is
/// dropped. Without it, a slow preview for the previous task could arm the
/// confirmation state of the task the user just opened.
pub(crate) fn apply_trace_action_outcome(agents: &mut AgentsPopup, outcome: TraceActionOutcome) {
    match outcome {
        TraceActionOutcome::MessageSent(result) => {
            agents.busy_label = None;
            agents.in_flight_task = None;
            agents.status = Some(match result {
                Ok(message) => message,
                Err(error) => format!("发送失败: {error}"),
            });
        }
        TraceActionOutcome::CancelPreviewReady {
            task_id,
            recursive,
            result,
        } => {
            // Clear the busy label when this is the request we were waiting on,
            // even if the user has since switched tasks: otherwise the footer
            // would keep saying "正在获取取消预览…" forever.
            if agents.in_flight_task.as_deref() == Some(task_id.as_str()) {
                agents.busy_label = None;
                agents.in_flight_task = None;
            }
            if !agents.is_current_task(&task_id) {
                return;
            }
            match result {
                Ok(mut preview) => {
                    preview.recursive = recursive;
                    agents.awaiting_cancel = Some(preview.token.clone());
                    agents.cancel_preview = Some(preview);
                    agents.status = Some(format!("继续按 y 确认取消 {task_id}"));
                }
                Err(error) => {
                    agents.awaiting_cancel = None;
                    agents.cancel_preview = None;
                    agents.status = Some(format!("取消预览失败: {error}"));
                }
            }
        }
        TraceActionOutcome::CancelConfirmed { task_id, result } => {
            if agents.in_flight_task.as_deref() == Some(task_id.as_str()) {
                agents.busy_label = None;
                agents.in_flight_task = None;
            }
            if !agents.is_current_task(&task_id) {
                return;
            }
            agents.awaiting_cancel = None;
            agents.cancel_preview = None;
            agents.status = Some(match result {
                Ok(message) => message,
                Err(error) => format!("取消失败: {error}"),
            });
        }
    }
}

/// Ask the daemon for a cancel preview, keeping the whole answer.
pub(crate) fn preview_cancel_info_at(
    socket: &std::path::Path,
    task_id: &str,
    recursive: bool,
) -> Result<CancelPreviewInfo, String> {
    let preview = yi_agent_store::ipc::DaemonClient::with_socket(socket.to_path_buf())
        .preview_cancel(task_id, recursive)
        .map_err(|error| super::daemon_ops::daemon_rejection("取消预览", error))?;
    Ok(CancelPreviewInfo {
        token: preview.confirmation_token,
        recursive,
        affected_tasks: preview.task_ids.len(),
        unmerged_deliveries: preview.unmerged_deliveries.len(),
    })
}

/// Keep at most one trace stream open, for whatever the subagent tab shows.
///
/// Runs once per frame *before* drawing so the first detail frame already has
/// its backlog, instead of flashing "no trace" and filling in on the next frame.
/// It drains finished background work, dispatches any newly recorded action,
/// folds in the latest snapshot, then points the stream at the open detail.
pub(crate) fn sync_trace_streams(
    streams: &mut Option<crate::tui::trace::TraceStreams>,
    trace: &mut TraceRuntime,
    runtime_popup: &mut RuntimePopup,
    list: &mut SubagentListState,
    workdir: &std::path::Path,
    width: u16,
) {
    let socket = trace.socket.get_or_resolve(workdir);

    // 1a. Fold in the newest poller snapshot every frame, regardless of any
    //     action being in flight. The poller also runs while the popup is
    //     closed, so the shared list (status bar, list tab) must adopt it —
    //     otherwise a closed popup queues snapshots nobody reads.
    if let Some(snapshot) = trace.latest_snapshot() {
        *list = snapshot.clone();
        if let RuntimePopup::Agents(agents) = runtime_popup {
            agents.apply_snapshot(snapshot);
        }
    }

    // 1b. Apply whatever actions finished in the background since the last
    //     frame. Only an open tab can show their effect.
    if let Some(channel) = trace.outcomes.as_mut() {
        let pending: Vec<TraceActionOutcome> =
            std::iter::from_fn(|| channel.rx.try_recv().ok()).collect();
        if let RuntimePopup::Agents(agents) = runtime_popup {
            for outcome in pending {
                apply_trace_action_outcome(agents, outcome);
            }
        }
    }

    // 2. Dispatch any action the user just recorded, and note it is in flight.
    let (showing, action) = match runtime_popup {
        RuntimePopup::Agents(agents) => {
            let action = agents.pending.take();
            if let Some(action) = action.as_ref() {
                let channel = trace.outcomes.get_or_insert_with(TraceOutcomeChannel::new);
                agents.busy_label = Some(busy_label_for(action));
                agents.in_flight_task = Some(action_task_id(action));
                dispatch_trace_action(
                    action.clone(),
                    agents.cancel_recursive,
                    socket.clone(),
                    &channel.tx,
                );
            }
            let showing = agents
                .detail
                .as_ref()
                .map(|detail| detail.task_id().to_string());
            (showing, action)
        }
        _ => (None, None),
    };
    let _ = action;

    // 3. The stream must not outlive the view it feeds: no open detail closes
    //    it, so a later visit re-reads the backlog instead of resuming a stream
    //    whose snapshot was never shown.
    let Some(task_id) = showing else {
        if let Some(streams) = streams {
            streams.close();
        }
        trace.built_socket = None;
        return;
    };
    let Some(socket) = socket else {
        if let Some(streams) = streams {
            streams.close();
        }
        trace.built_socket = None;
        if let RuntimePopup::Agents(agents) = runtime_popup {
            // Only on the transition into "no socket": a per-frame overwrite
            // would clobber a status the user just earned (a send failure, a
            // preview result) while the 2s backoff is still running.
            if agents.status.is_none() {
                agents.status = Some("无法连接 daemon: 未找到 runtime socket".into());
            }
        }
        return;
    };
    // Rebuild the source when the resolved socket changed, so a stale source
    // never points at a socket that is no longer the live one.
    if trace.built_socket.as_deref() != Some(socket.as_path()) {
        let source = crate::tui::trace::IpcTraceSource::new(socket.clone());
        *streams = Some(crate::tui::trace::TraceStreams::new(Box::new(source)));
        trace.built_socket = Some(socket);
    }
    let RuntimePopup::Agents(agents) = runtime_popup else {
        return;
    };
    let Some(detail) = &mut agents.detail else {
        return;
    };
    if let Some(streams) = streams.as_mut() {
        streams.sync(Some(&task_id), detail.feed_mut(), width);
    }
}

/// The footer label for an action that just went out.
pub(crate) fn busy_label_for(action: &TraceAction) -> String {
    match action {
        TraceAction::SendMessage { .. } => "正在发送消息…".into(),
        TraceAction::Cancel {
            confirmation_token: None,
            ..
        } => "正在获取取消预览…".into(),
        TraceAction::Cancel {
            confirmation_token: Some(_),
            ..
        } => "正在取消…".into(),
    }
}

/// The task an action belongs to, recorded so a stale reply can be told apart
/// from the one the current footer is waiting on.
pub(crate) fn action_task_id(action: &TraceAction) -> String {
    match action {
        TraceAction::SendMessage { task_id, .. } | TraceAction::Cancel { task_id, .. } => {
            task_id.clone()
        }
    }
}

pub(crate) fn process_detail_max_scroll(
    detail: &ProcessDetailPopup,
    processes: &[yi_agent_tools::ManagedProcessSnapshot],
    process_outputs: &std::collections::HashMap<String, yi_agent_tools::ProcessReadResult>,
    width: u16,
    height: u16,
) -> usize {
    processes
        .iter()
        .find(|process| process.process_id == detail.process_id)
        .map(|process| {
            crate::tui::process_popup::process_detail_line_count(
                process,
                process_outputs.get(&detail.process_id),
                width,
            )
            .saturating_sub(height as usize)
        })
        .unwrap_or(0)
}

/// Largest scroll offset the bash detail can hold: total lines minus the
/// viewport height. Same bound as [`process_detail_max_scroll`].
pub(crate) fn bash_detail_max_scroll(
    detail: &DetailPopup,
    task_registry: &RunningTaskRegistry,
    width: u16,
    height: u16,
) -> usize {
    task_registry
        .get(&detail.task_id)
        .map(|task| {
            crate::tui::bash_popup::detail_line_count(task, width).saturating_sub(height as usize)
        })
        .unwrap_or(0)
}

/// Handle a key event for the bash popup state machine.
pub(crate) fn handle_bash_popup_key(
    key: KeyEvent,
    bash_popup: &mut BashPopup,
    task_registry: &RunningTaskRegistry,
    kill_tx: &tokio::sync::mpsc::Sender<String>,
    detail_width: u16,
    detail_height: u16,
) {
    match bash_popup {
        BashPopup::List(p) => match key.code {
            KeyCode::Up => p.move_up(),
            KeyCode::Down => p.move_down(),
            KeyCode::Enter => {
                if let Some(id) = p.selected_id() {
                    *bash_popup = BashPopup::Detail(DetailPopup::new(id.to_string()));
                }
            }
            KeyCode::Esc | KeyCode::Char('q') => {
                *bash_popup = BashPopup::None;
            }
            _ => {}
        },
        BashPopup::Detail(d) => match key.code {
            KeyCode::Char('q') | KeyCode::Esc => {
                // Back to list (rebuild ids from registry so new tasks appear)
                let ids: Vec<String> = task_registry.list().iter().map(|t| t.id.clone()).collect();
                if ids.is_empty() {
                    *bash_popup = BashPopup::None;
                } else {
                    *bash_popup = BashPopup::List(ListPopup::new(ids));
                }
            }
            KeyCode::Char('k') => {
                // Only allow kill on running tasks.
                let is_running = task_registry
                    .get(&d.task_id)
                    .map(|t| t.status == crate::tui::state::TaskStatus::Running)
                    .unwrap_or(false);
                if is_running {
                    *bash_popup = BashPopup::ConfirmKill(ConfirmKill {
                        task_id: d.task_id.clone(),
                    });
                }
            }
            KeyCode::Up => {
                let max = bash_detail_max_scroll(d, task_registry, detail_width, detail_height);
                d.scroll_up_from_bottom(1, max);
            }
            KeyCode::Down => {
                let max = bash_detail_max_scroll(d, task_registry, detail_width, detail_height);
                d.scroll_down(1, max);
            }
            KeyCode::Char('f') => {
                d.scroll_to_bottom();
            }
            _ => {}
        },
        BashPopup::ConfirmKill(ck) => match key.code {
            KeyCode::Char('y') => {
                // Ask the agent driver to cancel this one tool call. Cancelling
                // the call drops the bash tool's future, which is what reaps the
                // command's whole process group — so this stops the command, not
                // just our wait for it. The driver answers by emitting a
                // `ToolExit` and an error `ToolResult`, which flips the registry
                // entry out of `Running` on its own.
                //
                // A failed send means the driver is gone (run over / app
                // shutting down); the task cannot be running then either, so the
                // entry is finalized directly to stop the timer.
                if kill_tx.try_send(ck.task_id.clone()).is_err() {
                    // `try_send` can only fail for a full or closed channel; a
                    // full one means the driver is busy and will drain it, so
                    // only the closed case needs the local fallback.
                    if kill_tx.is_closed() {
                        tracing::warn!(
                            tool_call = %ck.task_id,
                            "kill request dropped: the agent driver is gone"
                        );
                    }
                }
                let ids: Vec<String> = task_registry.list().iter().map(|t| t.id.clone()).collect();
                if ids.is_empty() {
                    *bash_popup = BashPopup::None;
                } else {
                    *bash_popup = BashPopup::List(ListPopup::new(ids));
                }
            }
            KeyCode::Char('n') | KeyCode::Esc => {
                *bash_popup = BashPopup::Detail(DetailPopup::new(ck.task_id.clone()));
            }
            _ => {}
        },
        BashPopup::None => {}
    }
}
/// 把一条选择器条目渲染成一行显示文本。
///
/// 纯函数：`render_model_picker` 用它，测试也直接用它，避免「测试断言的字面量」
/// 与「渲染真正输出的字面量」两处各写一遍而悄悄漂移。
///
/// 标记用方括号 `[当前]`/`[默认]`/`[子 agent]`——这是选择器唯一的模型清单画法，
/// 不要再引入第二套词汇。
pub(crate) fn format_picker_item(kind: ModelPickerKind, item: &PickerItem) -> String {
    match item {
        PickerItem::FollowGlobal => {
            // 角色面板里「跟随」的对象是子 agent 默认，不是全局默认。
            if matches!(kind, ModelPickerKind::SubagentRole(_)) {
                format!("  {FOLLOW_SUBAGENT_LABEL}")
            } else {
                format!("  {FOLLOW_GLOBAL_LABEL}")
            }
        }
        PickerItem::Role { role, current } => {
            let bound = current.as_deref().unwrap_or(FOLLOW_SUBAGENT_LABEL);
            format!("  {}  {bound}", role.display_name())
        }
        PickerItem::Action(ModelPickerAction::AddModel) => "  + 新增模型".to_string(),
        PickerItem::Action(ModelPickerAction::OpenSetDefault) => "  设置默认模型...".to_string(),
        PickerItem::Action(ModelPickerAction::OpenSetSubagent) => {
            "  设置子 agent 模型...".to_string()
        }
        PickerItem::Action(ModelPickerAction::OpenSetSubagentRoles) => {
            "  按角色设置子 agent 模型（高级）...".to_string()
        }
        PickerItem::Model {
            name,
            provider,
            model,
            is_default,
            is_subagent,
            is_current,
        } => {
            // 子选择器（`Default`/`Subagent`）里没有「当前」这些概念，只列名字。
            if kind != ModelPickerKind::Session {
                return format!("  {name}");
            }
            let mut marks = Vec::new();
            if *is_current {
                marks.push("[当前]");
            }
            if *is_default {
                marks.push("[默认]");
            }
            if *is_subagent {
                marks.push("[子 agent]");
            }
            let suffix = if marks.is_empty() {
                String::new()
            } else {
                format!("  {}", marks.join(" "))
            };
            format!("  {name}  ({provider} · {model}){suffix}")
        }
    }
}

/// `/model`（`Session`）及 `set-default` / `set-subagent` 的选择器浮层。
///
/// 与向导同一套视觉语法（`Clear` + 带边框 `Block`），选中行用
/// `sel_fg`/`sel_bg` 反色——和既有列表弹窗一致，用户不必学第三种「选中」画法。
pub(crate) fn render_model_picker(
    frame: &mut ratatui::Frame<'_>,
    picker: &ModelPicker,
    area: ratatui::layout::Rect,
    theme: TuiTheme,
) {
    use ratatui::style::{Modifier, Style};
    use ratatui::text::{Line, Span, Text};
    use ratatui::widgets::{Block, Borders, Clear, Paragraph};

    let title = match picker.kind {
        ModelPickerKind::Session => "选择模型".to_string(),
        ModelPickerKind::Default => "选择默认模型".to_string(),
        ModelPickerKind::Subagent => "选择子 agent 模型".to_string(),
        ModelPickerKind::SubagentRoles => "按角色设置子 agent 模型".to_string(),
        ModelPickerKind::SubagentRole(role) => format!("{} 子 agent 模型", role.display_name()),
    };

    let dim = Style::new().fg(theme.fg_faint).add_modifier(Modifier::DIM);
    let selected_style = Style::new().fg(theme.sel_fg).bg(theme.sel_bg);

    // 先把条目展开成显示行：在模型/跟随项与动作项之间插入一条**不可选**的分隔行。
    // 滚动必须按显示行下标算（含这条分隔行），否则一旦插入分隔行，`selected`
    // 与屏幕上第几行的对应关系就错位，末尾动作项会滚出可视区。
    enum DisplayRow {
        Item { text: String, selected: bool },
        Separator,
    }
    let mut rows: Vec<DisplayRow> = Vec::with_capacity(picker.items.len() + 1);
    let mut selected_row_idx: usize = 0;
    let mut seen_non_action = false;
    let mut inserted_sep = false;
    for (index, item) in picker.items.iter().enumerate() {
        let is_action = matches!(item, PickerItem::Action(_));
        if is_action && seen_non_action && !inserted_sep {
            rows.push(DisplayRow::Separator);
            inserted_sep = true;
        }
        if !is_action {
            seen_non_action = true;
        }
        let is_selected = index == picker.selected;
        if is_selected {
            selected_row_idx = rows.len();
        }
        rows.push(DisplayRow::Item {
            text: format_picker_item(picker.kind, item),
            selected: is_selected,
        });
    }

    // 行数 + 边框 2 行 + 提示 1 行。上限 20，避免在超大终端占满一屏。
    let wanted = rows.len() as u16 + 3;
    let height = wanted.clamp(6, 20).min(area.height);
    let width = area.width.saturating_sub(4).clamp(44, 76).min(area.width);
    let box_area = ratatui::layout::Rect {
        x: area.x + (area.width.saturating_sub(width)) / 2,
        y: area.y + (area.height.saturating_sub(height)) / 3,
        width,
        height,
    };
    frame.render_widget(Clear, box_area);

    let visible = usize::from(box_area.height.saturating_sub(3));
    let start = if selected_row_idx >= visible && visible > 0 {
        selected_row_idx + 1 - visible
    } else {
        0
    };
    let mut lines: Vec<Line<'static>> = Vec::with_capacity(visible + 1);
    for row in rows.into_iter().skip(start).take(visible) {
        match row {
            DisplayRow::Separator => {
                lines.push(Line::from(Span::styled("  ── 操作 ──".to_string(), dim)));
            }
            DisplayRow::Item { text, selected } => {
                if selected {
                    lines.push(Line::from(Span::styled(text, selected_style)));
                } else {
                    lines.push(Line::from(text));
                }
            }
        }
    }
    lines.push(Line::from(Span::styled(
        "↑↓ 选择 · Enter 确认 · Esc 取消".to_string(),
        dim,
    )));
    frame.render_widget(
        Paragraph::new(Text::from(lines))
            .block(Block::default().borders(Borders::ALL).title(title)),
        box_area,
    );
}
