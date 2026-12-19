use crate::*;

#[cfg(unix)]
fn tmux_result<T, E: std::fmt::Display>(result: Result<T, E>) -> T {
    result.unwrap_or_else(|error| fail(&format!("tmux: {error:#}")))
}

pub(super) fn route(cfg: &Config, action: CmdShellUi, json: bool) {
    match action {
        CmdShellUi::Edit { action } => crate::edit::route(cfg, *action, json),
        CmdShellUi::TmuxStatus { path } => emit_tmux_status(cfg, path),
        CmdShellUi::TmuxTunnels => print!("{}", crate::cmd::machine::mesh::segment()),
        #[cfg(unix)]
        CmdShellUi::TmuxRuns { args } => std::process::exit(crate::cmd::user_cmd::tmux_runs(&args)),
        CmdShellUi::TmuxSelection {
            pane,
            action,
            engine,
        } => {
            if let Err(e) = tmux_tools::selection::run(&pane, &action, engine.as_deref()) {
                let message = format!("tmux-open: {e}");
                let _ =
                    crate::proc::tmux_run(&["display-message", "-l", "-t", &pane, "--", &message]);
                fail(&message);
            }
        }
        #[cfg(unix)]
        CmdShellUi::TmuxSave { periodic, quiet } => emit_tmux_save(cfg, periodic, quiet),
        #[cfg(unix)]
        CmdShellUi::TmuxRestore { startup, fallback } => {
            let resume = if fallback {
                tmux_tools::layout::recovery_ready()
            } else {
                tmux_tools::layout::restore(startup)
            };
            if tmux_result(resume) {
                crate::cmd::resume_fleet::emit_resume_fleet(
                    cfg,
                    &crate::cmd::resume_fleet::ResumeFleetOpts {
                        dry_run: false,
                        yes: true,
                        slots: Vec::new(),
                        auto: true,
                    },
                    false,
                );
            }
        }
        #[cfg(unix)]
        CmdShellUi::TmuxReplay { token } => tmux_result(tmux_tools::layout::replay(&token)),
        #[cfg(unix)]
        CmdShellUi::TmuxLog {
            action,
            pane,
            stamp,
        } => tmux_result(tmux_tools::logging::run(&pane, &action, stamp.as_deref())),
        #[cfg(unix)]
        CmdShellUi::TmuxExtract { pane } => tmux_result(tmux_tools::extract::extract(&pane)),
        #[cfg(unix)]
        CmdShellUi::TmuxHints { pane } => tmux_result(tmux_tools::extract::hints(&pane)),
        #[cfg(unix)]
        CmdShellUi::TmuxClipboard { action, pane } => {
            tmux_result(tmux_tools::clipboard::run(&action, pane.as_deref()))
        }
        #[cfg(unix)]
        CmdShellUi::TmuxBorders => tmux_result(tmux_tools::bindings::borders()),
        #[cfg(unix)]
        CmdShellUi::TmuxClose { session, client } => {
            tmux_result(tmux_tools::bindings::close(&session, &client))
        }
        #[cfg(unix)]
        CmdShellUi::TmuxAgentShell { agent } => tmux_result(tmux_agent_shell(&agent)),
        CmdShellUi::TmuxPrune { force } => emit_tmux_prune(cfg, force, json),
        CmdShellUi::TmuxSnapshotFilter { path } => emit_snapshot_filter(cfg, &path),
        CmdShellUi::TmuxGit { path, refresh } => {
            let reexec = tmux_tools::git_seg::Reexec {
                exe_stem: "workspan",
                subcommand: &["tmux-git"],
            };
            tmux_tools::git_seg::emit(path, refresh, &reexec);
        }
        CmdShellUi::TmuxAttnCount => emit_tmux_attn_count(),
        CmdShellUi::TmuxDoneBadge {
            window,
            status,
            exited,
            command,
        } => crate::cmd::tmux_done::emit(&window, status.as_deref(), exited, command),
        CmdShellUi::TmuxCockpit => emit_tmux_cockpit(cfg),
        CmdShellUi::TmuxRow { refresh_mesh } => {
            if refresh_mesh {
                crate::cmd::tmux_row::refresh_mesh()
            } else {
                crate::cmd::tmux_row::emit_tmux_row(cfg)
            }
        }
        CmdShellUi::TmuxFocus {
            action,
            mins,
            until,
        } => crate::cmd::tmux_focus::emit_tmux_focus(&action, mins, until),
        CmdShellUi::TmuxPr { path, refresh } => {
            if refresh {
                crate::cmd::tmux_pr::refresh_tmux_pr(&path)
            } else {
                crate::cmd::tmux_pr::emit_tmux_pr(&path)
            }
        }
        CmdShellUi::TmuxPeek { window, key } => crate::cmd::tmux_peek::emit_tmux_peek(window, key),
        CmdShellUi::TmuxHelp => emit_tmux_help(),
        CmdShellUi::TmuxKeys { since } => crate::cmd::tmux_keys::emit_tmux_keys(since),
        CmdShellUi::Glyphs => emit_glyphs(),
        CmdShellUi::TmuxSync => {
            let ctx = resolve_or_exit(cfg);
            sync_tmux(cfg, &ctx);
        }
        CmdShellUi::TmuxReconcile { dry_run } => emit_tmux_reconcile(cfg, dry_run),
        CmdShellUi::TmuxAgent { state } => set_tmux_agent(&state),
        CmdShellUi::Release {
            bump,
            dry_run,
            skip_verify,
        } => emit_release(cfg, bump, dry_run, skip_verify, json),
    }
}
