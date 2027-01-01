//! Is anybody working in this slot? — the process-level half of pool occupancy.
//!
//! Occupancy is what stops `workspan dispatch` from switching a branch into a checkout somebody is
//! already working in, so it is the one pool signal that must never guess *idle*. This module
//! exists because it used to.
//!
//! The old `any_proc_in` read `/proc` and was compiled out entirely off Linux:
//!
//! ```text
//! #[cfg(not(target_os = "linux"))]
//! fn any_proc_in(_slot: &Path) -> bool { false }
//! ```
//!
//! On macOS that is not "best-effort", it is a constant `false` — the process signal was simply
//! absent, leaving occupancy resting entirely on tmux window identity. When a slot's identity
//! drifted (a window renamed, a branch switched under it), the ledger called the slot idle,
//! `reclaim_leaked_leases` handed it back, and the next dispatch switched a new branch into a
//! checkout with a live agent in it. The agent's worktree moved under its feet and it exited —
//! cleanly, printing `Resume this session with: …`, which is why it read as a crash rather than as
//! a reclaim.
//!
//! Two rules follow, and both are the point of this module:
//!
//! **Every platform gets a real answer.** [`crate::reap::process_cwds`] already reads `/proc` on
//! Linux and shells out to one `lsof -d cwd` pass elsewhere, and its parser is unit-tested. Pool
//! occupancy asks that, rather than keeping a second, weaker copy that silently degrades.
//!
//! **Unknown is not empty.** "I could not look" and "nobody is there" must be different answers,
//! because only one of them is safe to act on. An unreadable process table reports *occupied*: the
//! cost of being wrong is a slot that stays leased until someone runs `wt pool return --force`,
//! against the cost of killing a running agent and losing its session.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How long a captured process-cwd table stays usable.
///
/// A sweep asks about every slot in turn, and off Linux each miss would otherwise be its own
/// `lsof` pass — ten slots, ten full scans of the process table. One capture serves the whole
/// pass. It is a TTL and not a `OnceLock` because a workspan process can be long-lived: a table
/// cached for its lifetime would answer for a fleet that has since turned over completely, and a
/// stale table is exactly the wrong thing to decide occupancy from.
const PROC_CWD_TTL: Duration = Duration::from_secs(2);

/// A captured process-cwd table: every `(pid, cwd)` on the machine, shared between the callers
/// that read it within one [`PROC_CWD_TTL`] window.
type CwdTable = Arc<Vec<(i32, PathBuf)>>;

/// The last captured table and when it was taken. `None` until the first capture.
static PROC_CWDS: Mutex<Option<(Instant, CwdTable)>> = Mutex::new(None);

/// Every running process's cwd, captured at most once per [`PROC_CWD_TTL`].
///
/// `None` when the table could not be read. A live machine always has at least this process in it,
/// so an *empty* result never means "nothing is running" — it means the probe failed (no `lsof` on
/// PATH, an unreadable `/proc`) and the caller must not read it as an idle slot.
fn process_cwds_cached() -> Option<CwdTable> {
    // A poisoned lock is not a reason to answer "idle": fall through to a fresh, uncached capture.
    if let Ok(cache) = PROC_CWDS.lock() {
        if let Some((at, rows)) = cache.as_ref() {
            if at.elapsed() < PROC_CWD_TTL {
                return Some(Arc::clone(rows));
            }
        }
    }
    let rows = crate::reap::process_cwds();
    if rows.is_empty() {
        return None;
    }
    let rows = Arc::new(rows);
    if let Ok(mut cache) = PROC_CWDS.lock() {
        *cache = Some((Instant::now(), Arc::clone(&rows)));
    }
    Some(rows)
}

/// The pids whose cwd is inside `slot`. `None` is an unreadable process table.
fn pids_in(cwds: Option<&[(i32, PathBuf)]>, slot: &Path) -> Option<Vec<i32>> {
    let rows = cwds?;
    Some(
        rows.iter()
            .filter(|(_, cwd)| cwd.starts_with(slot))
            .map(|(pid, _)| *pid)
            .collect(),
    )
}

