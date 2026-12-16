use crate::protocol::InlineLink;

pub fn is_allowed_link_url(url: &str) -> bool {
    let trimmed = url.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    if let Some(rest) = lower
        .strip_prefix("https://")
        .or_else(|| lower.strip_prefix("http://"))
    {
        !rest.is_empty()
    } else {
        false
    }
}

pub fn sanitize_links(text: &str, links: &[InlineLink]) -> Vec<InlineLink> {
    let mut candidates: Vec<InlineLink> = links
        .iter()
        .filter_map(|link| {
            let url = link.url.trim();
            if link.start >= link.end
                || link.end > text.len()
                || !text.is_char_boundary(link.start)
                || !text.is_char_boundary(link.end)
                || !is_allowed_link_url(url)
            {
                return None;
            }
            Some(InlineLink {
                start: link.start,
                end: link.end,
                url: url.to_string(),
            })
        })
        .collect();
    candidates.sort_by_key(|l| (l.start, l.end));
    let mut out: Vec<InlineLink> = Vec::with_capacity(candidates.len());
    let mut prev_end = 0usize;
    for link in candidates {
        if link.start < prev_end {
            continue;
        }
        prev_end = link.end;
        out.push(link);
    }
    out
}

fn escape_md_label(label: &str) -> String {
    let mut out = String::with_capacity(label.len());
    for ch in label.chars() {
        if matches!(ch, '\\' | '[' | ']') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

fn escape_md_url(url: &str) -> String {
    url.replace(')', "%29")
}

pub fn rewrite_links_for_prompt(text: &str, links: &[InlineLink]) -> String {
    let clean = sanitize_links(text, links);
    if clean.is_empty() {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len() + clean.len() * 32);
    let mut cursor = 0usize;
    for link in &clean {
        out.push_str(&text[cursor..link.start]);
        out.push('[');
        out.push_str(&escape_md_label(&text[link.start..link.end]));
        out.push_str("](");
        out.push_str(&escape_md_url(&link.url));
        out.push(')');
        cursor = link.end;
    }
    out.push_str(&text[cursor..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::InlineLink;

    #[test]
    fn sanitize_keeps_valid_utf8_links_and_drops_invalid_ones() {
        let text = "参考 @接口文档 和 @设计稿 😀";
        let api_start = text.find("@接口文档").unwrap();
        let api_end = api_start + "@接口文档".len();
        let design_start = text.find("@设计稿").unwrap();
        let design_end = design_start + "@设计稿".len();

        let raw = vec![
            InlineLink {
                start: api_start,
                end: api_end,
                url: "https://example.com/api".into(),
            },
            // 非 char boundary
            InlineLink {
                start: api_start + 1,
                end: api_end,
                url: "https://bad.example".into(),
            },
            // 危险协议
            InlineLink {
                start: design_start,
                end: design_end,
                url: "javascript:alert(1)".into(),
            },
            // 合法第二条
            InlineLink {
                start: design_start,
                end: design_end,
                url: "http://example.com/design".into(),
            },
            // 越界
            InlineLink {
                start: 0,
                end: 999,
                url: "https://oob.example".into(),
            },
        ];
        let clean = sanitize_links(text, &raw);
        assert_eq!(clean.len(), 2);
        assert_eq!(clean[0].url, "https://example.com/api");
        assert_eq!(clean[1].url, "http://example.com/design");
    }

    #[test]
    fn rewrite_links_handles_duplicate_labels_and_markdown_escaping() {
        let text = "对比 @文档[1] 和 @文档[1]";
        let first = text.find("@文档[1]").unwrap();
        let len = "@文档[1]".len();
        let second = text.rfind("@文档[1]").unwrap();
        let links = vec![
            InlineLink {
                start: first,
                end: first + len,
                url: "https://a.example/x(1)".into(),
            },
            InlineLink {
                start: second,
                end: second + len,
                url: "https://b.example/y".into(),
            },
        ];
        let out = rewrite_links_for_prompt(text, &links);
        assert_eq!(
            out,
            r"对比 [@文档\[1\]](https://a.example/x(1%29) 和 [@文档\[1\]](https://b.example/y)"
        );
    }
}
