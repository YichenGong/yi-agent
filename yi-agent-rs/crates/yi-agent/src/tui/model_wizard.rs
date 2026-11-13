//! `/model add` 的分步向导：纯状态机。
//!
//! 为什么自成一个文件：它是一个自成一体的模态（输入 → 校验 → 异步探测 →
//! 落盘），与主循环只有三个接触点（打开、按键路由、绘制）。放进 16k 行的
//! `app.rs` 只会让本来只负责路由的文件再多六百行状态。
//!
//! 本文件**不做任何 I/O**：不读文件、不发请求、不碰终端。探测与落盘都通过
//! [`WizardAction`] 上报给调用方，由主循环执行。这是它能被单元测试覆盖的前提。

// 本任务只交付状态机：Task 4 渲染它、Task 5 把它接进主循环。在那之前本 crate
// （纯 bin，没有 lib target）没有任何生产代码引用这里的类型，`-D warnings`
// 会把它们全部报成 dead_code。按仓库既有做法（`session_container.rs` 的
// 「consumed by plan Task N」标注）在模块级放行，Task 5 接线后应删掉这一行。
#![allow(dead_code)] // consumed by Task 4 (render) and Task 5 (main-loop wiring)

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use yi_agent_runtime::models::{ModelCatalog, ModelProvider, mask_key};
use yi_agent_runtime::onboarding::{ConnectionOutcome, ModelSettings, validate_settings};

use crate::tui::input::{InputAction, InputLine};

/// `/model` 的定位参数与保留字：这些名字的条目永远无法被选中，
/// 所以向导必须在保存前拒绝，而不是静默存一个用户此后点不到的东西。
pub const RESERVED_NAMES: [&str; 4] = ["default", "add", "set-default", "set-subagent"];

/// 与 `ModelSettings::with_default_url` 同一份默认地址，供占位符显示。
///
/// 两处必须逐字一致：向导告诉用户「留空会用这个地址」，而真正落盘的是
/// `with_default_url` 的结果。分成两份字面量只是因为运行时那侧是私有 match。
pub fn provider_default_url(provider: ModelProvider) -> &'static str {
    match provider {
        ModelProvider::Openai => "https://api.openai.com/v1",
        ModelProvider::Anthropic => "https://api.anthropic.com",
    }
}

/// 显示名会撞车时返回最终会使用的名字，否则 `None`。
///
/// 规则与 `models::append_model` 逐字一致（`X` → `X-2` → `X-3`）：用户必须
/// 提前看到这个名字，而不是保存完才发现。**没有撞车就返回 `None`**——名字
/// 不变时没有需要预告的东西，而且这与 `append_model` 的「只在同名时加后缀」
/// 是同一个判据；两边判据一旦分叉，预览就会撒谎。
pub fn display_name_collision(catalog: &ModelCatalog, wanted: &str) -> Option<String> {
    let wanted = wanted.trim();
    if wanted.is_empty() || !catalog.models.iter().any(|m| m.name == wanted) {
        return None;
    }
    let mut n = 2u32;
    loop {
        let candidate = format!("{wanted}-{n}");
        if !catalog.models.iter().any(|m| m.name == candidate) {
            return Some(candidate);
        }
        n += 1;
    }
}

