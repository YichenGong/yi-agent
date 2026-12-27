use std::path::Path;

use serde::Deserialize;

use crate::model::{SkillError, SkillMetadata, SkillScope, SkillSource, is_valid_skill_name};

#[derive(Debug, Deserialize)]
struct Frontmatter {
    name: String,
    description: String,
}

const MAX_DESCRIPTION_LEN: usize = 1024;

/// Parse a SKILL.md file's content into a SkillMetadata.
///
/// Format: YAML frontmatter delimited by `---\n...\n---\n`, followed by markdown body.
/// The `scope` and `path` are passed in by the caller (discovery).
pub fn parse_skill_md(
    content: &str,
    path: &Path,
    scope: SkillScope,
    source: &SkillSource,
) -> Result<SkillMetadata, SkillError> {
    let (frontmatter_text, body) = split_frontmatter(content).ok_or_else(|| {
        SkillError::ParseError(path.to_path_buf(), "missing YAML frontmatter".to_string())
    })?;

    let fm: Frontmatter = serde_yaml::from_str(frontmatter_text)
        .map_err(|e| SkillError::ParseError(path.to_path_buf(), e.to_string()))?;

    if !is_valid_skill_name(&fm.name) {
        return Err(SkillError::InvalidName(fm.name));
    }

    let description = truncate_description(&fm.description);

    Ok(SkillMetadata {
        name: fm.name,
        description,
        path: path.to_path_buf(),
        scope,
        body: body.to_string(),
        source: source.clone(),
    })
}

/// Split content into (frontmatter_text, body_text).
/// Returns None if no valid frontmatter delimiters found.
///
/// Notepad / PowerShell 保存的 SKILL.md 常带 UTF-8 BOM 与 CRLF：先剥 BOM，
/// 再接受 LF 或 CRLF 的定界符。返回的切片仍借用原始内容，正文里的原始换行
/// （CRLF）保持不变。
pub(crate) fn split_frontmatter(content: &str) -> Option<(&str, &str)> {
    let content = content.strip_prefix('\u{FEFF}').unwrap_or(content);
    let rest = content
        .strip_prefix("---\n")
        .or_else(|| content.strip_prefix("---\r\n"))?;
    // 结束定界符：单独一行的 `---`，LF 与 CRLF 两种写法都接受，取最先出现的。
    let (end, delim_len) = match (rest.find("\n---\n"), rest.find("\r\n---\r\n")) {
        (Some(lf), Some(crlf)) if crlf < lf => (crlf, "\r\n---\r\n".len()),
        (Some(lf), _) => (lf, "\n---\n".len()),
        (None, Some(crlf)) => (crlf, "\r\n---\r\n".len()),
        (None, None) => return None,
    };
    let frontmatter = &rest[..end];
    let body = &rest[end + delim_len..];
    Some((frontmatter, body))
}

fn truncate_description(desc: &str) -> String {
    if desc.len() <= MAX_DESCRIPTION_LEN {
        desc.to_string()
    } else {
        // truncate on char boundary, reserving 3 bytes for the "..." suffix
        let mut end = MAX_DESCRIPTION_LEN - 3;
        while end > 0 && !desc.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}...", &desc[..end])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn parse(content: &str, scope: SkillScope) -> Result<SkillMetadata, SkillError> {
        parse_skill_md(
            content,
            &PathBuf::from("/test/SKILL.md"),
            scope,
            &crate::model::SkillSource::Local,
        )
    }

    #[test]
    fn parses_valid_skill() {
        let content = "---\nname: skill-creator\ndescription: A skill.\n---\n# Body\n\nHello";
        let m = parse(content, SkillScope::User).unwrap();
        assert_eq!(m.name, "skill-creator");
        assert_eq!(m.description, "A skill.");
        assert_eq!(m.body, "# Body\n\nHello");
        assert_eq!(m.scope, SkillScope::User);
    }

    #[test]
    fn missing_frontmatter_errors() {
        let content = "# No frontmatter here";
        assert!(matches!(
            parse(content, SkillScope::User),
            Err(SkillError::ParseError(_, _))
        ));
    }

    #[test]
    fn missing_name_field_errors() {
        let content = "---\ndescription: A skill.\n---\nbody";
        let err = parse(content, SkillScope::User).unwrap_err();
        assert!(matches!(err, SkillError::ParseError(_, _)));
    }

    #[test]
    fn missing_description_field_errors() {
        let content = "---\nname: foo\n---\nbody";
        let err = parse(content, SkillScope::User).unwrap_err();
        assert!(matches!(err, SkillError::ParseError(_, _)));
    }

    #[test]
    fn invalid_name_errors() {
        let content = "---\nname: Foo_Bar\ndescription: x\n---\nbody";
        assert!(matches!(
            parse(content, SkillScope::User),
            Err(SkillError::InvalidName(_))
        ));
    }

    #[test]
    fn long_description_truncated() {
        let long = "a".repeat(2000);
        let content = format!("---\nname: foo\ndescription: {long}\n---\nbody");
        let m = parse(&content, SkillScope::User).unwrap();
        assert!(m.description.len() <= MAX_DESCRIPTION_LEN);
        assert!(m.description.ends_with("..."));
    }

    #[test]
    fn empty_body_ok() {
        let content = "---\nname: foo\ndescription: x\n---\n";
        let m = parse(content, SkillScope::User).unwrap();
        assert_eq!(m.body, "");
    }

    #[test]
    fn yaml_syntax_error() {
        let content = "---\nname: foo\ndescription: [unclosed\n---\nbody";
        assert!(matches!(
            parse(content, SkillScope::User),
            Err(SkillError::ParseError(_, _))
        ));
    }

    /// Notepad / PowerShell 保存的 SKILL.md:UTF-8 BOM + CRLF。
    /// 目前 `strip_prefix("---\n")` 直接失败,整个 skill 被判成「缺 frontmatter」。
    #[test]
    fn parses_bom_and_crlf_frontmatter() {
        let content = "\u{FEFF}---\r\nname: demo\r\ndescription: Win skill.\r\n---\r\nbody";
        let m =
            parse(content, SkillScope::User).expect("BOM + CRLF frontmatter must parse like LF");
        assert_eq!(m.name, "demo");
        assert_eq!(m.description, "Win skill.");
        assert_eq!(m.body, "body");
    }

    #[test]
    fn parses_crlf_frontmatter_without_bom() {
        let content = "---\r\nname: demo\r\ndescription: x\r\n---\r\nline1\r\nline2";
        let m = parse(content, SkillScope::User).expect("CRLF-only frontmatter must parse");
        assert_eq!(m.name, "demo");
        assert_eq!(m.body, "line1\r\nline2");
    }

    #[test]
    fn bom_only_content_without_frontmatter_still_errors() {
        let content = "\u{FEFF}# No frontmatter";
        assert!(matches!(
            parse(content, SkillScope::User),
            Err(SkillError::ParseError(_, _))
        ));
    }
}
