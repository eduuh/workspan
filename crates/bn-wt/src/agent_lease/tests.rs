use super::*;

const NOW: i64 = 1_700_000_000;

#[test]
fn a_missing_stamp_reads_as_now_not_the_epoch() {
    for (label, raw, expected) in [
        // The regression: `#{window_created}` is not a tmux variable, so this field arrived empty
        // for every window and every agent was stamped "acquired in 1970" — which is never within
        // the starting grace, so a launching agent had none.
        ("empty", "", NOW),
        ("blank", "   ", NOW),
        ("not a number", "not-a-number", NOW),
        // A zero on disk is the old bug's own output; treat it as unknown rather than the epoch.
        ("zero", "0", NOW),
        ("a real stamp is kept", "1699999000", 1_699_999_000),
    ] {
        assert_eq!(stamped_since(raw, NOW), expected, "{label}");
    }
}

#[test]
fn an_observed_window_keeps_its_grace_when_unstamped() {
    // Nine tab-separated fields then the stamp and pane_dead: an agent window workspan marked before
    // `@bn_agent_since` was written carries no stamp at all.
    for (label, stamp, expected) in [
        ("unstamped", "", NOW),
        (
            "a stamped window reports its real age",
            "1699999000",
            1_699_999_000,
        ),
    ] {
        let row = format!(
            "@7\tbn:feat\tbn\tfeat\t/wt/bn/feat\t/wt/bn/feat\tworking\ts-1\tdispatch\t{stamp}\t0"
        );
        let observed = parse_observed_agent_windows(&row, NOW);
        assert_eq!(observed.len(), 1, "{label}");
        assert_eq!(observed[0].lease.acquired_at, expected, "{label}");
    }
    let observed = parse_observed_agent_windows(
        "@7\tbn:feat\tbn\tfeat\t/wt/bn/feat\t/wt/bn/feat\tworking\ts-1\tdispatch\t\t0",
        NOW,
    );
    assert_eq!(observed[0].created_at, NOW);
    // The point of the fix: it lands inside the starting grace, so a lease reserved moments
    // ago is authoritative until its window is observable.
    assert!(NOW - observed[0].lease.acquired_at < bn_core::agent::AGENT_LEASE_STARTING_GRACE_SECS);
}

#[test]
fn an_unstamped_harness_pane_is_not_ancient() {
    // This zero is what `adopt_occupied_slots` copied into the pool ledger as the lease's `at`,
    // producing a slot that reported an age of 20673 days.
    let row = "bn:feat\t/wt/bn/feat\tclaude\t\t0\t101";
    let panes = parse_harness_panes(row, Path::new("/wt/bn/feat"), NOW);
    assert_eq!(panes.len(), 1);
    assert_eq!(panes[0].since, NOW);
}

/// The ledger names a tenant by its branch, and `harness_panes_in` fills one in for every pane
/// it finds in a checkout. Before that, occupants here carried no branch and `label()` fell
/// back to `agent:<session>:<window>` — so a window already named `agent:bn:feat`, which is
/// exactly how a dispatched one is named, produced `agent:bn:agent:bn:feat` in the pool ledger
/// and stopped `wt pool return feat` matching it.
#[test]
fn a_named_pane_is_labelled_by_its_branch_not_its_window() {
    let row = "bn:agent:bn:feat\t/wt/bn/feat\tclaude\t\t0\t101";
    let mut panes = parse_harness_panes(row, Path::new("/wt/bn/feat"), NOW);
    assert_eq!(panes.len(), 1);

    // Unnamed — the detached-checkout case, where there is no branch to find. The fallback
    // still doubles, which is why naming them matters.
    assert_eq!(panes[0].label(), "agent:bn:agent:bn:feat");

    // Named, as `harness_panes_in` now does for any checkout that is on a branch.
    panes[0].branch = Some("feat".to_string());
    assert_eq!(panes[0].label(), "feat");
}

#[test]
fn a_version_titled_claude_pane_is_an_occupant() {
    // Claude Code's process title is its bare version, so the command column never says
    // "claude". The regression: every such pane was invisible to occupancy, and a slot with a
    // live agent typing in it was warm-reset underneath it.
    let row = "bn:feat\t/wt/bn/feat\t2.1.226\t\t0\t101";
    let panes = parse_harness_panes(row, Path::new("/wt/bn/feat"), NOW);
    assert_eq!(panes.len(), 1);
    assert_eq!(panes[0].kind, "claude");
    // Non-version commands stay invisible: a build tool or shell is not an agent.
    for cmd in ["zsh", "node", "2", "gh", "1.2.x", "..", "2..3"] {
        let row = format!("bn:feat\t/wt/bn/feat\t{cmd}\t\t0\t101");
        assert!(
            parse_harness_panes(&row, Path::new("/wt/bn/feat"), NOW).is_empty(),
            "{cmd} must not read as a harness"
        );
    }
}

#[test]
fn nvim_host() {
    let rows = parse_harness_pane_rows(
        "bn:feat\t/wt/bn/feat\tnvim\t\t0\t101",
        Path::new("/wt/bn/feat"),
        NOW,
    );
    let probe = NvimHostProbe {
        pid: 101,
        terminals: vec![NvimTerminal {
            pid: 200,
            name: "term://...:zsh".to_string(),
        }],
    };
    let proc = |pid: i32, ppid: i32, command: &str| crate::reap::Proc {
        pid,
        ppid,
        command: command.to_string(),
    };
    for (label, procs, expected) in [
        (
            "an nvim-hosted harness is an occupant",
            vec![
                proc(200, 10, "zsh"),
                proc(210, 200, "/opt/bin/copilot --resume abc"),
            ],
            Some("copilot"),
        ),
        (
            "a shell-only nvim terminal is not an occupant",
            vec![proc(200, 10, "zsh")],
            None,
        ),
        (
            "a version-titled descendant counts as claude inside nvim",
            vec![proc(200, 10, "zsh"), proc(210, 200, "2.1.226")],
            Some("claude"),
        ),
    ] {
        assert_eq!(nvim_host_harness(&probe, &procs), expected, "{label}");
        let occupant = nvim_host_occupant_from(&rows, &probe, &procs);
        assert_eq!(
            occupant.as_ref().map(|o| o.kind.as_str()),
            expected,
            "{label}"
        );
        if let Some(occupant) = occupant {
            assert_eq!(occupant.tmux_target, "bn:feat", "{label}");
            assert_eq!(occupant.since, NOW, "{label}");
        }
    }
}
