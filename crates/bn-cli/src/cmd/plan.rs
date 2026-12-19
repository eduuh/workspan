use crate::*;

pub(crate) fn emit_plan(cfg: &Config, action: Option<PlanCmd>, as_json: bool) {
    let ctx = match &action {
        Some(PlanCmd::HtmlV1 { repo, branch }) => Resolved {
            repo: repo.clone(),
            branch: branch.clone(),
        },
        _ => resolve_or_exit(cfg),
    };
    let plain_path = matches!(&action, Some(PlanCmd::Init | PlanCmd::Path { .. }));
    let result = match action.unwrap_or(PlanCmd::Status) {
        PlanCmd::HtmlV1 { .. } => return crate::cmd::plan_view::serve(cfg, &ctx),
        PlanCmd::Init => bn_core::plan::init_active(cfg, &ctx).map(|path| {
            serde_json::json!({
                "path": path.display().to_string(),
                "relative": bn_core::plan::ACTIVE_PLAN_REL,
            })
        }),
        PlanCmd::Path { active: _, agent } => {
            let path = if let Some(session_id) = agent {
                bn_core::plan::init_agent(cfg, &ctx, &session_id)
            } else {
                bn_core::plan::init_active(cfg, &ctx)
            };
            path.map(|path| {
                serde_json::json!({
                    "path": path.display().to_string(),
                    "relative": cfg.artifact_relative_path(&ctx, &path),
                })
            })
        }
        PlanCmd::Open => bn_core::plan::init_active(cfg, &ctx).and_then(|path| {
            let editor = std::env::var("EDITOR").unwrap_or_else(|_| "nvim".to_string());
            let status = std::process::Command::new(&editor).arg(&path).status()?;
            if !status.success() {
                return Err(bn_core::plan::PlanError::Io(std::io::Error::other(
                    format!("{editor} exited with {status}"),
                )));
            }
            Ok(serde_json::json!({ "path": path.display().to_string(), "opened": true }))
        }),
        PlanCmd::View { host, port } => {
            crate::cmd::plan_view::run(cfg, &ctx, host.as_deref(), port)
        }
        cmd @ (PlanCmd::Next | PlanCmd::Check { .. }) => {
            return emit_steps(cfg, &ctx, Some(cmd), as_json)
        }
        PlanCmd::Status => bn_core::plan::status(cfg, &ctx).map(|status| serde_json::json!(status)),
        PlanCmd::Promote { draft } => {
            let draft = if draft.contains('/') || draft.ends_with(".md") {
                draft
            } else {
                let path = cfg.agent_plan_file(&ctx, &draft);
                cfg.artifact_relative_path(&ctx, &path)
                    .unwrap_or_else(|| format!("plans/agents/{draft}.md"))
            };
            bn_core::plan::promote(cfg, &ctx, &draft).map(|path| {
                serde_json::json!({
                    "path": path.display().to_string(),
                    "source": draft,
                    "relative": bn_core::plan::ACTIVE_PLAN_REL,
                })
            })
        }
    };
    match result {
        Ok(data) => {
            if as_json {
                println!("{}", Envelope::success("plan", data).to_json());
            } else if plain_path {
                println!("{}", data["path"].as_str().unwrap_or_default());
            } else {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&data).unwrap_or_default()
                );
            }
        }
        Err(error) => fail_json(as_json, "plan", "plan-error", &error.to_string()),
    }
}

/// `plan next` / `plan check <n>` over the active plan's `## Steps` checklist.
fn emit_steps(cfg: &Config, ctx: &Resolved, action: Option<PlanCmd>, as_json: bool) {
    let path = cfg.active_plan_file(ctx);
    let body = match std::fs::read_to_string(&path) {
        Ok(b) => b,
        Err(e) => fail_json(
            as_json,
            "plan",
            "plan-error",
            &format!("{}: {e}", path.display()),
        ),
    };
    if let Some(PlanCmd::Check { n }) = action {
        let Some(updated) = bn_core::plan_steps::check(&body, n) else {
            fail_json(
                as_json,
                "plan",
                "no-step",
                &format!("no step {n} under ## Steps"),
            );
        };
        if let Err(e) = bn_core::fs::write_atomic(&path, updated.as_bytes()) {
            fail_json(as_json, "plan", "plan-error", &e.to_string());
        }
        return emit_next(&updated, as_json);
    }
    emit_next(&body, as_json);
}

fn emit_next(body: &str, as_json: bool) {
    let steps = bn_core::plan_steps::steps(body);
    let total = steps.len();
    let next = steps.into_iter().find(|s| !s.done);
    if as_json {
        let data = serde_json::json!({ "next": next, "total": total, "done": next.is_none() });
        println!("{}", Envelope::success("plan", data).to_json());
    } else {
        match next {
            Some(s) => println!("{}/{total} {}", s.n, s.text),
            None => println!("done ({total} steps)"),
        }
    }
}
