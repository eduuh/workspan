//! Tests for the command section — split out of `commands.rs` for the 1000-line ratchet.
use super::*;

fn kinds(rows: &str) -> Vec<&str> {
    rows.lines().filter_map(|l| l.split('|').next()).collect()
}

fn idle_slot(n: u32) -> bn_core::pool::PoolSlot {
    bn_core::pool::PoolSlot {
        n,
        leased: false,
        warm: true,
        branch: None,
        holder: None,
        age_secs: None,
        warmed_ts: None,
    }
}

fn leased_slot(n: u32) -> bn_core::pool::PoolSlot {
    bn_core::pool::PoolSlot {
        leased: true,
        branch: Some("busy".to_string()),
        holder: Some("someone".to_string()),
        ..idle_slot(n)
    }
}

fn pool_status(total: usize, slots: Vec<bn_core::pool::PoolSlot>) -> bn_core::pool::PoolStatus {
    let leased = slots.iter().filter(|s| s.leased).count();
    let warm = slots.iter().filter(|s| !s.leased && s.warm).count();
    bn_core::pool::PoolStatus {
        repo: "bn".to_string(),
        enabled: true,
        total,
        leased,
        warm,
        idle: total.saturating_sub(leased),
        last_warmed_ts: None,
        slots,
    }
}

fn payloads(rows: &str) -> Vec<&str> {
    rows.lines()
        .filter(|l| l.starts_with("cmd|"))
        .filter_map(|l| l.split('|').nth(1))
        .collect()
}

/// A flat clone has no pool, no worktrees and no PR rows — a commands header over nothing.
#[test]
fn a_non_bare_ref_gets_no_command_section() {
    assert_eq!(
        command_rows(false, CmdAvail::default(), &[], &CmdStates::new(), 0),
        ""
    );
    let rows = command_rows(true, CmdAvail::default(), &[], &CmdStates::new(), 0);
    assert_eq!(
        kinds(&rows).first(),
        Some(&"cmdsep"),
        "a bare ref's section leads with the separator"
    );
}

#[test]
fn pool_verb_availability() {
    for (label, avail, warm, grow) in [
        // Pools are a primary-root, untagged concept, so offering the pool verbs on a `--root win`
        // or tagged ref would advertise a key that can only refuse.
        (
            "an unpooled ref is offered no pool verbs",
            CmdAvail::default(),
            false,
            false,
        ),
        (
            "a pooled ref is offered both pool verbs",
            CmdAvail {
                pooled: true,
                cold: 2,
                at_ceiling: false,
            },
            true,
            true,
        ),
        // At the ceiling there is nothing left to cut, so the row would be a lie.
        (
            "growing is withheld at the ceiling",
            CmdAvail {
                pooled: true,
                cold: 0,
                at_ceiling: true,
            },
            true,
            false,
        ),
    ] {
        let rows = command_rows(true, avail, &[], &CmdStates::new(), 0);
        let ids = payloads(&rows);
        assert_eq!(ids.contains(&"pool-warm"), warm, "{label}: {ids:?}");
        assert_eq!(ids.contains(&"pool-grow"), grow, "{label}: {ids:?}");
        assert!(ids.contains(&"wt-cleanup"), "{label}: {ids:?}");
    }
}

#[test]
fn the_warm_row_says_how_much_is_cold() {
    let avail = CmdAvail {
        pooled: true,
        cold: 3,
        at_ceiling: false,
    };
    let rows = command_rows(true, avail, &[], &CmdStates::new(), 0);
    let warm = rows
        .lines()
        .find(|l| l.starts_with("cmd|pool-warm|"))
        .unwrap();
    assert!(warm.contains("3 cold"), "{warm}");

    let none = command_rows(
        true,
        CmdAvail {
            pooled: true,
            cold: 0,
            at_ceiling: false,
        },
        &[],
        &CmdStates::new(),
        0,
    );
    let warm = none
        .lines()
        .find(|l| l.starts_with("cmd|pool-warm|"))
        .unwrap();
    assert!(warm.contains("all slots warm"), "{warm}");
}

