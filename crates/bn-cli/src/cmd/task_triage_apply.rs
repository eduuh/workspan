//! `workspan task triage --apply <id>:in:<A|B|C>:<why> | <id>:out:<why> ...` — record the triage
//! agent's decisions: stamp `day:` and `priority:` on each kept task and append one
//! `<id>: in|out, <why>` line per decision to the day's triage note. An id outside today's ranked
//! shortlist is refused: missing work is a ranking problem to raise, not one to fix by hand.
use crate::*;

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Decision {
    pub id: String,
    pub priority: Option<String>,
    pub why: String,
}

pub(crate) fn parse_decision(s: &str) -> Result<Decision, String> {
    let bad = || format!("'{s}': expected <id>:in:<A|B|C>:<why> or <id>:out:<why>");
    let (id, rest) = s.split_once(':').ok_or_else(bad)?;
    let (verdict, rest) = rest.split_once(':').ok_or_else(bad)?;
    let (priority, why) = match verdict {
        "in" => {
            let (p, why) = rest.split_once(':').ok_or_else(bad)?;
            let p = p.trim().to_ascii_uppercase();
            if !["A", "B", "C"].contains(&p.as_str()) {
                return Err(bad());
            }
            (Some(p), why)
        }
        "out" => (None, rest),
        _ => return Err(bad()),
    };
    let why = why.trim();
    if id.trim().is_empty() || why.is_empty() {
        return Err(bad());
    }
    Ok(Decision {
        id: id.trim().to_string(),
        priority,
        why: why.to_string(),
    })
}

pub(crate) fn note_line(d: &Decision) -> String {
    let verdict = if d.priority.is_some() { "in" } else { "out" };
    format!("{}: {verdict}, {}", d.id, d.why)
}

pub(crate) fn emit_triage_apply(cfg: &Config, day: Option<&str>, raw: &[String], as_json: bool) {
    if !crate::cmd::task_workflow::triage_allowed_here(cfg) {
        fail("workspan task triage --apply: this machine is not the staff home; triage rewrites the shared store");
    }
    let day = day.map(str::to_string).unwrap_or_else(today);
    let decisions: Vec<Decision> = raw
        .iter()
        .map(|s| parse_decision(s))
        .collect::<Result<_, _>>()
        .unwrap_or_else(|e| fail(&format!("workspan task triage --apply: {e}")));

    let store = crate::cmd::task::task_store(cfg);
    let _lock = store.lock();
    let mut file = store
        .load()
        .unwrap_or_else(|e| fail(&format!("workspan task: {e}")));
    let shortlist: Vec<String> = {
        let open: Vec<&bn_core::todo::Task> = file
            .tasks()
            .filter(|t| t.is_open(&day) && !bn_core::task_owner::is_machine(t))
            .collect();
        bn_core::task_priority::rank(&open, &day)
            .iter()
            .take(bn_core::task_priority::TRIAGE_WINDOW)
            .filter_map(|t| t.id().map(str::to_string))
            .collect()
    };
    let outside: Vec<&str> = decisions
        .iter()
        .filter(|d| !shortlist.contains(&d.id))
        .map(|d| d.id.as_str())
        .collect();
    if !outside.is_empty() {
        fail(&format!(
            "workspan task triage --apply: not on today's shortlist: {} — raise it as a ranking problem instead",
            outside.join(", ")
        ));
    }
    for d in &decisions {
        if let Some(p) = &d.priority {
            let edits = crate::cmd::task_set::parse_edits(&[format!("day:{day}"), format!("priority:{p}")])
                .unwrap_or_else(|e| fail(&e));
            if let Some(task) = file.task_mut(&d.id) {
                crate::cmd::task_set::apply(task, &edits);
            }
        }
    }
    store
        .save(&file)
        .unwrap_or_else(|e| fail(&format!("workspan task: {e}")));

    let lines: Vec<String> = decisions.iter().map(note_line).collect();
    let note = cfg.triage_file(&day);
    crate::cmd::task_workflow::append_triage_note(
        &note,
        &day,
        &bn_core::util::clock_hm(bn_core::util::now_epoch_secs()),
        &lines.join("\n"),
    )
    .unwrap_or_else(|e| fail(&format!("workspan task triage: could not write {}: {e}", note.display())));

    if as_json {
        let data = serde_json::json!({ "day": day, "decisions": lines, "note_file": note.display().to_string() });
        println!("{}", Envelope::success("task_triage", data).to_json());
    } else {
        for l in &lines {
            println!("{l}");
        }
        println!("Triage note: {}", note.display());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn in_and_out_decisions_parse() {
        let d = parse_decision("t12:in:b:finishes the wip PR").unwrap();
        assert_eq!((d.id.as_str(), d.priority.as_deref()), ("t12", Some("B")));
        assert_eq!(note_line(&d), "t12: in, finishes the wip PR");
        let d = parse_decision("t3:out:blocked on review: waiting").unwrap();
        assert_eq!(d.priority, None);
        assert_eq!(note_line(&d), "t3: out, blocked on review: waiting");
    }

    #[test]
    fn malformed_decisions_are_refused() {
        for s in ["t1", "t1:in:A", "t1:in:Z:why", "t1:maybe:why", ":out:why", "t1:out: "] {
            assert!(parse_decision(s).is_err(), "{s}");
        }
    }
}
