//! `workspan wt` — git worktree manager for the bare+worktree layout. A Rust port of the `wt`
//! zsh script (`~/.bin/wt`). Bare repos live at `<root>/bare/<repo>.git`, worktrees at
//! `<root>/worktree/<repo>/<branch>`. `<root>` is `$WT_ROOT` if set (so the `wtw` wrapper can
//! point this same logic at the Windows filesystem), else bn's configured worktree root.
//!
//! Interactive selection (no branch/worktree given) shells out to `fzf`, matching the oracle.
//! `cleanup` additionally closes the branch note and kills the worktree's tmux window(s) — the
//! latter improved over the zsh version: it runs even when invoked from outside tmux, and matches
//! windows by name (== the sanitized branch) as well as by pane cwd.
//!
//! Decomposed from the former single-file wt.rs into concern-focused submodules (issue #351):
//! `common` (shared foundation), `remote`, `add`, `review`, `window`, `list`, `merge`,
//! `cleanup` — each moved verbatim and glob-re-exported here so `wt::<symbol>` paths (and the
//! test module below) resolve unchanged. The mechanics (worktrees, windows, the pool) live in the `bn-wt` crate and are
//! re-exported here; this module keeps the commands that drive verify, proof and agents
//! (`gate`, `merge`, `review`) and the dispatch.

use crate::proc::{tmux, tmux_ok, tmux_run};
use bn_core::resolver::{self, Config};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

pub(crate) use bn_wt::wt::*;

mod base_check;
pub(crate) mod noreply;
mod stow_check;
mod gate;
mod sweep;
pub(crate) mod merge;
mod review;
mod workspace_mesh;

pub(crate) use gate::*;
pub(crate) use merge::*;
pub(crate) use review::*;

/// Entry point from main.rs. Exits the process with a non-zero code on failure (CLI semantics).
pub fn run(cfg: &Config, action: WtCmd, json: bool) {
    // `run_code` is also the native cron entry point, which has no `--json` to honour; the one
    // read-only verb that has a machine form is split out here rather than threaded through it.
    // The machine forms below never prompt: they answer with one JSON envelope or a named error.
    // A workspace with a repo on another machine goes through the mesh layer; the rest stay here.
    let action = match action {
        WtCmd::Workspace { action } if workspace_mesh::handles(&action) => {
            let result = workspace_mesh::dispatch(cfg, action);
            if json {
                json_exit("wt-workspace", result);
            }
            match result {
                Ok(v) => {
                    println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
                    std::process::exit(0)
                }
                Err((_, msg)) => crate::fail(&msg),
            }
        }
        other => other,
    };
    let action = match (json, action) {
        (true, WtCmd::List) => std::process::exit(i32::from(!cmd_list_json(cfg))),
        (true, WtCmd::Clone { url, name }) => {
            json_exit("wt-clone", clone_json(cfg, &url, name.as_deref()))
        }
        (
            true,
            WtCmd::Pool {
                action:
                    PoolCmd::Get {
                        branch,
                        repo,
                        holder,
                        base,
                        cold,
                        ..
                    },
            },
        ) => {
            let result = match (repo, branch) {
                (Some(repo), Some(branch)) => crate::wt_pool::get_json::get_worktree(
                    cfg,
                    &repo,
                    &branch,
                    base.as_deref(),
                    holder,
                    cold,
                ),
                _ => Err((
                    "invalid",
                    "wt pool get --json needs both <branch> and --repo".to_string(),
                )),
            };
            json_exit("wt-pool-get", result)
        }
        (
            true,
            WtCmd::Pool {
                action:
                    PoolCmd::Return {
                        target,
                        force,
                        when_idle,
                    },
            },
        ) => json_exit(
            "wt-pool-return",
            crate::wt_pool::workspace::return_json(cfg, target, force, when_idle),
        ),
        (
            true,
            WtCmd::Pool {
                action: PoolCmd::Freshness { repo },
            },
        ) => json_exit(
            "wt-pool-freshness",
            bn_wt::wt_pool_refresh::freshness_json(cfg, repo.as_deref()),
        ),
        (
            true,
            WtCmd::Pool {
                action: PoolCmd::Warm { repo, .. },
            },
        ) => json_exit(
            "wt-pool-warm",
            crate::wt_pool::start_warm(cfg, repo.as_deref()),
        ),
        (true, WtCmd::Workspace { action }) => json_exit(
            "wt-workspace",
            crate::wt_pool::workspace::dispatch(cfg, action),
        ),
        (json, WtCmd::BaseCheck { update }) => std::process::exit(base_check::run(update, json)),
        (_, WtCmd::Noreply { args }) => std::process::exit(noreply::run(args)),
        (json, WtCmd::StowCheck) => std::process::exit(stow_check::run(json)),
        (_, action) => action,
    };
    std::process::exit(run_code(cfg, action));
}