/// `|` is the row delimiter, so a display field carrying one would split into the wrong
/// columns and hand the Enter arm a truncated payload rather than failing loudly. Script rows take
/// the same delimiter discipline as the rest of the section.
#[test]
fn no_row_smuggles_the_delimiter_into_its_display() {
    let avail = CmdAvail {
        pooled: true,
        cold: 2,
        at_ceiling: false,
    };
    for line in command_rows(true, avail, &two_scripts(), &CmdStates::new(), 0).lines() {
        assert_eq!(line.matches('|').count(), 2, "{line}");
    }
}

/// A verb added to the roster without a line here renders an empty paragraph in the side pane —
/// silently, since a blank line looks like spacing. The roster is the source of truth, so the
/// description table has to keep up with it rather than the other way round.
#[test]
fn every_repo_verb_has_a_description() {
    for a in bn_core::wt_actions::for_scope(bn_core::wt_actions::Scope::Repo) {
        assert!(
            !describe(a.id).is_empty(),
            "{} has no describe() line",
            a.id
        );
    }
}

/// A window and a leased slot both stand in for a worktree — you act on the branch checked out
/// there. The rows that *are* verbs get no menu, or ctrl-o would offer to act on an action.
#[test]
fn every_place_row_maps_to_a_scope_and_no_verb_row_does() {
    use bn_core::wt_actions::Scope;
    for kind in ["worktree", "window", "poolbranch"] {
        assert_eq!(scope_for_row(kind), Some(Scope::Worktree), "{kind}");
    }
    assert_eq!(scope_for_row("remotepr"), Some(Scope::Pr));
    assert_eq!(scope_for_row("poolidle"), Some(Scope::PoolSlot));
    assert_eq!(scope_for_row("cmd"), None);
    assert_eq!(scope_for_row("cmdsep"), None);
}

/// The worktree verb must never render as a row: it needs a focused row to act on, and a row
/// cannot act on another row once the cursor has moved onto it.
#[test]
fn the_command_section_holds_only_repo_verbs() {
    let avail = CmdAvail {
        pooled: true,
        cold: 1,
        at_ceiling: false,
    };
    let rows = command_rows(true, avail, &two_scripts(), &CmdStates::new(), 0);
    for line in rows.lines().filter(|l| l.starts_with("cmd|")) {
        let id = line.split('|').nth(1).unwrap();
        let action = scripts::resolve(id).expect(id);
        assert_eq!(action.scope, bn_core::wt_actions::Scope::Repo, "{id}");
    }
    assert!(!rows.contains("wt-verify"), "{rows}");
}

#[test]
fn idle_pool_slot_verbs_by_slot() {
    let four = pool_status(
        4,
        vec![idle_slot(1), idle_slot(2), idle_slot(3), idle_slot(4)],
    );
    let six = pool_status(
        6,
        vec![
            idle_slot(1),
            idle_slot(2),
            leased_slot(3),
            idle_slot(4),
            leased_slot(5),
            idle_slot(6),
        ],
    );
    let one_leased = pool_status(
        4,
        vec![idle_slot(1), leased_slot(2), idle_slot(3), idle_slot(4)],
    );
    for (label, status, n, expected) in [
        (
            "the controller slot offers only warm",
            &four,
            1,
            Some(vec![PoolSlotVerb::Warm]),
        ),
        (
            "the highest extra slot offers remove",
            &six,
            6,
            Some(vec![PoolSlotVerb::Warm, PoolSlotVerb::Remove]),
        ),
        (
            "other idle worker slots offer rebuild",
            &six,
            4,
            Some(vec![PoolSlotVerb::Warm, PoolSlotVerb::Rebuild]),
        ),
        (
            "a slot that is no longer idle is refused",
            &one_leased,
            2,
            None,
        ),
        (
            "a slot that does not exist is refused",
            &one_leased,
            9,
            None,
        ),
    ] {
        assert_eq!(idle_pool_slot_verbs(status, n), expected, "{label}");
    }
    assert_eq!(
        PoolSlotVerb::Remove.label(&six),
        "Remove this slot — shrinks the pool to 5"
    );
}