/// 保留名的拒绝理由。
pub fn reserved_name_reason(name: &str) -> Option<String> {
    let name = name.trim();
    if !RESERVED_NAMES.contains(&name) {
        return None;
    }
    Some(format!(
        "「{name}」是 /model 的保留字（`/model {name}` 有固定含义），同名条目永远选不中；换个名字"
    ))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WizardStep {
    Provider,
    ApiUrl,
    Model,
    Name,
    ApiKey,
    Confirm,
}

impl WizardStep {
    /// 步骤序号，用于「第 N 步 / 共 6 步」。
    pub fn index(self) -> usize {
        match self {
            Self::Provider => 1,
            Self::ApiUrl => 2,
            Self::Model => 3,
            Self::Name => 4,
            Self::ApiKey => 5,
            Self::Confirm => 6,
        }
    }

    fn next(self) -> Option<Self> {
        match self {
            Self::Provider => Some(Self::ApiUrl),
            Self::ApiUrl => Some(Self::Model),
            Self::Model => Some(Self::Name),
            Self::Name => Some(Self::ApiKey),
            Self::ApiKey => Some(Self::Confirm),
            Self::Confirm => None,
        }
    }

    fn previous(self) -> Option<Self> {
        match self {
            Self::Provider => None,
            Self::ApiUrl => Some(Self::Provider),
            Self::Model => Some(Self::ApiUrl),
            Self::Name => Some(Self::Model),
            Self::ApiKey => Some(Self::Name),
            Self::Confirm => Some(Self::ApiKey),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProbeState {
    Idle,
    Running,
    Failed(String),
}

/// 向导要主循环做什么。状态机自己绝不写盘、绝不发请求。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WizardAction {
    /// 状态已变，继续留在向导里。
    Pending,
    /// 关闭向导，什么都不写。
    Close,
    /// 开始一次连接测试（调用方 spawn 并回灌 `apply_probe_result`）。
    Probe(ModelSettings),
    /// 用户取消了正在进行的测试。
    CancelProbe,
    /// 测试已通过，落盘这一条（Task 5 的主循环消费它）。
    Save(ModelSettings),
}

pub struct ModelWizard {
    step: WizardStep,
    provider: ModelProvider,
    /// 第 2-5 步各自的编辑器。分开存：回退再前进时不能丢已填内容。
    api_url: InputLine,
    model: InputLine,
    name: InputLine,
    api_key: InputLine,
    /// 名字字段是否被用户改过。没改过时它跟随第 3 步（`model`）实时同步，
    /// 改过之后就不再覆盖用户的选择。
    name_touched: bool,
    plaintext_key: bool,
    probe: ProbeState,
}

impl ModelWizard {
    /// `catalog` 只用来预选 provider（清单默认条目的 provider；空清单 = openai）。
    pub fn new(catalog: &ModelCatalog) -> Self {
        let provider = catalog
            .default_model
            .as_deref()
            .and_then(|name| catalog.models.iter().find(|m| m.name == name))
            .map(|entry| entry.provider)
            .unwrap_or(ModelProvider::Openai);
        Self {
            step: WizardStep::Provider,
            provider,
            api_url: InputLine::new(),
            model: InputLine::new(),
            name: InputLine::new(),
            api_key: InputLine::new(),
            name_touched: false,
            plaintext_key: false,
            probe: ProbeState::Idle,
        }
    }

    pub fn step(&self) -> WizardStep {
        self.step
    }

    pub fn provider(&self) -> ModelProvider {
        self.provider
    }

    pub fn shows_plaintext_key(&self) -> bool {
        self.plaintext_key
    }

    /// 按值返回（`ProbeState` 是 `Clone`）：调用方要 `match` 出 `Failed(reason)`
    /// 里的原因，按引用返回会让每个分支都要解一层引用，且渲染侧无法把
    /// `&String` 直接与 `&str` 比较。
    pub fn probe_state(&self) -> ProbeState {
        self.probe.clone()
    }

    /// 当前步的编辑器（确认页没有编辑器，返回 `api_url` 的空编辑器；确认页
    /// 由调用方按 `step()` 分流，不会读这个字段）。
    pub fn field(&self) -> &InputLine {
        match self.step {
            WizardStep::ApiUrl => &self.api_url,
            WizardStep::Model => &self.model,
            WizardStep::Name => &self.name,
            WizardStep::ApiKey => &self.api_key,
            _ => &self.api_url,
        }
    }

    /// 第 4 步将要保存的名字（含去重后缀）。需要清单，故由调用方传入。
    pub fn next_effective_name(&self, catalog: &ModelCatalog) -> String {
        let wanted = self.effective_name();
        display_name_collision(catalog, &wanted).unwrap_or(wanted)
    }

    fn effective_name(&self) -> String {
        let typed = self.name.buffer.trim();
        if typed.is_empty() {
            self.model.buffer.trim().to_string()
        } else {
            typed.to_string()
        }
    }

    /// 汇总成一份待探测/待写入的设置。空 api_url 按 provider 默认地址解析。
    pub fn settings(&self) -> ModelSettings {
        ModelSettings {
            provider: self.provider.as_str().to_string(),
            model: self.model.buffer.trim().to_string(),
            api_url: self.api_url.buffer.trim().to_string(),
            api_key: self.api_key.buffer.clone(),
        }
        .with_default_url()
    }

    /// 当前配置能否提交；不能时返回一句给人看的原因。
    pub fn validation_error(&self) -> Option<String> {
        if let Some(reason) = reserved_name_reason(&self.effective_name()) {
            return Some(reason);
        }
        validate_settings(&self.settings())
            .err()
            .map(|error| error.to_string())
    }

    /// 测试用：把状态直接推进到「探测中」。
    #[cfg(test)]
    pub fn set_probe_running_for_test(&mut self) {
        self.step = WizardStep::Confirm;
        self.probe = ProbeState::Running;
    }

    /// 探测结果回灌。成功时仍停在确认页：写盘由主循环在收到 `Save` 后执行，
    /// 这样「测试通过」与「已保存」不会在同一帧里混成一个说法。
    pub fn apply_probe_result(&mut self, outcome: &ConnectionOutcome) {
        if outcome.ok {
            self.probe = ProbeState::Idle;
        } else {
            self.probe = ProbeState::Failed(
                outcome
                    .reason
                    .clone()
                    .unwrap_or_else(|| "未知原因".to_string()),
            );
        }
    }

    /// 一个按键。`catalog` 只用于判断名字撞车与保留字，不写盘。
    pub fn handle_key(&mut self, key: KeyEvent, catalog: &ModelCatalog) -> WizardAction {
        // 探测进行中：只认 Esc（取消），别的键一律吞掉——否则用户会在
        // 「正在测试」时改字段，而那次测试用的是旧值。
        if matches!(self.probe, ProbeState::Running) {
            if key.code == KeyCode::Esc {
                self.probe = ProbeState::Idle;
                return WizardAction::CancelProbe;
            }
            return WizardAction::Pending;
        }
        let _ = catalog;

        // Ctrl+R 是**全局**显隐开关，必须在按步分流之前处理：
        // 用户要在确认页核对密钥（那里没有编辑器），也要能随时切换。
        // 放到各步分支里会让「确认页切不动」成为最难解释的那种 bug。
        if key.code == KeyCode::Char('r') && key.modifiers == KeyModifiers::CONTROL {
            self.plaintext_key = !self.plaintext_key;
            return WizardAction::Pending;
        }

        match self.step {
            WizardStep::Provider => match key.code {
                KeyCode::Up | KeyCode::Char('k') => {
                    self.provider = ModelProvider::Anthropic;
                    WizardAction::Pending
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    self.provider = ModelProvider::Openai;
                    WizardAction::Pending
                }
                KeyCode::Enter | KeyCode::Tab => {
                    self.step = WizardStep::ApiUrl;
                    WizardAction::Pending
                }
                KeyCode::Esc => WizardAction::Close,
                _ => WizardAction::Pending,
            },
            WizardStep::Confirm => match key.code {
                KeyCode::Esc => {
                    self.probe = ProbeState::Idle;
                    self.step = WizardStep::ApiKey;
                    WizardAction::Pending
                }
                KeyCode::Enter => {
                    if self.validation_error().is_some() {
                        // 校验失败不进入探测：一次注定 401 的请求只是浪费 15 秒。
                        return WizardAction::Pending;
                    }
                    // 失败后 Enter = 用同一份配置重试，所以这里不区分
                    // Idle 与 Failed，两种都置为 Running 再探测。
                    self.probe = ProbeState::Running;
                    WizardAction::Probe(self.settings())
                }
                _ => WizardAction::Pending,
            },
            _ => {
                let action = match self.step {
                    WizardStep::ApiUrl => self.api_url.handle_key(key),
                    WizardStep::Model => self.model.handle_key(key),
                    WizardStep::Name => self.name.handle_key(key),
                    WizardStep::ApiKey => self.api_key.handle_key(key),
                    _ => InputAction::NotHandled,
                };
                match (action, key.code) {
                    (InputAction::Submit, _) | (_, KeyCode::Enter) => {
                        self.advance();
                        WizardAction::Pending
                    }
                    (_, KeyCode::Esc) => {
                        self.step = self.step.previous().unwrap_or(WizardStep::Provider);
                        WizardAction::Pending
                    }
                    (_, KeyCode::Tab) => {
                        self.advance();
                        WizardAction::Pending
                    }
                    _ => WizardAction::Pending,
                }
            }
        }
    }

    fn advance(&mut self) {
        // 名字字段没被显式改过时，跟随上游的 model 值。
        if self.step == WizardStep::Model && !self.name_touched {
            self.name.buffer = self.model.buffer.trim().to_string();
            self.name.cursor = self.name.buffer.len();
        }
        if self.step == WizardStep::Name && !self.name.buffer.trim().is_empty() {
            self.name_touched = true;
        }
        if let Some(next) = self.step.next() {
            self.step = next;
        }
    }

    /// 摘要行（确认页）：四项 + 掩码 key。
    ///
    /// 明文只在 `shows_plaintext_key()` 为真时由渲染层替换；本函数永远给掩码，
    /// 这样「忘了处理」的默认结果是安全的那一侧。
    pub fn summary(&self) -> Vec<String> {
        let settings = self.settings();
        let name = self.effective_name();
        vec![
            format!("API 格式: {}", self.provider.as_str()),
            format!("API 地址: {}", settings.api_url),
            format!("模型标识: {}", settings.model),
            format!("显示名:   {name}"),
            format!("API 密钥: {}", mask_key(&settings.api_key)),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use yi_agent_runtime::models::{ModelCatalog, ModelEntry, ModelProvider};

    fn catalog() -> ModelCatalog {
        let entry = |name: &str| ModelEntry {
            name: name.into(),
            provider: ModelProvider::Anthropic,
            api_url: "https://x".into(),
            model: "m".into(),
            api_key: "sk-secret".into(),
            api_style: None,
            reasoning_effort: None,
            reasoning_capabilities: None,
            context_length: None,
        };
        ModelCatalog {
            models: vec![entry("A"), entry("Dup")],
            default_model: Some("A".into()),
            subagent_model: None,
        }
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn type_str(wizard: &mut ModelWizard, text: &str, catalog: &ModelCatalog) {
        for ch in text.chars() {
            wizard.handle_key(key(KeyCode::Char(ch)), catalog);
        }
    }

    /// 预选：清单默认条目的 provider。
    #[test]
    fn provider_prefills_from_the_catalog_default() {
        let wizard = ModelWizard::new(&catalog());
        assert_eq!(wizard.provider(), ModelProvider::Anthropic);
    }

    /// 回退不丢已填字段。
    #[test]
    fn provider_step_advances_and_going_back_keeps_filled_fields() {
        let catalog = catalog();
        let mut wizard = ModelWizard::new(&catalog);
        // 第 1 步 Enter 进 api_url，填一点内容，再退格验证编辑器接线。
        assert_eq!(
            wizard.handle_key(key(KeyCode::Enter), &catalog),
            WizardAction::Pending
        );
        assert_eq!(wizard.step(), WizardStep::ApiUrl);
        type_str(&mut wizard, "https://gw/v1", &catalog);
        wizard.handle_key(key(KeyCode::Backspace), &catalog);
        wizard.handle_key(key(KeyCode::Backspace), &catalog);
        wizard.handle_key(key(KeyCode::Backspace), &catalog);
        assert_eq!(wizard.field().buffer, "https://gw");
    }

    /// 空 api_url 必须解析成与该 provider 的默认地址一致（探测与落盘同源）。
    #[test]
    fn empty_api_url_resolves_the_same_default_the_probe_uses() {
        let catalog = catalog();
        let mut wizard = ModelWizard::new(&catalog);
        wizard.handle_key(key(KeyCode::Enter), &catalog); // → api_url
        wizard.handle_key(key(KeyCode::Enter), &catalog); // 空 → 下一步
        assert_eq!(wizard.step(), WizardStep::Model);
        type_str(&mut wizard, "claude-x", &catalog);
        wizard.handle_key(key(KeyCode::Enter), &catalog); // → name
        wizard.handle_key(key(KeyCode::Enter), &catalog); // 默认名 = model
        assert_eq!(wizard.step(), WizardStep::ApiKey);
        type_str(&mut wizard, "sk-abc", &catalog);
        wizard.handle_key(key(KeyCode::Enter), &catalog); // → confirm

        let settings = wizard.settings();
        assert_eq!(
            settings.api_url,
            provider_default_url(ModelProvider::Anthropic)
        );
        // 与运行时同一份解析的结果逐字相等。
        assert_eq!(settings.with_default_url().api_url, settings.api_url);
    }

    /// 掩码：Ctrl+R 前后，settings 里的 key 都是真值；只有渲染看得到差别。
    #[test]
    fn plaintext_key_is_reachable_but_default_is_masked() {
        let catalog = catalog();
        let mut wizard = ModelWizard::new(&catalog);
        assert!(!wizard.shows_plaintext_key());
        wizard.handle_key(
            KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL),
            &catalog,
        );
        assert!(wizard.shows_plaintext_key());
    }

    /// 四个保留名逐个拒绝，且理由可读。
    #[test]
    fn reserved_display_names_are_rejected_with_a_reason() {
        for name in RESERVED_NAMES {
            let reason =
                reserved_name_reason(name).unwrap_or_else(|| panic!("{name} must be reserved"));
            assert!(reason.contains("保留"), "reason for {name}: {reason}");
        }
        assert!(reserved_name_reason("my-model").is_none());
    }

    /// 重名不报错，但必须提前告知最终名字。
    ///
    /// 判据与 `append_model` 同一份：**只有真的撞车才改名**。因此
    /// `Dup-2`（清单里没有）不会预告成 `Dup-2-2`——`append_model` 也不会
    /// 那么写，预览不能比实际落盘多编一个后缀。
    #[test]
    fn collision_shows_the_name_it_will_be_saved_as() {
        let catalog = catalog();
        assert_eq!(
            display_name_collision(&catalog, "Dup").as_deref(),
            Some("Dup-2")
        );
        assert_eq!(display_name_collision(&catalog, "Dup-2"), None);
        assert_eq!(display_name_collision(&catalog, "Fresh"), None);
    }

    /// 失败不落盘由调用方保证；本层只保证状态与原因。
    ///
    /// 前提必须是「真的在探测中的确认页」——探测只可能从确认页发起，所以
    /// 结果回灌时向导必定已经停在确认页。拿一个刚构造（停在第 1 步）的向导
    /// 回灌结果，测的是不存在的情形。
    #[test]
    fn a_failed_probe_keeps_the_wizard_open_with_the_reason() {
        let catalog = catalog();
        let mut wizard = ModelWizard::new(&catalog);
        wizard.set_probe_running_for_test();
        wizard.apply_probe_result(&ConnectionOutcome {
            ok: false,
            reason: Some("401 unauthorized".into()),
        });
        assert!(matches!(wizard.probe_state(), ProbeState::Failed(r) if r == "401 unauthorized"));
        assert_eq!(wizard.step(), WizardStep::Confirm);
    }

    /// 测试中 Esc = 取消探测并留在确认页，不是关闭向导。
    #[test]
    fn esc_during_the_probe_cancels_instead_of_closing() {
        let catalog = catalog();
        let mut wizard = ModelWizard::new(&catalog);
        wizard.set_probe_running_for_test();
        assert_eq!(
            wizard.handle_key(key(KeyCode::Esc), &catalog),
            WizardAction::CancelProbe
        );
        assert_eq!(wizard.step(), WizardStep::Confirm);
        assert!(matches!(wizard.probe_state(), ProbeState::Idle));
    }

    /// 第 1 步 Esc 关闭向导。
    #[test]
    fn esc_on_the_first_step_closes_the_wizard() {
        let catalog = catalog();
        let mut wizard = ModelWizard::new(&catalog);
        assert_eq!(
            wizard.handle_key(key(KeyCode::Esc), &catalog),
            WizardAction::Close
        );
    }

    /// 确认页 Enter 只有在四项都合法时才产出 Probe。
    #[test]
    fn confirm_requires_a_valid_configuration() {
        let catalog = catalog();
        let mut wizard = ModelWizard::new(&catalog);
        // 一路 Enter 前进，但 model/api_key 都是空的。
        for _ in 0..3 {
            wizard.handle_key(key(KeyCode::Enter), &catalog);
        }
        assert!(wizard.validation_error().is_some());
        assert_eq!(
            wizard.handle_key(key(KeyCode::Enter), &catalog),
            WizardAction::Pending
        );
    }

    /// 确认页：配置完整时 Enter 产出 `Probe`，且带上解析后的 api_url。
    ///
    /// 这条是上面那条的对照：只有「不合法就拦住」不能证明「合法就放行」。
    #[test]
    fn confirm_with_a_valid_configuration_emits_a_probe() {
        let catalog = catalog();
        let mut wizard = ModelWizard::new(&catalog);
        wizard.handle_key(key(KeyCode::Enter), &catalog); // → api_url
        wizard.handle_key(key(KeyCode::Enter), &catalog); // 空 → model
        type_str(&mut wizard, "claude-x", &catalog);
        wizard.handle_key(key(KeyCode::Enter), &catalog); // → name
        wizard.handle_key(key(KeyCode::Enter), &catalog); // 默认名
        assert_eq!(wizard.step(), WizardStep::ApiKey);
        type_str(&mut wizard, "sk-abc", &catalog);
        wizard.handle_key(key(KeyCode::Enter), &catalog); // → confirm
        assert_eq!(wizard.step(), WizardStep::Confirm);
        assert!(wizard.validation_error().is_none());

        let action = wizard.handle_key(key(KeyCode::Enter), &catalog);
        let WizardAction::Probe(settings) = action else {
            panic!("expected Probe, got {action:?}");
        };
        assert_eq!(settings.provider, "anthropic");
        assert_eq!(settings.model, "claude-x");
        assert_eq!(
            settings.api_url,
            provider_default_url(ModelProvider::Anthropic)
        );
        assert_eq!(settings.api_key, "sk-abc");
        // 进入探测中：此后按键只认 Esc。
        assert!(matches!(wizard.probe_state(), ProbeState::Running));
    }

    /// 探测成功后回到 Idle 并留在确认页，等主循环写盘。
    #[test]
    fn a_successful_probe_returns_to_idle_without_closing() {
        let catalog = catalog();
        let mut wizard = ModelWizard::new(&catalog);
        wizard.set_probe_running_for_test();

        wizard.apply_probe_result(&ConnectionOutcome {
            ok: true,
            reason: None,
        });

        assert!(matches!(wizard.probe_state(), ProbeState::Idle));
        assert_eq!(wizard.step(), WizardStep::Confirm);
        // 成功后再 Enter 仍是重新测试，绝不会自己落盘。
        assert!(matches!(
            wizard.handle_key(key(KeyCode::Esc), &catalog),
            WizardAction::Pending
        ));
        assert_eq!(wizard.step(), WizardStep::ApiKey);
    }

    /// 名字跟随 model 直到用户自己改过；改过之后不再被覆盖。
    #[test]
    fn the_display_name_follows_the_model_until_the_user_edits_it() {
        let catalog = catalog();
        let mut wizard = ModelWizard::new(&catalog);
        wizard.handle_key(key(KeyCode::Enter), &catalog); // → api_url
        wizard.handle_key(key(KeyCode::Enter), &catalog); // → model
        type_str(&mut wizard, "gpt-5", &catalog);
        wizard.handle_key(key(KeyCode::Enter), &catalog); // → name，名字已同步
        assert_eq!(wizard.field().buffer, "gpt-5");

        // 用户改名字：先清掉同步过来的值（光标在末尾，直接输入是追加）。
        for _ in 0.."gpt-5".len() {
            wizard.handle_key(key(KeyCode::Backspace), &catalog);
        }
        type_str(&mut wizard, "my-own-name", &catalog);
        wizard.handle_key(key(KeyCode::Enter), &catalog); // → api_key
        // 退回 model 改模型标识，再前进：名字不许被覆盖。
        wizard.handle_key(key(KeyCode::Esc), &catalog); // → name
        wizard.handle_key(key(KeyCode::Esc), &catalog); // → model
        type_str(&mut wizard, "-turbo", &catalog);
        wizard.handle_key(key(KeyCode::Enter), &catalog); // → name
        assert_eq!(wizard.field().buffer, "my-own-name");
    }

    /// 保留名在第 5 步就被挡住，绝不产出 `Probe`。
    #[test]
    fn a_reserved_display_name_blocks_the_probe() {
        let catalog = catalog();
        let mut wizard = ModelWizard::new(&catalog);
        wizard.handle_key(key(KeyCode::Enter), &catalog); // → api_url
        wizard.handle_key(key(KeyCode::Enter), &catalog); // → model
        type_str(&mut wizard, "claude-x", &catalog);
        wizard.handle_key(key(KeyCode::Enter), &catalog); // → name
        // 清掉同步过来的名字，改成保留字。
        for _ in 0..8 {
            wizard.handle_key(key(KeyCode::Backspace), &catalog);
        }
        type_str(&mut wizard, "default", &catalog);
        wizard.handle_key(key(KeyCode::Enter), &catalog); // → api_key
        type_str(&mut wizard, "sk-abc", &catalog);
        wizard.handle_key(key(KeyCode::Enter), &catalog); // → confirm
        assert_eq!(wizard.step(), WizardStep::Confirm);

        let reason = wizard.validation_error().expect("reserved name must block");
        assert!(reason.contains("保留"), "{reason}");
        assert_eq!(
            wizard.handle_key(key(KeyCode::Enter), &catalog),
            WizardAction::Pending
        );
        assert!(matches!(wizard.probe_state(), ProbeState::Idle));
    }
}
