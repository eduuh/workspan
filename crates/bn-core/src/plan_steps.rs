//! The `## Steps` checklist of a plan file: which step is next, and ticking one off. What the
//! build-from-plan workflow used to do by reading the file and editing a checkbox by hand.

use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Step {
    /// 1-based position among the checkbox steps.
    pub n: usize,
    pub text: String,
    pub done: bool,
    #[serde(skip)]
    line: usize,
}

/// `- [ ] x`, `* [x] x` or `1. [ ] x` → (done, text).
fn checkbox(line: &str) -> Option<(bool, &str)> {
    let t = line.trim_start();
    let rest = t
        .strip_prefix("- ")
        .or_else(|| t.strip_prefix("* "))
        .or_else(|| {
            let digits = t.find(|c: char| !c.is_ascii_digit())?;
            (digits > 0).then(|| t[digits..].strip_prefix(". "))?
        })?;
    let (done, text) = if let Some(r) = rest.strip_prefix("[ ] ") {
        (false, r)
    } else {
        (
            true,
            rest.strip_prefix("[x] ")
                .or_else(|| rest.strip_prefix("[X] "))?,
        )
    };
    Some((done, text.trim()))
}

/// The checkbox items under `## Steps`, up to the next `## ` heading.
pub fn steps(body: &str) -> Vec<Step> {
    let mut in_steps = false;
    let mut out = Vec::new();
    for (i, line) in body.lines().enumerate() {
        if let Some(h) = line.strip_prefix("## ") {
            in_steps = h.trim().eq_ignore_ascii_case("steps");
            continue;
        }
        if in_steps {
            if let Some((done, text)) = checkbox(line) {
                out.push(Step {
                    n: out.len() + 1,
                    text: text.to_string(),
                    done,
                    line: i,
                });
            }
        }
    }
    out
}

/// Tick step `n`. Already ticked is a no-op; `None` when there is no such step.
pub fn check(body: &str, n: usize) -> Option<String> {
    let step = steps(body).into_iter().find(|s| s.n == n)?;
    let mut lines: Vec<String> = body.lines().map(str::to_string).collect();
    if !step.done {
        lines[step.line] = lines[step.line].replacen("[ ]", "[x]", 1);
    }
    let mut out = lines.join("\n");
    if body.ends_with('\n') {
        out.push('\n');
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLAN: &str = "# Plan\n\n## Done When\n- [ ] tests pass\n\n## Steps\n- [x] read code\n1. [ ] write test\n- plain note\n* [ ] implement\n\n## Risks\n- [ ] not a step\n";

    #[test]
    fn only_checkboxes_under_steps_count() {
        let s = steps(PLAN);
        let texts: Vec<_> = s.iter().map(|s| (s.n, s.text.as_str(), s.done)).collect();
        assert_eq!(
            texts,
            vec![
                (1, "read code", true),
                (2, "write test", false),
                (3, "implement", false)
            ]
        );
    }

    #[test]
    fn check_ticks_exactly_that_step_and_keeps_the_rest() {
        let after = check(PLAN, 3).unwrap();
        assert!(after.contains("* [x] implement"));
        assert!(after.contains("1. [ ] write test"));
        assert!(after.contains("- [ ] not a step"));
        assert!(after.ends_with('\n'));
        assert_eq!(check(&after, 3).unwrap(), after);
        assert!(check(PLAN, 9).is_none());
    }
}
