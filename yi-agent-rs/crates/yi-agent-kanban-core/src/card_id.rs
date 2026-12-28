//! 由一对 spec/plan 路径派生卡片 id。
//!
//! 规则必须与宿主侧（TUI 与 app-server）**逐字一致**：同一对文件在两端必须
//! 派生出同一个 id，否则「桌面上看到的卡」与「CLI 入队的卡」会是两张。
//! 因此这里刻意抄写同一套 slug 规则，并由一致性测试锁住。

/// 路径/分支名 → 文件名友好的 slug：只留 ASCII 字母数字，其余折叠为一个 `-`。
pub fn slug(text: &str) -> String {
    let mut out = String::new();
    let mut last_dash = false;
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash {
            out.push('-');
            last_dash = true;
        }
    }
    out.trim_matches('-').to_string()
}

/// 合并卡 id：`merge-<slug(source)>-into-<slug(base)>`。
pub fn merge_card_id_for(source: &str, base: &str) -> String {
    let source = slug(source);
    let base = slug(base);
    let source = if source.is_empty() { "source" } else { &source };
    let base = if base.is_empty() { "base" } else { &base };
    format!("merge-{source}-into-{base}")
}

/// 由一对路径派生卡片 id：两个文件 stem 各自 slug 化后拼接。
pub fn card_id_for(spec: &str, plan: &str) -> String {
    let stem = |path: &str| {
        std::path::Path::new(path)
            .file_stem()
            .map(|stem| stem.to_string_lossy().to_string())
            .unwrap_or_default()
    };
    let id = format!("{}-{}", slug(&stem(spec)), slug(&stem(plan)));
    if id == "-" || id.is_empty() {
        "card".to_string()
    } else {
        id
    }
}

#[cfg(test)]
mod tests {
    use super::{card_id_for, merge_card_id_for};

    /// slug 规则：只留 ASCII 字母数字、折叠为 `-`、去首尾 `-`；非法输入回落到 `card`。
    #[test]
    fn slug_rules_derive_the_same_id_on_both_ends() {
        let cases: &[(&str, &str, &str, &str)] = &[
            (
                "derives_the_id_from_both_file_stems",
                "docs/a.spec.md",
                "docs/a.plan.md",
                "a-spec-a-plan",
            ),
            (
                "slugs_punctuation_and_case",
                "My Spec.md",
                "My Plan.md",
                "my-spec-my-plan",
            ),
            (
                "stripes_directories_and_extension",
                "/tmp/x/2026-10-01-foo.md",
                "/tmp/y/2026-10-01-foo-plan.md",
                "2026-10-01-foo-2026-10-01-foo-plan",
            ),
            (
                "falls_back_to_card_when_nothing_usable_remains",
                "",
                "",
                "card",
            ),
        ];
        for (name, spec, plan, expected) in cases {
            assert_eq!(
                card_id_for(spec, plan),
                *expected,
                "case `{name}`: card_id_for({spec:?}, {plan:?})"
            );
        }

        let merge_cases: &[(&str, &str, &str, &str)] = &[
            (
                "merge_id_from_source_and_base",
                "kanban/card-1",
                "main",
                "merge-kanban-card-1-into-main",
            ),
            (
                "merge_id_slugs_case_and_punctuation",
                "Feature/X",
                "release-2",
                "merge-feature-x-into-release-2",
            ),
        ];
        for (name, source, base, expected) in merge_cases {
            assert_eq!(
                merge_card_id_for(source, base),
                *expected,
                "case `{name}`: merge_card_id_for({source:?}, {base:?})"
            );
        }
    }

    /// 与宿主共享的样例。`yi-agent-app-server` 的
    /// `derive_card_id_matches_the_tui_rule` 断言的是同一对输入与同一结果；
    /// 若哪天宿主规则变了而这里没跟上，这条会先炸。
    #[test]
    fn matches_the_host_rule_for_the_shared_sample() {
        assert_eq!(
            card_id_for("docs/a-feature.spec.md", "docs/a-feature.plan.md"),
            "a-feature-spec-a-feature-plan"
        );
    }
}
