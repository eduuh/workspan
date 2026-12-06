//! `workspan task enhance <id> --check` — the SMART gate's verdict for one task, as an exit code:
//! what task-enhance used to confirm by re-reading a dry-run packet.
use crate::*;

pub(crate) fn emit_check(cfg: &Config, id: &str, as_json: bool) {
    let file = crate::cmd::task::task_store(cfg)
        .load()
        .unwrap_or_else(|e| fail(&format!("workspan task: {e}")));
    let task = file
        .tasks()
        .find(|t| t.id() == Some(id))
        .cloned()
        .unwrap_or_else(|| fail(&format!("workspan task enhance: no task {id}")));
    let known = bn_core::issues::known_repos(cfg).into_iter().collect();
    let doc = bn_core::task_doc::read(cfg, &task);
    let verdict = bn_core::smart::check(&task, doc.as_ref(), &known, &today());
    if as_json {
        let gaps: Vec<serde_json::Value> = verdict
            .gaps
            .iter()
            .map(|g| serde_json::json!({ "code": g.code, "message": g.message, "fix": g.suggested_fix, "human_only": g.human_only }))
            .collect();
        let data = serde_json::json!({ "id": id, "ok": verdict.ok, "gaps": gaps });
        println!("{}", Envelope::success("task_enhance", data).to_json());
    } else if verdict.ok {
        println!("{id}: pass");
    } else {
        for g in &verdict.gaps {
            let who = if g.human_only { " (needs a person)" } else { "" };
            println!("{id}: {} — {}{who}", g.code, g.message);
        }
    }
    std::process::exit(i32::from(!verdict.ok));
}