fn two_scripts() -> Vec<scripts::RepoScript> {
    use bn_core::resolver::JobScope;
    vec![
        scripts::RepoScript {
            name: "start".to_string(),
            scope: JobScope::Repo,
            path: "/notes/jobs/bigmono/start.sh".into(),
        },
        scripts::RepoScript {
            name: "e2e".to_string(),
            scope: JobScope::Project,
            path: "/wt/BigMono/main/.bn/jobs/e2e.sh".into(),
        },
    ]
}

/// A repo's own scripts come after the roster — what every repo can do, then what this one can —
/// and close the section.
#[test]
fn script_rows_follow_the_roster_and_close_the_section() {
    let rows = command_rows(true, pooled(), &two_scripts(), &CmdStates::new(), 0);
    let ids: Vec<&str> = rows.lines().filter_map(|l| l.split('|').nth(1)).collect();
    let last_roster = ids
        .iter()
        .rposition(|id| bn_core::wt_actions::find(id).is_some());
    let first_script = ids.iter().position(|id| id.starts_with("script:"));
    assert!(last_roster.unwrap() < first_script.unwrap(), "{ids:?}");
    assert!(ids.last().unwrap().starts_with("script:"), "{ids:?}");
    assert!(!rows.contains("qset|"), "the settings row is gone: {rows}");
}

/// The idle note names the tier, which is where to go to edit the thing; a run's state still wins
/// it, keyed the way `command_states` keys a script window.
#[test]
fn a_script_row_names_its_tier_until_a_run_has_something_to_say() {
    let idle = command_rows(true, pooled(), &two_scripts(), &CmdStates::new(), 0);
    let start = idle
        .lines()
        .find(|l| l.starts_with("cmd|script:start|"))
        .unwrap();
    assert!(start.contains("repo script"), "{start}");
    let e2e = idle
        .lines()
        .find(|l| l.starts_with("cmd|script:e2e|"))
        .unwrap();
    assert!(e2e.contains("project script"), "{e2e}");

    let mut states = CmdStates::new();
    states.insert(scripts::id("start"), CmdState::Running(Some(9)));
    let busy = command_rows(true, pooled(), &two_scripts(), &states, 0);
    let start = busy
        .lines()
        .find(|l| l.starts_with("cmd|script:start|"))
        .unwrap();
    assert!(start.contains("running · 9s"), "{start}");
    assert!(!start.contains("repo script"), "{start}");
}

/// The frame comes from the clock, not from a counter, because every repaint is a *separate
/// process* — there is nothing for successive frames to keep in step with.
#[test]
fn the_spinner_advances_with_the_clock_and_never_leaves_the_cycle() {
    let frames: std::collections::BTreeSet<char> = (0..10).map(|i| spin_frame(i * 125)).collect();
    assert_eq!(
        frames.len(),
        10,
        "each step in the cycle is a distinct frame"
    );
    // A full turn returns to the start, and the same instant always renders the same frame.
    assert_eq!(spin_frame(0), spin_frame(10 * 125));
    assert_eq!(spin_frame(7_000), spin_frame(7_000));
    // Negative never panics on an index: a clock that reads before the epoch is absurd, but a
    // spinner is not the place to find that out.
    let _ = spin_frame(-1);
}

#[test]
fn elapsed_reads_as_minutes_past_a_minute() {
    assert_eq!(brief_elapsed(0), "0s");
    assert_eq!(brief_elapsed(45), "45s");
    assert_eq!(brief_elapsed(60), "1m00s");
    assert_eq!(brief_elapsed(72), "1m12s");
    assert_eq!(brief_elapsed(3_600), "60m00s");
}

/// A repo with a warm pool, so the pool verbs are offered at all.
fn pooled() -> CmdAvail {
    CmdAvail {
        pooled: true,
        cold: 3,
        at_ceiling: false,
    }
}