/// Whether a process is a build daemon the checkout started rather than somebody working in it.
///
/// A tenant is reachable: an agent runs under a tmux pane and a person runs under a shell, so
/// either way there is a controlling terminal and a parent that is not init. A build daemon
/// double-forks and outlives whatever started it, landing on `ppid == 1` with no tty.
///
/// Deliberately a shape rather than a list of names. `nx`, `tsserver`, `vite`, `esbuild`,
/// `watchman` and the next one all share this shape, and a name list would be stale the week after
/// it was written.
fn is_detached_daemon(ppid: i32, tty: &str) -> bool {
    let detached = ppid <= 1;
    let no_terminal = matches!(tty.trim(), "" | "?" | "??" | "-");
    detached && no_terminal
}

/// `(pid, ppid, tty, command)` for each pid, or `None` when the lookup failed.
///
/// One `ps` for the handful of pids found in a slot, not a second full table scan. Empty output
/// for a non-empty request is a failure, not an answer: every pid came from a table captured
/// moments ago, so at least one should still resolve.
fn process_kinds(pids: &[i32]) -> Option<Vec<(i32, i32, String, String)>> {
    if pids.is_empty() {
        return Some(Vec::new());
    }
    let list = pids
        .iter()
        .map(i32::to_string)
        .collect::<Vec<_>>()
        .join(",");
    let out = std::process::Command::new("ps")
        .args(["-o", "pid=,ppid=,tty=,command=", "-p", &list])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let mut rows = parse_ps_kinds(&String::from_utf8_lossy(&out.stdout));
    for (_, ppid, _, _) in &mut rows {
        if is_init(*ppid) {
            *ppid = 1;
        }
    }
    if rows.is_empty() {
        None
    } else {
        Some(rows)
    }
}

/// Whether orphans land on `pid`: init, or the `systemd --user` that adopts them in a login session.
fn is_init(pid: i32) -> bool {
    pid <= 1
        || std::fs::read_to_string(format!("/proc/{pid}/comm"))
            .is_ok_and(|comm| comm.trim() == "systemd")
}

/// Parses `ps -o pid=,ppid=,tty=,command=` output. Split out so the fail-closed rule is tested.
fn parse_ps_kinds(text: &str) -> Vec<(i32, i32, String, String)> {
    text.lines()
        .filter_map(|line| {
            let mut f = line.split_whitespace();
            let pid = f.next()?.parse().ok()?;
            let ppid = f.next()?.parse().ok()?;
            // A missing tty column means no controlling terminal.
            let tty = f.next().unwrap_or("").to_string();
            let command = f.collect::<Vec<_>>().join(" ");
            Some((pid, ppid, tty, command))
        })
        .collect()
}

/// The command of the first tenant among `pids`: anything that is not a build daemon or workspan's
/// own poller. An agent is always a tenant, even one orphaned into a daemon's shape when the app
/// that started it died. `agents_only` skips everything else, for a forced return.
fn tenant_among(
    pids: &[i32],
    kinds: &[(i32, i32, String, String)],
    agents_only: bool,
) -> Option<String> {
    // A pid that exited between the two probes resolves to nothing. Treat it as gone rather than as
    // a tenant: the slot it vanished from is genuinely free of it.
    kinds
        .iter()
        .filter(|(pid, ..)| pids.contains(pid))
        .find(|(_, ppid, tty, command)| {
            !is_bn_tmux_git(command)
                && (is_agent(command) || (!agents_only && !is_detached_daemon(*ppid, tty)))
        })
        .map(|(pid, _, _, command)| {
            let name = command.split_whitespace().next().unwrap_or("process");
            format!("{} (pid {pid})", name.rsplit('/').next().unwrap_or(name))
        })
}

