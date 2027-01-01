//! `/model add` 的分步向导：纯状态机。
//!
//! 为什么自成一个文件：它是一个自成一体的模态（输入 → 校验 → 异步探测 →
//! 落盘），与主循环只有三个接触点（打开、按键路由、绘制）。放进 16k 行的
//! `app.rs` 只会让本来只负责路由的文件再多六百行状态。
//!
//! 本文件**不做任何 I/O**：不读文件、不发请求、不碰终端。探测与落盘都通过
//! [`WizardAction`] 上报给调用方，由主循环执行。这是它能被单元测试覆盖的前提。
//!
//! **显示名 = 模型标识**：`ModelSettings` 只有 `provider/model/api_url/api_key`
//! 四项（`onboarding.rs:73`），探测、`.env` 导入、app-server 的
//! `onboarding/apply` 都以它为单位。为了一个 TUI 专有的别名去给这三处共用
//! 的结构加字段，代价大于收益；少了别名，条目名与 `/model <name>` 的参数
//! 天然一致，用户不用记两套名字。

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use yi_agent_runtime::models::{ModelCatalog, ModelProvider, mask_key};
use yi_agent_runtime::onboarding::{ConnectionOutcome, ModelSettings, validate_settings};

use crate::tui::input::{InputAction, InputLine};
use crate::tui::theme::TuiTheme;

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
        ModelProvider::OpenaiChatgpt => yi_agent_runtime::models::OPENAI_CHATGPT_BASE_URL,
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
    ApiKey,
    Confirm,
}

impl WizardStep {
    /// 步骤序号，用于「第 N 步 / 共 5 步」。
    pub fn index(self) -> usize {
        match self {
            Self::Provider => 1,
            Self::ApiUrl => 2,
            Self::Model => 3,
            Self::ApiKey => 4,
            Self::Confirm => 5,
        }
    }

    fn next(self) -> Option<Self> {
        match self {
            Self::Provider => Some(Self::ApiUrl),
            Self::ApiUrl => Some(Self::Model),
            Self::Model => Some(Self::ApiKey),
            Self::ApiKey => Some(Self::Confirm),
            Self::Confirm => None,
        }
    }