#[test]
fn run_state_rendering() {
    let failed = CmdStates::from([
        ("build-main".to_string(), CmdState::Failed(Some(2))),
        ("fetch-prs".to_string(), CmdState::Failed(None)),
    ]);
    let untimed = CmdStates::from([("pull-prs".to_string(), CmdState::Running(None))]);
    let warming = CmdStates::from([("pool-warm".to_string(), CmdState::Running(Some(72)))]);
    let glyph = CMD_GLYPH.to_string();
    let spinner = spin_frame(0).to_string();
    for (label, states, verb, has, lacks, ends_with) in [
        // A failed run keeps its window, and the row says so — with the exit status when tmux has
        // it — so a failure does not read as a verb that simply finished.
        (
            "a failed row with an exit status",
            &failed,
            "build-main",
            vec!["failed · exit 2 · window kept"],
            vec![glyph.as_str()],
            None,
        ),
        (
            "a failed row without an exit status",
            &failed,
            "fetch-prs",
            vec!["failed · window kept"],
            vec![],
            None,
        ),
        // A run with no marker to time it still spins; it just has no stopwatch.
        (
            "a running row without a start time still spins",
            &untimed,
            "pull-prs",
            vec![spinner.as_str()],
            vec![],
            Some("running"),
        ),
        // What a run is doing outranks what the pool looks like: a warm that is *running* has
        // already answered "how many are cold?".
        (
            "run state replaces the availability note",
            &warming,
            "pool-warm",
            vec!["running · 1m12s"],
            vec!["3 cold"],
            None,
        ),
        (
            "a verb with no run keeps its ordinary glyph",
            &warming,
            "build-main",
            vec![glyph.as_str()],
            vec![],
            None,
        ),
    ] {
        let rows = command_rows(true, pooled(), &[], states, 0);
        let prefix = format!("cmd|{verb}|");
        let row = rows.lines().find(|l| l.starts_with(&prefix)).unwrap();
        for text in has {
            assert!(row.contains(text), "{label}: {row}");
        }
        for text in lacks {
            assert!(!row.contains(text), "{label}: {row}");
        }
        if let Some(suffix) = ends_with {
            assert!(row.trim_end().ends_with(suffix), "{label}: {row}");
        }
    }
}

#[test]
fn a_place_row_is_refused_by_the_command_keys() {
    assert!(command_block("window", "4").is_some());
    assert!(command_block("worktree", "docs").is_some());
    assert!(command_block("cmdsep", "").is_some());
    assert!(command_block("cmd", "not-a-verb").is_some());
    assert_eq!(command_block("cmd", "pool-warm"), None);
    // A script id is a command too — syntactically; whether the file still exists is asked
    // at run time, where the refusal can be read.
    assert_eq!(command_block("cmd", "script:start"), None);
    assert!(command_block("cmd", "script:a|b").is_some());
    assert!(command_block("cmd", "script:").is_some());
}

/// The destructive verb's confirmation: "No" is the default row, there is exactly one way to say
/// yes, and every listed worktree row cancels.
#[test]
fn reset_confirmation_defaults_to_no_and_lists_what_goes() {
    use crate::cmd::wt_reset::ResetStep;
    let steps = vec![
        ResetStep::Remove {
            path: "/w/r/feat".into(),
            label: "feat".into(),
        },
        ResetStep::ReturnSlot {
            path: "/w/r/_pool/2".into(),
            label: "fix".into(),
        },
    ];
    let choices = super::confirm_choices(&steps);
    assert_eq!(choices[0].0, "no");
    assert_eq!(choices.iter().filter(|(id, _)| id == "yes").count(), 1);
    assert!(choices[1].1.contains("2 worktree(s)"), "{choices:?}");
    assert!(choices
        .iter()
        .any(|(id, l)| id == "no" && l.contains("/w/r/feat")));
    assert!(choices
        .iter()
        .any(|(id, l)| id == "no" && l.contains("/w/r/_pool/2")));
}

#[test]
fn only_the_reset_verb_asks_first() {
    let asking: Vec<_> = bn_core::wt_actions::all()
        .iter()
        .filter(|a| a.confirm)
        .map(|a| a.id)
        .collect();
    assert_eq!(asking, vec!["reset-to-main"]);
}