/// Whether a command line is a coding agent, tmux-hosted or not (T3 Code runs them with neither a
/// pane nor a terminal).
fn is_agent(command: &str) -> bool {
    crate::reap::is_harness_command(command).is_some()
        || command.split_whitespace().take(2).any(|tok| {
            matches!(
                tok.rsplit('/').next(),
                Some("codex" | "opencode" | "cursor-agent" | "gemini")
            )
        })
}

/// Whether the process is workspan's own tmux-git poller.
fn is_bn_tmux_git(command: &str) -> bool {
    let mut parts = command.split_whitespace();
    match (parts.next(), parts.next()) {
        (Some(bin), Some("tmux-git")) => bin
            .rsplit('/')
            .next()
            .is_some_and(|base| base.ends_with("bn") || base == "workspan" || base == "ws"),
        _ => false,
    }
}

/// Whether anybody is working inside `slot`.
///
/// Answers on every platform, and reports *occupied* when the process table cannot be read.
///
/// Build daemons do not count. An Nx daemon (and every other watcher the build starts) detaches
/// and keeps its cwd in the slot long after the agent that spawned it is gone, so counting it
/// pinned the lease permanently: `wt pool return-unused` reported "someone is in it" forever and
/// no sweep could ever free the slot. Four wira360 slots were held that way by daemons running for
/// hours with no window and no agent.
pub fn any_proc_in(slot: &Path) -> bool {
    tenant(
        process_cwds_cached().as_deref().map(Vec::as_slice),
        slot,
        false,
    )
    .is_some()
}

/// Who is working inside `slot`, read from a fresh process table because the caller is about to
/// reset the checkout. With `agents_only`, just a live coding agent: what even `--force` refuses.
pub(super) fn tenant_in(slot: &Path, agents_only: bool) -> Option<String> {
    let rows = crate::reap::process_cwds();
    tenant(
        (!rows.is_empty()).then_some(rows.as_slice()),
        slot,
        agents_only,
    )
}

/// Drop the cached process table, so a decision to hand a slot out sees an agent that just started.
pub(super) fn refresh() {
    if let Ok(mut cache) = PROC_CWDS.lock() {
        *cache = None;
    }
}