/// Print a machine result as its envelope and exit. A failure also goes to stderr, where a caller
/// that only relays stderr (the orchestrator MCP) will find it.
fn json_exit(tag: &str, result: Result<serde_json::Value, (&'static str, String)>) -> ! {
    match result {
        Ok(data) => {
            crate::json_ok(tag, data);
            std::process::exit(0)
        }
        Err((code, msg)) => {
            eprintln!("{msg}");
            crate::fail_json(true, tag, code, &msg)
        }
    }
}

/// Run a `wt` action and return its exit code (0 ok, 1 failure) without exiting — so callers like
/// the native cron job registry can run e.g. `cleanup --all` in-process and still record the
/// outcome. The top-level CLI wraps this in `run`/`std::process::exit`.
pub fn run_code(cfg: &Config, action: WtCmd) -> i32 {
    let ok = match action {
        WtCmd::Clone { url, name } => cmd_clone(cfg, &url, name.as_deref()),
        WtCmd::CloneAll { here } => cmd_clone_all(cfg, here),
        WtCmd::Add {
            branch,
            new_branch,
            base,
            no_tmux,
        } => cmd_add(cfg, branch, new_branch, base, no_tmux),
        WtCmd::Open {
            branch,
            new,
            no_tmux,
        } => cmd_open(cfg, branch, new, no_tmux),
        WtCmd::List => cmd_list(cfg),
        WtCmd::Remove { worktree, force } => cmd_remove(cfg, worktree, force),
        WtCmd::Go { worktree } => cmd_go(cfg, worktree),
        WtCmd::Fetch => cmd_fetch(cfg),
        WtCmd::Remote {
            target,
            all,
            no_tmux,
        } => cmd_remote(cfg, target, all, no_tmux),
        WtCmd::Prune => cmd_prune(cfg),
        WtCmd::Close {
            check,
            pane,
            path,
            confirmed,
            reclaim,
        } => cmd_close(cfg, check, pane, path, confirmed, reclaim),
        WtCmd::Cleanup {
            all,
            all_repos,
            force,
            worktree,
        } => cmd_cleanup(cfg, all, all_repos, force, worktree),
        WtCmd::Reap {
            all,
            all_repos,
            yes,
        } => cmd_reap(cfg, all, all_repos, yes),
        WtCmd::Merge {
            merge,
            rebase,
            no_delete_branch,
            admin,
            no_gate,
            all,
            all_repos,
            no_auto_rebase,
            no_ci_gate,
            ci_wait,
        } => {
            let flags = MergeFlags {
                merge,
                rebase,
                no_delete_branch,
                admin,
                no_auto_rebase,
                no_gate,
                ci: CiGate {
                    enabled: !no_ci_gate,
                    wait: Duration::from_secs(ci_wait),
                },
            };
            if all_repos {
                cmd_merge_all_repos(cfg, flags)
            } else if all {
                cmd_merge_all(cfg, flags)
            } else {
                cmd_merge(cfg, flags)
            }
        }
        WtCmd::Status { all, pr } => cmd_status(cfg, all, pr),
        WtCmd::BaseCheck { update } => return base_check::run(update, false),
        WtCmd::Noreply { args } => return noreply::run(args),
        WtCmd::StowCheck => return stow_check::run(false),
        WtCmd::Sweep { apply, windows } => sweep::cmd_sweep(cfg, apply, windows),
        WtCmd::Pool { action } => crate::wt_pool::run(cfg, action),
        WtCmd::Workspace { action } => crate::wt_pool::workspace::run(cfg, action),
    };
    if ok {
        0
    } else {
        1
    }
}

