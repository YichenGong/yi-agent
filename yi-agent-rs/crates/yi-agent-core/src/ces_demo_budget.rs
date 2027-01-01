//! CES Demo runtime soft-budget countdown reminders.
//!
//! Pure helper: given the internal turn counter and the number of `view_image`
//! verification rounds already spent, decide whether the model should be told to
//! wrap up. The returned text is an ephemeral outbound-only reminder — it is
//! never persisted to the session.

/// Maximum number of `view_image` verification rounds for one CES Demo task.
pub(crate) const CES_DEMO_MAX_VISUAL_QA_ROUNDS: u32 = 4;
/// Internal turn at which the soft-budget countdown starts.
pub(crate) const CES_DEMO_TURN_WARN_START: u32 = 18;
/// Internal turn at which the model must wrap up immediately.
pub(crate) const CES_DEMO_TURN_WRAP_UP: u32 = 22;
/// Internal turn the soft budget counts down towards.
pub(crate) const CES_DEMO_TURN_SOFT_TARGET: u32 = 25;

/// Prefix shared by every reminder so the model reads it as a system notice
/// rather than user content.
const NOTICE_PREFIX: &str = "[System budget notice]";

/// Build an optional ephemeral wrap-up / countdown reminder for CES Demo mode.
/// Returns `None` when both turn count and visual QA rounds are below warning
/// thresholds.
pub(crate) fn build_soft_budget_reminder(turn: u32, visual_qa_rounds: u32) -> Option<String> {
    let visual = visual_qa_component(visual_qa_rounds);
    let turn_component = turn_component(turn);
    if visual.is_none() && turn_component.is_none() {
        return None;
    }
    let parts: Vec<String> = [visual, turn_component].into_iter().flatten().collect();
    Some(format!("{NOTICE_PREFIX} {}", parts.join(" ")))
}

/// Visual verification half: warn with one round left, then declare exhaustion.
fn visual_qa_component(visual_qa_rounds: u32) -> Option<String> {
    if visual_qa_rounds >= CES_DEMO_MAX_VISUAL_QA_ROUNDS {
        return Some(format!(
            "Visual verification budget exhausted ({max}/{max} rounds used). Do not capture \
             more screenshots or start further visual polish; finalize and deliver your \
             verified result now.",
            max = CES_DEMO_MAX_VISUAL_QA_ROUNDS
        ));
    }
    if visual_qa_rounds + 1 == CES_DEMO_MAX_VISUAL_QA_ROUNDS {
        return Some(format!(
            "Visual verification budget: {visual_qa_rounds}/{max} rounds used (1 round \
             remaining). Fix only glaring defects, verify once, then deliver.",
            max = CES_DEMO_MAX_VISUAL_QA_ROUNDS
        ));
    }
    None
}

/// Turn half: count down inside the warn window, then demand an immediate wrap-up.
fn turn_component(turn: u32) -> Option<String> {
    if turn >= CES_DEMO_TURN_WRAP_UP {
        return Some(format!(
            "Turn budget critical: turn {turn}/{target}. Wrap up immediately — run final \
             verification if needed and deliver your completed result now; do not start new \
             polish passes.",
            target = CES_DEMO_TURN_SOFT_TARGET
        ));
    }
    if turn >= CES_DEMO_TURN_WARN_START {
        let remaining = CES_DEMO_TURN_SOFT_TARGET.saturating_sub(turn);
        return Some(format!(
            "Turn budget countdown: turn {turn}/{target} ({remaining} turns left before \
             wrap-up). Prioritize final verification and delivery; avoid extra polish passes.",
            target = CES_DEMO_TURN_SOFT_TARGET
        ));
    }
    None
}

#[cfg(test)]
mod tests {
    /// Below both thresholds there is nothing to say: no reminder is produced
    /// on a fresh run (`turn = 1`) or while still comfortably inside budget.
    #[test]
    fn below_thresholds_returns_none() {
        assert_eq!(super::build_soft_budget_reminder(1, 0), None);
        assert_eq!(super::build_soft_budget_reminder(17, 2), None);
    }

    /// The third `view_image` round announces exactly one round remaining.
    #[test]
    fn third_visual_qa_round_warns_one_round_remaining() {
        let reminder = super::build_soft_budget_reminder(5, 3)
            .expect("3/4 visual QA rounds must produce a reminder");
        assert!(
            reminder.contains("3/4"),
            "reminder must report the 3/4 round count: {reminder}"
        );
        assert!(
            reminder.contains("1 round remaining"),
            "reminder must announce the single remaining round: {reminder}"
        );
        assert!(
            !reminder.contains("Turn budget"),
            "the turn component must stay silent below its own threshold: {reminder}"
        );
    }

    /// The fourth round exhausts the visual QA budget and forbids more shots.
    #[test]
    fn fourth_visual_qa_round_reports_exhaustion() {
        let reminder = super::build_soft_budget_reminder(5, 4)
            .expect("4/4 visual QA rounds must produce a reminder");
        assert!(
            reminder.contains("4/4"),
            "reminder must report the exhausted 4/4 budget: {reminder}"
        );
        assert!(
            reminder.contains("Do not capture more screenshots"),
            "reminder must forbid further screenshots: {reminder}"
        );
    }

    /// Turn 18 opens the countdown window with the remaining turn count.
    #[test]
    fn turn_18_starts_the_countdown() {
        let reminder =
            super::build_soft_budget_reminder(18, 1).expect("turn 18 must produce a reminder");
        assert!(
            reminder.contains("turn 18/25"),
            "reminder must show the turn countdown: {reminder}"
        );
        assert!(
            reminder.contains("7 turns left before wrap-up"),
            "reminder must count the turns left before wrap-up: {reminder}"
        );
        assert!(
            !reminder.contains("Visual verification budget"),
            "the visual component must stay silent below its own threshold: {reminder}"
        );
    }

    /// Turn 22 demands an immediate wrap-up instead of a countdown.
    #[test]
    fn turn_22_demands_immediate_wrap_up() {
        let reminder =
            super::build_soft_budget_reminder(22, 1).expect("turn 22 must produce a reminder");
        assert!(
            reminder.contains("Wrap up immediately"),
            "reminder must demand an immediate wrap-up: {reminder}"
        );
        assert!(
            reminder.contains("turn 22/25"),
            "reminder must show the turn count: {reminder}"
        );
    }

    /// When both signals are active they merge into one single notice.
    #[test]
    fn combined_exhaustion_and_wrap_up_is_one_concise_notice() {
        let reminder = super::build_soft_budget_reminder(24, 5)
            .expect("both signals active must produce a reminder");
        assert!(
            reminder.contains("4/4"),
            "merged notice must keep the visual QA exhaustion: {reminder}"
        );
        assert!(
            reminder.contains("Wrap up immediately"),
            "merged notice must keep the wrap-up demand: {reminder}"
        );
        assert_eq!(
            reminder.matches("[System budget notice]").count(),
            1,
            "merged notice must carry exactly one notice prefix: {reminder}"
        );
        assert!(
            !reminder.contains('\n'),
            "merged notice must stay a single concise line: {reminder}"
        );
    }
}