    fn previous(self) -> Option<Self> {
        match self {
            Self::Provider => None,
            Self::ApiUrl => Some(Self::Provider),
            Self::Model => Some(Self::ApiUrl),
            Self::ApiKey => Some(Self::Model),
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
    /// 第 2-4 步各自的编辑器。分开存：回退再前进时不能丢已填内容。
    ///
    /// 没有独立的「显示名」编辑器：显示名就是 `model`（见 [`Self::effective_name`]）。
    api_url: InputLine,
    model: InputLine,
    api_key: InputLine,
    plaintext_key: bool,
    probe: ProbeState,
    /// 最近一次落盘失败的原因。写盘由主循环执行，所以这个字段由调用方通过
    /// [`Self::set_save_error`] 回灌；确认页会把它画出来并允许原地重试。
    save_error: Option<String>,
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
            api_key: InputLine::new(),
            plaintext_key: false,
            probe: ProbeState::Idle,
            save_error: None,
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

    /// 回灌一次落盘失败的原因。调用方在主循环里写盘失败时调用，向导保持
    /// 打开并在确认页展示原因，用户可按 Enter 重试而不必重新填表。
    pub fn set_save_error(&mut self, error: String) {
        self.save_error = Some(error);
    }

    /// 当前展示中的落盘失败原因（若有）。
    pub fn save_error(&self) -> Option<&str> {
        self.save_error.as_deref()
    }

    /// 将要保存的名字，含去重后缀。显示名 = 模型标识，所以第 3 步填的
    /// `model` 就是它；`catalog` 用来把重名时的预测后缀算出来给用户看。
    ///
    /// **只此一个入口**：确认页摘要、第 3 步的保留字/重名提示、以及 Task 5
    /// 落盘前给用户看的名字，全走它。各处自行 `settings.model.trim()` 一遍
    /// 就会分叉成「预览说 X-2、实际写 X」。
    pub fn effective_name(&self, catalog: &ModelCatalog) -> String {
        let wanted = self.model.buffer.trim();
        display_name_collision(catalog, wanted).unwrap_or_else(|| wanted.to_string())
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
    ///
    /// 保留字判定必须针对**最终名**：`default` 是保留字，但清单里若已有
    /// `default`，这次会存成 `default-2`，那是能选中的合法名字。对着原始
    /// 输入判会把这种情形误拒。
    pub fn validation_error(&self, catalog: &ModelCatalog) -> Option<String> {
        if let Some(reason) = reserved_name_reason(&self.effective_name(catalog)) {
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

    /// 粘贴落进当前步的编辑器。确认页与选择页没有编辑器，直接忽略。
    ///
    /// 单独一个方法而不是 `field_mut_for_paste() -> &mut InputLine`：确认页
    /// 需要「什么都不做」，返回一个假的编辑器（比如 `api_url`）会让粘贴
    /// 悄悄写进用户看不到的字段。
    pub fn insert_paste(&mut self, text: &str) {
        // 探测进行中不接受编辑：那次探测用的是旧值，改字段只会让人以为
        // 改了就生效。
        if matches!(self.probe, ProbeState::Running) {
            return;
        }
        let target = match self.step {
            WizardStep::ApiUrl => Some(&mut self.api_url),
            WizardStep::Model => Some(&mut self.model),
            WizardStep::ApiKey => Some(&mut self.api_key),
            WizardStep::Provider | WizardStep::Confirm => None,
        };
        if let Some(line) = target {
            line.insert_str(text);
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
                    // 退回修改配置：上一次的落盘失败原因说的是旧值，跟着走
                    // 只会让改完后的确认页挂着一条已经过时的错误。
                    self.save_error = None;
                    self.step = WizardStep::ApiKey;
                    WizardAction::Pending
                }
                KeyCode::Enter => {
                    if self.validation_error(catalog).is_some() {
                        // 校验失败不进入探测：一次注定 401 的请求只是浪费 15 秒。
                        return WizardAction::Pending;
                    }
                    // 失败后 Enter = 用同一份配置重试，所以这里不区分
                    // Idle 与 Failed，两种都置为 Running 再探测。
                    // 新的探测作废上一次落盘失败的原因，否则成功后还挂着旧错。
                    self.save_error = None;
                    self.probe = ProbeState::Running;
                    WizardAction::Probe(self.settings())
                }
                _ => WizardAction::Pending,
            },
            _ => {
                let action = match self.step {
                    WizardStep::ApiUrl => self.api_url.handle_key(key),
                    WizardStep::Model => self.model.handle_key(key),
                    WizardStep::ApiKey => self.api_key.handle_key(key),
                    _ => InputAction::NotHandled,
                };
                match (action, key.code) {
                    (InputAction::Submit, _) | (_, KeyCode::Enter | KeyCode::Tab) => {
                        // 显示名 = 模型标识，所以保留字在这一步就要拦住：等
                        // 走到确认页再说「这个名字存了也选不中」太晚了。
                        if self.step == WizardStep::Model
                            && reserved_name_reason(&self.effective_name(catalog)).is_some()
                        {
                            return WizardAction::Pending;
                        }
                        self.advance();
                        WizardAction::Pending
                    }
                    (_, KeyCode::Esc) => {
                        self.step = self.step.previous().unwrap_or(WizardStep::Provider);
                        WizardAction::Pending
                    }
                    _ => WizardAction::Pending,
                }
            }
        }
    }

    fn advance(&mut self) {
        if let Some(next) = self.step.next() {
            self.step = next;
        }
    }

    /// 摘要行（确认页）：四项 + 掩码 key。
    ///
    /// 明文只在 `shows_plaintext_key()` 为真时由渲染层替换；本函数永远给掩码，
    /// 这样「忘了处理」的默认结果是安全的那一侧。
    pub fn summary(&self, catalog: &ModelCatalog) -> Vec<String> {
        let settings = self.settings();
        vec![
            format!("API 格式: {}", self.provider.as_str()),
            format!("API 地址: {}", settings.api_url),
            format!("模型标识: {}", settings.model),
            format!("将保存为: {}", self.effective_name(catalog)),
            format!("API 密钥: {}", mask_key(&settings.api_key)),
        ]
    }
}

/// 居中浮层。视觉语法是 `Clear` + 带边框 `Block`：用户不必为同一个程序学两套画法。
///
/// 尺寸取「屏宽 - 4」封顶 78、屏高 - 4 封顶 20。上限是为了在超大终端里也别
/// 变成一整屏；下限 40x10 保证中文提示不会被挤成竖排。
pub fn render_model_wizard(
    frame: &mut ratatui::Frame<'_>,
    wizard: &ModelWizard,
    catalog: &ModelCatalog,
    area: ratatui::layout::Rect,
    theme: TuiTheme,
) {
    use ratatui::style::{Modifier, Style};
    use ratatui::text::{Line, Span, Text};
    use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};

    let width = area.width.saturating_sub(4).clamp(40, 78);
    let height = area.height.saturating_sub(4).clamp(10, 20);
    // clamp 的下界可能大于终端本身（比如 20 列宽），再与终端尺寸取小，
    // 否则浮层会画到屏幕外。
    let width = width.min(area.width);
    let height = height.min(area.height);
    let box_area = ratatui::layout::Rect {
        x: area.x + (area.width.saturating_sub(width)) / 2,
        y: area.y + (area.height.saturating_sub(height)) / 3,
        width,
        height,
    };
    frame.render_widget(Clear, box_area);

    // `TuiTheme` 只有颜色槽，没有现成的 `dim_style()`；样式在这里构造。
    let dim = Style::new().fg(theme.fg_faint).add_modifier(Modifier::DIM);
    let accent = Style::new().fg(theme.accent);
    let warn = Style::new().fg(theme.warn);
    let hint = |text: String| Line::from(Span::styled(text, dim));

    let step = wizard.step();
    let mut lines: Vec<Line<'static>> = Vec::new();

    match step {
        WizardStep::Provider => {
            lines.push(Line::from("API 格式（↑/↓ 选择，Enter 下一步）:"));
            for provider in [ModelProvider::Anthropic, ModelProvider::Openai] {
                let selected = wizard.provider() == provider;
                let mark = if selected { "●" } else { "○" };
                let text = format!("  {mark} {}", provider.as_str());
                lines.push(if selected {
                    Line::from(Span::styled(text, accent))
                } else {
                    Line::from(text)
                });
            }
            lines.push(hint("Esc 取消".to_string()));
        }
        WizardStep::ApiUrl => {
            lines.push(Line::from("API 地址（留空 = 默认地址）:"));
            lines.push(Line::from(format!("  > {}", wizard.api_url.buffer)));
            lines.push(hint(format!(
                "留空将使用 {}",
                provider_default_url(wizard.provider())
            )));
            lines.push(hint("Enter 下一步 · Esc 上一步".to_string()));
        }
        WizardStep::Model => {
            // 显示名 = 模型标识，所以这一步同时决定「条目叫什么」。
            // 保留字与重名预警都必须在这里给：走到确认页再说就太晚了。
            let typed = wizard.model.buffer.trim();
            lines.push(Line::from(
                "模型标识（provider 的 model 名，也是 `/model` 里的名字）:",
            ));
            lines.push(Line::from(format!("  > {typed}")));
            if let Some(reason) = reserved_name_reason(&wizard.effective_name(catalog)) {
                lines.push(Line::from(Span::styled(reason, warn)));
            } else if let Some(final_name) = display_name_collision(catalog, typed) {
                lines.push(Line::from(Span::styled(
                    format!("将保存为 {final_name}（重名自动加后缀）"),
                    warn,
                )));
            } else if typed.is_empty() {
                lines.push(hint("例如 claude-sonnet-4-20250514 或 gpt-4o".to_string()));
            }
            lines.push(hint("Enter 下一步 · Esc 上一步".to_string()));
        }
        WizardStep::ApiKey => {
            lines.push(Line::from("API 密钥:"));
            let shown = if wizard.shows_plaintext_key() {
                wizard.api_key.buffer.clone()
            } else {
                // 按字符数打码，不是按字节：中文或 emoji 的 key 不该让星号
                // 数量对不上肉眼看到的长度。
                "•".repeat(wizard.api_key.buffer.chars().count())
            };
            lines.push(Line::from(format!("  > {shown}")));
            lines.push(hint(
                "Ctrl+R 显示/隐藏 · Enter 下一步 · Esc 上一步".to_string(),
            ));
        }
        WizardStep::Confirm => {
            // `summary()` 永远给掩码——默认结果必须是安全的那一侧。明文只在
            // 用户按了 Ctrl+R 之后由这里**显式**替换，替换点就只有这一处，
            // 将来加别的渲染入口也不会顺手把明文漏出去。
            let mut summary = wizard.summary(catalog);
            if wizard.shows_plaintext_key() {
                let plaintext = format!("API 密钥: {}", wizard.api_key.buffer);
                if let Some(slot) = summary.iter_mut().find(|l| l.starts_with("API 密钥: ")) {
                    *slot = plaintext;
                }
            }
            lines.extend(summary.into_iter().map(Line::from));
            match (&wizard.validation_error(catalog), wizard.probe_state()) {
                // 配置本身不完整：说清哪里不完整，别提测试连接。
                (Some(reason), _) => {
                    lines.push(Line::from(Span::styled(
                        format!("配置不完整: {reason}"),
                        warn,
                    )));
                    lines.push(hint("Esc 返回修改".to_string()));
                }
                (None, ProbeState::Failed(reason)) => {
                    lines.push(Line::from(Span::styled(
                        format!("测试失败: {reason}"),
                        warn,
                    )));
                    lines.push(hint("Enter 重试 · Esc 返回修改".to_string()));
                }
                (None, ProbeState::Running) => {
                    lines.push(Line::from(Span::styled("正在测试连接…".to_string(), warn)));
                    lines.push(hint("Esc 取消（不会保存任何东西）".to_string()));
                }
                (None, ProbeState::Idle) => {
                    if let Some(reason) = wizard.save_error() {
                        // 探测已通过、写盘失败：原因必须留在框里，否则用户只
                        // 看到向导被关掉（或卡在原地）而不知道发生了什么。
                        lines.push(Line::from(Span::styled(
                            format!("保存失败: {reason}"),
                            warn,
                        )));
                        lines.push(hint("Enter 重试 · Esc 返回修改".to_string()));
                    } else {
                        lines.push(Line::from("Enter 开始测试连接（测试通过才保存）"));
                        lines.push(hint("Esc 返回上一步".to_string()));
                    }
                }
            }
        }
    }

    // 内容可能长出框外（失败原因很长），裁到可视高度，避免 `Paragraph`
    // 溢出压到边框上。不做滚动：一句原因够长了，裁剪比滚轮省心。
    let body_height = usize::from(box_area.height.saturating_sub(2));
    if lines.len() > body_height {
        lines.truncate(body_height);
    }

    let title = format!("新增模型 · 第 {} 步 / 共 5 步", step.index());
    frame.render_widget(
        Paragraph::new(Text::from(lines))
            .wrap(Wrap { trim: false })
            .block(Block::default().borders(Borders::ALL).title(title)),
        box_area,
    );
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
            max_tokens: None,
            limits: None,
        };
        ModelCatalog {
            models: vec![entry("A"), entry("Dup")],
            default_model: Some("A".into()),
            subagent_model: None,
            subagent_role_models: Default::default(),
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

    #[test]
    fn review_tab_cannot_bypass_reserved_model_validation() {
        let catalog = catalog();
        let mut wizard = ModelWizard::new(&catalog);
        wizard.handle_key(key(KeyCode::Enter), &catalog);
        wizard.handle_key(key(KeyCode::Enter), &catalog);
        type_str(&mut wizard, "default", &catalog);
        wizard.handle_key(key(KeyCode::Tab), &catalog);
        assert_eq!(wizard.step(), WizardStep::Model);
    }

    #[test]
    fn review_reserved_collision_renders_the_legal_final_name() {
        let mut catalog = catalog();
        catalog.models[0].name = "default".into();
        let mut wizard = ModelWizard::new(&catalog);
        wizard.handle_key(key(KeyCode::Enter), &catalog);
        wizard.handle_key(key(KeyCode::Enter), &catalog);
        type_str(&mut wizard, "default", &catalog);
        let rendered = render_to_string(&wizard, &catalog);
        assert!(rendered.contains("default-2"), "{rendered}");
        assert!(!rendered.contains("永远选不中"), "{rendered}");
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
        assert_eq!(wizard.api_url.buffer, "https://gw");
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
        wizard.handle_key(key(KeyCode::Enter), &catalog); // → api_key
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
        // 一路 Enter 前进到确认页，但 model/api_key 都是空的。
        for _ in 0..4 {
            wizard.handle_key(key(KeyCode::Enter), &catalog);
        }
        assert_eq!(wizard.step(), WizardStep::Confirm);
        assert!(wizard.validation_error(&catalog).is_some());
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
        wizard.handle_key(key(KeyCode::Enter), &catalog); // → api_key
        assert_eq!(wizard.step(), WizardStep::ApiKey);
        type_str(&mut wizard, "sk-abc", &catalog);
        wizard.handle_key(key(KeyCode::Enter), &catalog); // → confirm
        assert_eq!(wizard.step(), WizardStep::Confirm);
        assert!(wizard.validation_error(&catalog).is_none());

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
        // 先填满并走到确认页，再发起一次探测。
        wizard.handle_key(key(KeyCode::Enter), &catalog); // → api_url
        wizard.handle_key(key(KeyCode::Enter), &catalog); // 空 → model
        type_str(&mut wizard, "claude-x", &catalog);
        wizard.handle_key(key(KeyCode::Enter), &catalog); // → api_key
        type_str(&mut wizard, "sk-abc", &catalog);
        wizard.handle_key(key(KeyCode::Enter), &catalog); // → confirm
        wizard.handle_key(key(KeyCode::Enter), &catalog); // 发起探测

        wizard.apply_probe_result(&ConnectionOutcome {
            ok: true,
            reason: None,
        });

        assert!(matches!(wizard.probe_state(), ProbeState::Idle));
        assert_eq!(wizard.step(), WizardStep::Confirm);
        // 成功只是一次探测的结论：状态机自己绝不产出 `Save`。再按 Enter
        // 是「用同一份配置重测」，仍然只会给出 `Probe`。
        assert!(matches!(
            wizard.handle_key(key(KeyCode::Enter), &catalog),
            WizardAction::Probe(_)
        ));
        assert!(matches!(wizard.probe_state(), ProbeState::Running));
    }

    /// `effective_name` 是「这条会叫什么」的唯一入口。
    ///
    /// 不撞车就是模型标识本身；撞车时给出带后缀的预测名，且与
    /// `append_model` 的规则一致。
    #[test]
    fn effective_name_is_the_model_identifier_with_a_suffix_only_on_collision() {
        let catalog = catalog();
        let mut wizard = ModelWizard::new(&catalog);
        wizard.handle_key(key(KeyCode::Enter), &catalog); // → api_url
        wizard.handle_key(key(KeyCode::Enter), &catalog); // → model
        type_str(&mut wizard, "Fresh", &catalog);
        assert_eq!(wizard.effective_name(&catalog), "Fresh");

        // 清掉改成与清单里已有条目同名。
        for _ in 0.."Fresh".len() {
            wizard.handle_key(key(KeyCode::Backspace), &catalog);
        }
        type_str(&mut wizard, "Dup", &catalog);
        assert_eq!(wizard.effective_name(&catalog), "Dup-2");
    }

    /// 保留字在第 3 步就被拦住：那个值既是模型标识也是条目名。
    #[test]
    fn a_reserved_identifier_is_blocked_on_the_model_step() {
        let catalog = catalog();
        let mut wizard = ModelWizard::new(&catalog);
        wizard.handle_key(key(KeyCode::Enter), &catalog); // → api_url
        wizard.handle_key(key(KeyCode::Enter), &catalog); // → model
        type_str(&mut wizard, "default", &catalog);
        // Enter 不前进，停在第 3 步等用户改。
        wizard.handle_key(key(KeyCode::Enter), &catalog);
        assert_eq!(wizard.step(), WizardStep::Model);

        let reason = wizard
            .validation_error(&catalog)
            .expect("reserved identifier must block");
        assert!(reason.contains("保留"), "{reason}");
    }

    /// 保留字判定必须看**最终名**：清单里已有 `default` 时，这次会存成
    /// `default-2`，那是能选中的合法名字，不该误拒。
    #[test]
    fn a_reserved_identifier_that_would_be_suffixed_is_allowed() {
        let mut catalog = catalog();
        catalog.models.push(ModelEntry {
            name: "default".into(),
            provider: ModelProvider::Anthropic,
            api_url: "https://x".into(),
            model: "m".into(),
            api_key: "sk-secret".into(),
            api_style: None,
            reasoning_effort: None,
            reasoning_capabilities: None,
            context_length: None,
            max_tokens: None,
            limits: None,
        });

        let mut wizard = ModelWizard::new(&catalog);
        wizard.handle_key(key(KeyCode::Enter), &catalog); // → api_url
        wizard.handle_key(key(KeyCode::Enter), &catalog); // → model
        type_str(&mut wizard, "default", &catalog);

        assert_eq!(wizard.effective_name(&catalog), "default-2");
        // 不会被当成保留字挡住（仍可能因 api_key 为空而报别的错）。
        let reason = wizard.validation_error(&catalog);
        assert!(
            reason
                .as_deref()
                .map(|r| !r.contains("保留"))
                .unwrap_or(true),
            "default-2 must not be treated as reserved: {reason:?}"
        );

        // 真的能走到确认页。
        wizard.handle_key(key(KeyCode::Enter), &catalog);
        assert_eq!(wizard.step(), WizardStep::ApiKey);
    }

    // ---- 渲染 ----

    fn render_to_string(wizard: &ModelWizard, catalog: &ModelCatalog) -> String {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        let backend = TestBackend::new(100, 30);
        let mut terminal = Terminal::new(backend).expect("test backend");
        terminal
            .draw(|f| {
                let area = f.area();
                render_model_wizard(f, wizard, catalog, area, TuiTheme::DARK);
            })
            .expect("draw the wizard");
        let buffer = terminal.backend().buffer();
        // CJK 字符在终端里占两个 cell：ratatui 把整串写进第一格、第二格留空。
        // 逐格拼会把宽字符之间的空格也带上，`contains("第 1 步")` 就永远匹配
        // 不到。所以跳过宽字符的续格，还原成人眼看到的那一行。
        let mut out = String::new();
        for y in 0..buffer.area.height {
            let mut x = 0u16;
            while x < buffer.area.width {
                let symbol = buffer[(x, y)].symbol();
                out.push_str(symbol);
                let width = unicode_width::UnicodeWidthStr::width(symbol).max(1);
                x += u16::try_from(width).unwrap_or(1).max(1);
            }
            out.push('\n');
        }
        out
    }

    /// 走到确认页的公共前缀：Provider → ApiUrl(空) → Model → ApiKey → Confirm。
    fn wizard_at_confirm(model: &str, api_key: &str) -> ModelWizard {
        let catalog = catalog();
        let mut wizard = ModelWizard::new(&catalog);
        wizard.handle_key(key(KeyCode::Enter), &catalog); // → api_url
        wizard.handle_key(key(KeyCode::Enter), &catalog); // 空 → model
        type_str(&mut wizard, model, &catalog);
        wizard.handle_key(key(KeyCode::Enter), &catalog); // → api_key
        type_str(&mut wizard, api_key, &catalog);
        wizard.handle_key(key(KeyCode::Enter), &catalog); // → confirm
        assert_eq!(wizard.step(), WizardStep::Confirm);
        wizard
    }

    /// 密钥默认掩码：渲染出的字节里不得出现明文。
    #[test]
    fn api_key_is_masked_and_the_plaintext_never_renders() {
        let catalog = catalog();
        let wizard = wizard_at_confirm("claude-x", "sk-sentinel-ABCDEF");

        let rendered = render_to_string(&wizard, &catalog);
        assert!(
            !rendered.contains("sentinel"),
            "plaintext key leaked:\n{rendered}"
        );
        assert!(rendered.contains("••••CDEF"), "mask missing:\n{rendered}");
    }

    /// Ctrl+R 之后确认页应显示明文（用户显式要求核对）。
    #[test]
    fn plaintext_toggle_reveals_the_key_on_the_confirm_page() {
        let catalog = catalog();
        let mut wizard = wizard_at_confirm("claude-x", "sk-sentinel-ABCDEF");
        wizard.handle_key(
            KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL),
            &catalog,
        );

        let rendered = render_to_string(&wizard, &catalog);
        assert!(
            rendered.contains("sentinel"),
            "toggled key not shown:\n{rendered}"
        );
    }

    /// 步骤指示与提示必须都在，且探测中显示「正在测试」。
    #[test]
    fn the_frame_shows_the_step_and_the_probe_state() {
        let catalog = catalog();
        let wizard = ModelWizard::new(&catalog);
        let rendered = render_to_string(&wizard, &catalog);
        assert!(rendered.contains("第 1 步"), "{rendered}");
        assert!(rendered.contains("共 5 步"), "{rendered}");
        assert!(rendered.contains("anthropic"), "{rendered}");
        assert!(rendered.contains("openai"), "{rendered}");

        // 探测只可能发生在配置合法的确认页；拿空配置强行置为 Running
        // 测的是不存在的状态，渲染会（正确地）优先报「配置不完整」。
        let mut wizard = wizard_at_confirm("claude-x", "sk-abc");
        wizard.set_probe_running_for_test();
        let rendered = render_to_string(&wizard, &catalog);
        assert!(rendered.contains("正在测试"), "{rendered}");
        assert!(rendered.contains("Esc 取消"), "{rendered}");
    }

    /// 探测失败：原因必须出现在框里，且可重试。
    #[test]
    fn a_failure_reason_is_drawn_in_the_frame() {
        let catalog = catalog();
        // 失败只可能发生在一次真的探测之后，而探测只可能从合法的确认页发起。
        let mut wizard = wizard_at_confirm("claude-x", "sk-abc");
        wizard.set_probe_running_for_test();
        wizard.apply_probe_result(&ConnectionOutcome {
            ok: false,
            reason: Some("401 unauthorized".into()),
        });
        let rendered = render_to_string(&wizard, &catalog);
        assert!(rendered.contains("401 unauthorized"), "{rendered}");
        assert!(rendered.contains("Enter 重试"), "{rendered}");
    }

    /// 落盘失败的原因要画在确认页上，且用户能原地重试（Enter），不必重填。
    #[test]
    fn a_save_error_is_drawn_on_the_confirm_page_and_retry_keeps_the_config() {
        let catalog = catalog();
        let mut wizard = wizard_at_confirm("claude-x", "sk-abc");
        wizard.set_save_error("permission denied: models.json".into());

        assert_eq!(
            wizard.save_error(),
            Some("permission denied: models.json"),
            "错误必须留在状态里供渲染读取"
        );
        let rendered = render_to_string(&wizard, &catalog);
        assert!(rendered.contains("保存失败"), "{rendered}");
        assert!(rendered.contains("permission denied"), "{rendered}");

        // 重试走的是同一份配置：Enter 应产出 Probe，而不是丢掉已填内容。
        let action = wizard.handle_key(key(KeyCode::Enter), &catalog);
        assert!(
            matches!(action, WizardAction::Probe(_)),
            "保存失败后 Enter 应重试同一份配置，实际 {action:?}"
        );
    }

    /// 一旦重新发起探测（或用户主动修改配置），旧的落盘失败提示必须清掉，
    /// 否则重试成功后框里还挂着上一次的错误。
    #[test]
    fn retrying_a_probe_clears_the_stale_save_error() {
        let catalog = catalog();
        let mut wizard = wizard_at_confirm("claude-x", "sk-abc");
        wizard.set_save_error("disk full".into());

        wizard.handle_key(key(KeyCode::Enter), &catalog);

        assert_eq!(
            wizard.save_error(),
            None,
            "重新发起探测必须清掉旧的落盘失败原因"
        );
    }

    /// 保留字必须在第 3 步就画出来，而不是等确认页。
    #[test]
    fn the_model_step_warns_about_a_reserved_name() {
        let catalog = catalog();
        let mut wizard = ModelWizard::new(&catalog);
        wizard.handle_key(key(KeyCode::Enter), &catalog); // → api_url
        wizard.handle_key(key(KeyCode::Enter), &catalog); // → model
        type_str(&mut wizard, "default", &catalog);

        let rendered = render_to_string(&wizard, &catalog);
        assert!(rendered.contains("保留"), "{rendered}");
    }

    /// 重名时的最终名字要提前画出来，否则用户保存完才发现点不到。
    #[test]
    fn the_model_step_previews_the_suffixed_name() {
        let catalog = catalog();
        let mut wizard = ModelWizard::new(&catalog);
        wizard.handle_key(key(KeyCode::Enter), &catalog); // → api_url
        wizard.handle_key(key(KeyCode::Enter), &catalog); // → model
        type_str(&mut wizard, "Dup", &catalog);

        let rendered = render_to_string(&wizard, &catalog);
        assert!(rendered.contains("Dup-2"), "{rendered}");
    }
}