/// Give processes that were just told to stop a moment to leave `slot`.
pub(super) fn wait_until_empty(slot: &Path) {
    for _ in 0..15 {
        if tenant_in(slot, false).is_none() {
            return;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn tenant(rows: Option<&[(i32, PathBuf)]>, slot: &Path, agents_only: bool) -> Option<String> {
    // "Could not look" reads as occupied, except to `--force`, which is the way out of it.
    let unknown = || (!agents_only).then(|| "process (the process table is unreadable)".into());
    let Some(mut pids) = pids_in(rows, slot) else {
        return unknown();
    };
    // This very command, run from inside the slot, is not a tenant.
    pids.retain(|pid| *pid != std::process::id() as i32);
    match process_kinds(&pids) {
        Some(kinds) => tenant_among(&pids, &kinds, agents_only),
        // `ps` fails outright when every pid asked about has exited.
        None if pids.iter().all(|pid| !super::pid_alive(*pid as u32)) => None,
        None => unknown(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(paths: &[&str]) -> Vec<(i32, PathBuf)> {
        paths
            .iter()
            .enumerate()
            .map(|(i, p)| (i as i32 + 1, PathBuf::from(p)))
            .collect()
    }

    #[test]
    fn is_detached_daemon_cases() {
        for (label, ppid, tty, expected) in [
            // The Nx daemon this fix exists for: ppid 1, no controlling terminal.
            ("ppid 1, tty ??", 1, "??", true),
            ("ppid 1, tty ?", 1, "?", true),
            ("ppid 1, tty -", 1, "-", true),
            ("ppid 1, no tty", 1, "", true),
            // An agent under a tmux pane, or a person in a shell.
            ("ppid 1 on a terminal", 1, "ttys004", false),
            ("parented, no tty", 4242, "??", false),
            ("parented on a terminal", 4242, "ttys004", false),
        ] {
            assert_eq!(is_detached_daemon(ppid, tty), expected, "{label}");
        }
    }

    #[test]
    fn tenant_among_cases() {
        let one = |ppid: i32, tty: &str, command: &str| {
            [(10, ppid, tty.to_string(), command.to_string())]
        };
        for (label, kinds, tenant, forced) in [
            ("a build daemon", one(1, "?", "nx"), false, false),
            ("a shell", one(900, "pts/4", "zsh"), true, false),
            // T3 Code's agents have no pane and no terminal.
            ("a T3 agent", one(900, "?", "/opt/t3/claude -p"), true, true),
            ("a T3 codex", one(900, "?", "codex app-server"), true, true),
            ("an orphaned agent", one(1, "?", "claude"), true, true),
            (
                "workspan's poller",
                one(900, "pts/4", "workspan tmux-git /w/repo/_pool/2"),
                false,
                false,
            ),
        ] {
            assert_eq!(
                tenant_among(&[10], &kinds, false).is_some(),
                tenant,
                "{label}"
            );
            assert_eq!(
                tenant_among(&[10], &kinds, true).is_some(),
                forced,
                "{label}, forced"
            );
        }
        assert_eq!(tenant_among(&[10], &[], false), None, "exited since");
    }

    #[test]
    fn ps_rows_without_a_tty_column_parse_as_no_terminal() {
        let rows = parse_ps_kinds(
            "  123     1 ?? bn tmux-git /tmp\n  456   123 ttys004 nx\n  789     1  nx\n",
        );
        assert_eq!(rows.len(), 3);
        assert_eq!(
            rows[0],
            (123, 1, "??".to_string(), "bn tmux-git /tmp".to_string())
        );
        assert_eq!(rows[1], (456, 123, "ttys004".to_string(), "nx".to_string()));
        assert_eq!(rows[2], (789, 1, "nx".to_string(), String::new()));
    }

    #[test]
    fn pids_in_keeps_the_unreadable_table_distinct_from_an_empty_slot() {
        let table = rows(&["/w/repo/_pool/7", "/elsewhere"]);
        assert_eq!(
            pids_in(Some(&table), Path::new("/w/repo/_pool/7")),
            Some(vec![1])
        );
        assert_eq!(
            pids_in(Some(&table), Path::new("/w/repo/_pool/9")),
            Some(vec![])
        );
        assert_eq!(pids_in(None, Path::new("/w/repo/_pool/7")), None);
    }

    #[test]
    fn unreadable_process_table_reads_as_occupied() {
        // The regression this module exists for: "could not look" must never answer "idle", or the
        // pool leases a slot with a live agent in it and dispatch kills the agent.
        assert!(tenant(None, Path::new("/w/repo/_pool/7"), false).is_some());
    }

    #[test]
    fn pids_in_matches_whole_path_components() {
        let table = rows(&["/w/repo/_pool/70", "/w/repo/_pool/7/crates/src"]);
        assert_eq!(
            pids_in(Some(&table), Path::new("/w/repo/_pool/7")),
            Some(vec![2])
        );
    }
}

/// Test-only occupancy: `Some(..)` replaces the tmux/registry oracle wholesale, so slot occupancy
/// is exercisable without a tmux server.
#[cfg(test)]
pub(super) fn test_occupants(slot: &Path) -> Option<Vec<crate::agent_lease::Occupant>> {
    TEST_OCCUPANTS.with(|cell| {
        cell.borrow()
            .as_ref()
            .map(|by_slot| by_slot.get(slot).cloned().unwrap_or_default())
    })
}

#[cfg(test)]
thread_local! {
    pub(super) static TEST_OCCUPANTS: std::cell::RefCell<Option<std::collections::BTreeMap<PathBuf, Vec<crate::agent_lease::Occupant>>>> =
        const { std::cell::RefCell::new(None) };
}
