//! `workspan forge doctor <id>` — why this machine would or would not claim one Forge task, and
//! whether a task waiting on its PR can complete. The checks are the sweep's own claim filters
//! ([`super::sweep::candidates`]) spelled out one by one, so the answer cannot drift from what the
//! sweep actually does. What forge-task's "Never claimed" troubleshooting list walked by hand.

use super::sweep::{claimer, free_lanes, open_row};
use crate::*;
use bn_core::forge_app::client::BnTaskRow;
use bn_core::forge_app::store::ForgeTaskStore;

#[derive(Debug, serde::Serialize)]
pub(crate) struct Check {
    pub name: &'static str,
    pub ok: bool,
    pub detail: String,
}

fn check(name: &'static str, ok: bool, detail: impl Into<String>) -> Check {
    Check { name, ok, detail: detail.into() }
}

/// The claim checks for `row`, in the sweep's order, then the completion checks when it has a PR.
pub(crate) fn explain(
    row: &BnTaskRow,
    resolve: impl Fn(&str) -> Option<String>,
    allowed: impl Fn(&str) -> bool,
    free: usize,
    me: &str,
) -> Vec<Check> {
    let mut out = vec![
        check("open", open_row(row), format!("status {}, completed {}", row.status, row.is_completed)),
        check(
            "assigned to an agent",
            row.assignees.iter().any(|a| a.is_agent),
            "assign it to the Agents member",
        ),
        check(
            "not started",
            row.started_at.is_none(),
            row.started_at.as_deref().map_or("no start date".into(), |s| format!("started {s}: a start date blocks claiming")),
        ),
    ];
    let slug = row
        .agent_meta
        .get("repo")
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .or_else(|| row.goal_repo_url.as_deref().and_then(bn_core::forge_app::repo_slug));
    out.push(check(
        "has a repo",
        slug.is_some(),
        slug.clone().unwrap_or_else(|| "give the goal a repository URL or the task repo: meta".into()),
    ));
    if let Some(slug) = slug {
        let local = resolve(&slug);
        out.push(check(
            "cloned here",
            local.is_some(),
            local.clone().map_or(format!("workspan wt clone <url of {slug}>"), |l| format!("as {l}")),
        ));
        let ok = allowed(&slug) || local.as_deref().is_some_and(&allowed);
        out.push(check("allowed by [machine] repos", ok, slug));
    }
    out.push(check("a free claim lane", free > 0, format!("{free} free under --max")));
    if let Some(pr) = row.agent_meta.get("pr") {
        out.push(check("pr: is a full URL", pr.starts_with("https://"), pr.clone()));
        let holder = row.agent_meta.get("claimer").map(String::as_str).unwrap_or("");
        out.push(check(
            "claimed by this machine",
            holder.is_empty() || holder == me,
            if holder.is_empty() { "unclaimed".into() } else { holder.to_string() },
        ));
    }
    out
}

pub(crate) fn run(cfg: &Config, id: &str, max: usize, json: bool) -> i32 {
    let store = ForgeTaskStore::from_config(cfg);
    let rows = match store.api().map_err(|e| e.to_string()).and_then(|api| api.list_bn_tasks(Some(0)).map_err(|e| e.to_string())) {
        Ok(rows) => rows,
        Err(e) => {
            let msg = format!("could not list Forge tasks — {e} (try `workspan forge status`)");
            if json {
                println!("{}", Envelope::failure("forge doctor", "forge_unreachable", &msg).to_json());
            } else {
                eprintln!("workspan forge doctor: {msg}");
            }
            return 1;
        }
    };
    let Some(row) = rows.iter().find(|r| r.id == id) else {
        let msg = format!("no task {id} in Forge's agent task list");
        if json {
            println!("{}", Envelope::failure("forge doctor", "not_found", &msg).to_json());
        } else {
            eprintln!("workspan forge doctor: {msg}");
        }
        return 1;
    };
    let me = claimer();
    let resolve = |slug: &str| {
        crate::wt::resolve_bare_by_name(cfg, Some(slug)).ok().flatten().map(|(local, _)| local)
    };
    let checks = explain(row, resolve, |r| cfg.repo_allowed_here(r), free_lanes(&rows, &me, max), &me);
    let ok = checks.iter().all(|c| c.ok);
    if json {
        let data = serde_json::json!({ "id": id, "title": row.title, "ok": ok, "checks": checks });
        println!("{}", Envelope::success("forge doctor", data).to_json());
    } else {
        println!("{id} {}", row.title);
        for c in &checks {
            println!("  {}  {} — {}", if c.ok { "ok  " } else { "FAIL" }, c.name, c.detail);
        }
    }
    i32::from(!ok)
}

#[cfg(test)]
mod tests {
    use super::*;
    use bn_core::forge_app::client::Assignee;

    fn claimable() -> BnTaskRow {
        let mut row = BnTaskRow {
            id: "a1".into(),
            status: "Active".into(),
            assignees: vec![Assignee { is_agent: true, ..Default::default() }],
            ..Default::default()
        };
        row.agent_meta.insert("repo".into(), "workspan".into());
        row
    }

    fn failing(checks: &[Check]) -> Vec<&'static str> {
        checks.iter().filter(|c| !c.ok).map(|c| c.name).collect()
    }

    #[test]
    fn a_claimable_task_passes_every_check() {
        let c = explain(&claimable(), |s| Some(s.to_string()), |_| true, 1, "bn@me");
        assert!(failing(&c).is_empty(), "{:?}", failing(&c));
    }

    #[test]
    fn each_blocker_is_named() {
        let mut row = claimable();
        row.started_at = Some("2026-12-01".into());
        row.assignees.clear();
        let c = explain(&row, |_| None, |_| false, 0, "bn@me");
        assert_eq!(
            failing(&c),
            ["assigned to an agent", "not started", "cloned here", "allowed by [machine] repos", "a free claim lane"]
        );
    }

    #[test]
    fn a_pr_task_checks_url_and_claimer() {
        let mut row = claimable();
        row.agent_meta.insert("pr".into(), "#12".into());
        row.agent_meta.insert("claimer".into(), "bn@other".into());
        let c = explain(&row, |s| Some(s.to_string()), |_| true, 1, "bn@me");
        assert_eq!(failing(&c), ["pr: is a full URL", "claimed by this machine"]);
    }
}
