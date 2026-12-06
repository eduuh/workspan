//! `workspan learnings` — captured learnings + human review decisions.
use crate::*;

/// `workspan learnings` — render the windowed, filtered, grouped fleet-learning inspection view (#322).
pub(crate) fn emit_learnings(
    cfg: &Config,
    filter: &bn_core::learnings::Filter,
    min: Option<usize>,
    as_json: bool,
) {
    let mut view = bn_core::learnings::collect(cfg, &today(), filter);
    if let Some(min) = min {
        view.groups.retain(|g| g.entries.len() >= min);
    }
    if as_json {
        let data = serde_json::to_value(&view).unwrap_or(serde_json::Value::Null);
        println!("{}", Envelope::success("learnings", data).to_json());
    } else {
        print!("{}", bn_core::learnings::render(&view));
    }
}

/// `workspan learnings promote|dismiss <key|substring>` — record a human review decision, or report an
/// unresolvable/ambiguous query (listing the candidates so the overseer can rerun with a key).
pub(crate) fn emit_learnings_review(
    cfg: &Config,
    query: &str,
    state: bn_core::learnings::Review,
    note: Option<&str>,
    as_json: bool,
) {
    use bn_core::learnings::ReviewError;
    if query.trim().is_empty() {
        fail("workspan learnings: a learning key or text substring is required");
    }
    match bn_core::learnings::review(cfg, &today(), query, state, note) {
        Ok(entry) => {
            if as_json {
                let data = serde_json::to_value(&entry).unwrap_or(serde_json::Value::Null);
                println!("{}", Envelope::success("learnings", data).to_json());
            } else {
                println!("{} {}  {}", state.label(), entry.key, entry.text);
            }
        }
        Err(ReviewError::NotFound) => {
            if as_json {
                println!(
                    "{}",
                    Envelope::failure(
                        "learnings",
                        "not_found",
                        format!("no learning matched {query:?}")
                    )
                    .to_json()
                );
                std::process::exit(1);
            }
            fail(&format!("workspan learnings: no learning matched {query:?}"));
        }
        Err(ReviewError::Ambiguous(cands)) => {
            if as_json {
                let keys: Vec<&str> = cands.iter().map(|e| e.key.as_str()).collect();
                println!(
                    "{}",
                    Envelope::failure(
                        "learnings",
                        "ambiguous",
                        format!(
                            "{query:?} matched {} learnings: {}",
                            cands.len(),
                            keys.join(", ")
                        )
                    )
                    .to_json()
                );
                std::process::exit(1);
            }
            eprintln!(
                "workspan learnings: {query:?} matched {} learnings — rerun with one of these keys:",
                cands.len()
            );
            for e in &cands {
                eprintln!("  {}  {}", e.key, e.text);
            }
            std::process::exit(1);
        }
        Err(ReviewError::Write(e)) => {
            fail(&format!("workspan learnings: could not record decision: {e}"))
        }
    }
}

/// `--since` as days: a bare number, or `<n>d` / `<n>w`.
pub(crate) fn parse_days(s: &str) -> Result<i64, String> {
    let s = s.trim();
    let (num, mult) = match s.chars().last() {
        Some('d') => (&s[..s.len() - 1], 1),
        Some('w') => (&s[..s.len() - 1], 7),
        _ => (s, 1),
    };
    match num.parse::<i64>() {
        Ok(n) if n > 0 => Ok(n * mult),
        _ => Err(format!("'{s}': expected days, like 28, 14d or 4w")),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn since_accepts_days_and_weeks() {
        use super::parse_days;
        assert_eq!(parse_days("28"), Ok(28));
        assert_eq!(parse_days("14d"), Ok(14));
        assert_eq!(parse_days("4w"), Ok(28));
        for bad in ["", "w", "0", "-3", "4m", "x"] {
            assert!(parse_days(bad).is_err(), "{bad}");
        }
    }
}
