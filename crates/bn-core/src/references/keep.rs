//! Regenerate a reference note while keeping a user-owned section verbatim — mine-review-standards'
//! "never touch `## My additions`" as code instead of a promise.

/// `(start, end)` line range of the `## <heading>` section: the heading line up to the next `# ` or
/// `## ` heading, or the end. Heading match ignores case and surrounding space.
fn span(lines: &[&str], heading: &str) -> Option<(usize, usize)> {
    let want = heading.trim().to_lowercase();
    let start = lines.iter().position(|l| {
        l.strip_prefix("## ")
            .is_some_and(|h| h.trim().to_lowercase() == want)
    })?;
    let end = lines[start + 1..]
        .iter()
        .position(|l| l.starts_with("## ") || l.starts_with("# "))
        .map_or(lines.len(), |i| start + 1 + i);
    Some((start, end))
}

/// `new` with each `keep` section taken verbatim from `old` (an empty heading when `old` has none),
/// replacing whatever `new` put under that heading, and placed at the end.
pub fn replace_keeping(old: &str, new: &str, keep: &[String]) -> String {
    let old_lines: Vec<&str> = old.lines().collect();
    let mut out: Vec<&str> = new.lines().collect();
    let mut tail: Vec<String> = Vec::new();
    for heading in keep {
        if let Some((s, e)) = span(&out, heading) {
            out.drain(s..e);
        }
        match span(&old_lines, heading) {
            Some((s, e)) => tail.push(old_lines[s..e].join("\n").trim_end().to_string()),
            None => tail.push(format!("## {}", heading.trim())),
        }
    }
    let mut body = out.join("\n").trim_end().to_string();
    for section in tail {
        body.push_str("\n\n");
        body.push_str(&section);
    }
    body.push('\n');
    body
}

#[cfg(test)]
mod tests {
    use super::*;

    const OLD: &str = "# r\n\n## What reviewers flag here\n- old\n\n## My additions\n\n- mine, **verbatim**\n### sub kept\n- x\n\n## Other\n- o\n";

    #[test]
    fn the_kept_section_survives_verbatim_and_the_rest_is_replaced() {
        let new = "# r\n\n## What reviewers flag here\n- new\n";
        let got = replace_keeping(OLD, new, &["My additions".into()]);
        assert_eq!(
            got,
            "# r\n\n## What reviewers flag here\n- new\n\n## My additions\n\n- mine, **verbatim**\n### sub kept\n- x\n"
        );
    }

    #[test]
    fn a_regenerated_copy_of_the_kept_section_is_dropped() {
        let new =
            "# r\n\n## My additions\n- agent rewrote this\n\n## What reviewers flag here\n- new\n";
        let got = replace_keeping(OLD, new, &["my additions".into()]);
        assert!(!got.contains("agent rewrote this"));
        assert!(got.contains("- mine, **verbatim**"));
    }

    #[test]
    fn a_missing_section_becomes_an_empty_heading() {
        let got = replace_keeping("", "# r\n\n## A\n- a\n", &["My additions".into()]);
        assert_eq!(got, "# r\n\n## A\n- a\n\n## My additions\n");
    }
}
