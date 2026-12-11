//! What a pool slot *is*, derived from the world rather than read from a ledger.
//!
//! Three things already answer it and cannot lie about themselves: the checkout's `HEAD` (which
//! branch it holds), its working tree (whether there is work to lose), and tmux plus the
//! agent-lease registry (who is in it). They also survive a reboot, which a recorded pid and boot
//! id only pretended to.
//!
//! The pool used to keep its own durable ledger of the same facts, which drifted from them
//! constantly — and then needed four separate reconcilers to catch up: a prior-boot sweep, a
//! dead-pid sweep, a leaked-lease sweep, and an "adopt whoever is actually in there" pass. Each was
//! added after the ledger lied in a new way, and the ways it lied are in the git history: a branch
//! that retried once a minute for eight hours against a slot nobody was in; leases that could never
//! read as abandoned off Linux, so slots leaked until returned by hand; a fresh branch switched
//! into a checkout somebody was working in.
//!
//! Deriving the answer removes the thing they were reconciling. What cannot be derived is the gap
//! between a dispatch taking a slot and its agent appearing in tmux — for those few seconds nothing
//! observable says the slot is spoken for. That, and only that, is what a reservation covers.
//!
//! Split from [`crate::pool`] because it is a self-contained rule with its own vocabulary: the
//! parent module decides which repos pool and how big; this one decides whether a given slot can be
//! handed to a new tenant.

use std::collections::BTreeMap;

/// How long a reservation holds a slot that has nothing observable in it yet.
///
/// It exists solely to cover the dispatch → agent-appears gap, so it is a timeout, not a tenancy:
/// once the agent is up it is visible on its own and the reservation stops mattering. Matching the
/// fleet's own idle grace keeps one notion of "long enough for something to show up" in bn.
pub const RESERVATION_TTL_SECS: i64 = crate::fleet_gc::DEFAULT_MIN_IDLE_SECS;

/// How ready a free slot's build is — the "warm" half of the model, independent of tenancy.
///
/// Warmth only orders free slots for [`pick_for`]; it never makes a slot busy. A stale slot is
/// still a better lease than a cold one (its deps are there, only the last few commits are not
/// built), and the `pool warm` cron is what moves it back to [`Warmth::Fresh`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Warmth {
    /// Built successfully at the current base tip (or the tip could not be resolved, so the last
    /// build is the best anyone knows).
    Fresh,
    /// Built, but at an older base than the current tip.
    Stale,
    /// A live checkout with no successful build behind it since it was created.
    Unbuilt,
}

/// What one slot is, derived from [`SlotFacts`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SlotState {
    /// No usable checkout on disk — never created, or left broken by an interrupted `worktree add`.
    /// Acquiring it means building it first.
    Cold,
    /// A live checkout with nobody in it, nothing uncommitted, and nothing holding it. Free.
    ///
    /// `branch` is still recorded: a slot an agent finished in is clean and quiet but still on its
    /// branch, and re-dispatching that branch should land back in it ([`Pick::Reuse`]).
    Idle {
        branch: Option<String>,
        warmth: Warmth,
    },
    /// Spoken for. `branch` is what the checkout holds (`None` while detached at base).
    Busy {
        branch: Option<String>,
        why: BusyReason,
    },
}

/// Why a slot is unavailable, strongest evidence first — this is also the precedence
/// [`slot_state`] applies, so a message names the most concrete reason it could.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BusyReason {
    /// Somebody is in it: a registered agent, a harness pane, or a shell. Carries their label.
    Occupied(String),
    /// Uncommitted work. Never reset out from under anyone, whatever else is true.
    Dirty(usize),
    /// An explicit `wt pool get` hold, kept until `wt pool return`. Covers a caller that works from
    /// its own shell (`--path --no-tmux`) and so is never observable as an occupant.
    Held,
    /// The detached comparison half of slot `owner`'s tenancy — idle by design, not free.
    Paired(u32),
    /// Reserved by an acquisition whose agent has not appeared yet.
    Reserved,
}

/// What the caller observed about one slot. The I/O (git, tmux, the registry, the pool's small
/// state file) belongs to `bn-wt`; the rule for reading it lives here.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SlotFacts {
    /// A real git worktree is on disk (not a directory left by an interrupted checkout).
    pub live: bool,
    /// The branch `HEAD` names, or `None` when detached — a warm slot at rest is detached.
    pub branch: Option<String>,
    /// Live agents, harness panes and processes in the checkout, oldest first.
    pub occupants: Vec<String>,
    /// Uncommitted tracked+untracked entries.
    pub dirty: usize,
    /// An explicit hold on this slot is in force — see [`hold_live`] for when a recorded one is.
    pub held: bool,
    /// A reservation for this slot was taken less than [`RESERVATION_TTL_SECS`] ago.
    pub reserved: bool,
    /// This slot is the comparison half of slot `owner`'s tenancy.
    pub paired_to: Option<u32>,
    /// The base commit the slot's last successful build was stamped at; `None` when it has not
    /// been built since its checkout was created.
    pub built_at: Option<String>,
}

/// Read one slot's facts as a state. The whole occupancy rule, in one place.
///
/// `base` is the pool's current base tip (`origin/<primary>`), used only to tell a fresh build from
/// a stale one; `None` when it could not be resolved.
pub fn slot_state(f: &SlotFacts, base: Option<&str>) -> SlotState {
    if !f.live {
        return SlotState::Cold;
    }
    let busy = |why| SlotState::Busy {
        branch: f.branch.clone(),
        why,
    };
    if let Some(who) = f.occupants.first() {
        return busy(BusyReason::Occupied(who.clone()));
    }
    if f.dirty > 0 {
        return busy(BusyReason::Dirty(f.dirty));
    }
    if f.held {
        return busy(BusyReason::Held);
    }
    if let Some(owner) = f.paired_to {
        return busy(BusyReason::Paired(owner));
    }
    if f.reserved {
        return busy(BusyReason::Reserved);
    }
    let warmth = match (f.built_at.as_deref(), base) {
        (None, _) => Warmth::Unbuilt,
        (Some(built), Some(tip)) if built != tip => Warmth::Stale,
        _ => Warmth::Fresh,
    };
    SlotState::Idle {
        branch: f.branch.clone(),
        warmth,
    }
}

/// Whether a recorded hold still stands, from the boot it was taken in and the current boot.
///
/// A hold has no observable tenant by construction, so nothing derived can end it — only `return`
/// does. The one exception is a restart: a hold from a previous boot belongs to a shell that no
/// longer exists. Either boot id unknown (off Linux, or an old record) keeps the hold, because a
/// leaked hold costs a `return` and a lost one resets a checkout under somebody.
pub fn hold_live(hold_boot: Option<&str>, current_boot: Option<&str>) -> bool {
    match (hold_boot, current_boot) {
        (Some(held), Some(now)) => held == now,
        _ => true,
    }
}

impl SlotState {
    /// Whether this slot can be handed to a new tenant.
    pub fn free(&self) -> bool {
        matches!(self, SlotState::Idle { .. } | SlotState::Cold)
    }

    /// The branch the checkout holds, if any — `None` for a cold or detached slot.
    pub fn branch(&self) -> Option<&str> {
        match self {
            SlotState::Idle { branch, .. } | SlotState::Busy { branch, .. } => branch.as_deref(),
            SlotState::Cold => None,
        }
    }

    /// How costly it is to hand this slot out: lower is warmer. Only meaningful for free slots.
    fn cost(&self) -> u8 {
        match self {
            SlotState::Idle { warmth, .. } => *warmth as u8,
            SlotState::Cold | SlotState::Busy { .. } => Warmth::Unbuilt as u8 + 1,
        }
    }
}

/// Which slot an acquisition should use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pick {
    /// This slot already holds the branch. Reuse it: the idempotent same-branch hit, and the
    /// warmest possible one — the checkout is already on the branch, so nothing is switched.
    Reuse(u32),
    /// Take this free slot and switch the branch into it. A [`SlotState::Cold`] slot is built first.
    Take(u32),
    /// Every worker slot is busy.
    Full,
}

/// Pick a worker slot for `branch` given every slot's state, keyed by slot number.
///
/// Reuse beats take, so re-dispatching a branch lands back in its own checkout instead of opening a
/// second one on it — including when that checkout has gone quiet. Here the branch is either
/// checked out somewhere or it isn't, and either way the answer is the same one the next call will
/// give.
///
/// Otherwise the warmest free slot wins — fresh, then stale, then unbuilt, then cold — lowest
/// number breaking ties. A slot missing from `states` has never been created: cold, built on demand.
///
/// Slot [`crate::agent::MAIN_POOL_SLOT`] is never picked: it is the reserved main slot.
pub fn pick_for(branch: &str, states: &BTreeMap<u32, SlotState>, size: usize) -> Pick {
    let workers = crate::agent::MAIN_POOL_SLOT + 1..=size as u32;
    if let Some(n) = workers
        .clone()
        .find(|n| states.get(n).and_then(SlotState::branch) == Some(branch))
    {
        return Pick::Reuse(n);
    }
    let cold = SlotState::Cold;
    workers
        .map(|n| (n, states.get(&n).unwrap_or(&cold)))
        .filter(|(_, s)| s.free())
        .min_by_key(|(n, s)| (s.cost(), *n))
        .map_or(Pick::Full, |(n, _)| Pick::Take(n))
}

/// What `wt pool return` may do with a slot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Return {
    /// Drop the slot's hold, reservation and pairing, and reset the checkout to detached base —
    /// keeping its ignored build output, so it comes back warm.
    Reset,
    /// Nothing on disk to reset: only drop the records.
    Forget,
    /// Not without `--force` (or ever, for a comparison half). Carries the reason.
    Refuse(BusyReason),
}

/// Decide a return from the slot's facts. Returning is what *ends* a hold, a reservation and a
/// pairing, so none of those block it; only somebody in the checkout or work in it does, and
/// `force` is the single axis that relaxes them. A comparison half is returned with its owner.
pub fn return_plan(f: &SlotFacts, force: bool) -> Return {
    if let Some(owner) = f.paired_to {
        return Return::Refuse(BusyReason::Paired(owner));
    }
    if !f.live {
        return Return::Forget;
    }
    if !force {
        if let Some(who) = f.occupants.first() {
            return Return::Refuse(BusyReason::Occupied(who.clone()));
        }
        if f.dirty > 0 {
            return Return::Refuse(BusyReason::Dirty(f.dirty));
        }
    }
    Return::Reset
}

#[cfg(test)]
mod tests {
    use super::*;

    const TIP: Option<&str> = Some("tip");

    fn live(branch: Option<&str>) -> SlotFacts {
        SlotFacts {
            live: true,
            branch: branch.map(str::to_string),
            built_at: Some("tip".to_string()),
            ..SlotFacts::default()
        }
    }

    fn idle(branch: Option<&str>, warmth: Warmth) -> SlotState {
        SlotState::Idle {
            branch: branch.map(str::to_string),
            warmth,
        }
    }

    fn busy(branch: Option<&str>, why: BusyReason) -> SlotState {
        SlotState::Busy {
            branch: branch.map(str::to_string),
            why,
        }
    }

    fn busy_on(branch: &str) -> SlotState {
        busy(Some(branch), BusyReason::Occupied(branch.to_string()))
    }

    // --- slot_state -------------------------------------------------------------------------

    #[test]
    fn a_missing_checkout_is_cold_and_still_free() {
        assert_eq!(slot_state(&SlotFacts::default(), TIP), SlotState::Cold);
        assert!(SlotState::Cold.free());
    }

    #[test]
    fn a_branch_nobody_is_in_and_has_not_dirtied_is_free_and_keeps_its_branch() {
        // The case the old ledger got wrong for eight hours: an agent finished, the checkout is
        // clean, nothing is running. It is free — and still knows its branch, so it can be reused.
        let s = slot_state(&live(Some("feat")), TIP);
        assert!(s.free());
        assert_eq!(s.branch(), Some("feat"));
    }

    #[test]
    fn warmth_compares_the_build_stamp_to_the_base_tip() {
        let mut f = live(None);
        assert_eq!(slot_state(&f, TIP), idle(None, Warmth::Fresh));
        assert_eq!(slot_state(&f, Some("newer")), idle(None, Warmth::Stale));
        // An unresolvable tip cannot prove the build stale.
        assert_eq!(slot_state(&f, None), idle(None, Warmth::Fresh));
        f.built_at = None;
        assert_eq!(slot_state(&f, TIP), idle(None, Warmth::Unbuilt));
    }

    #[test]
    fn busy_reasons() {
        let cases = [
            (
                "an occupant outranks every other reason",
                SlotFacts {
                    occupants: vec!["feat".to_string()],
                    dirty: 3,
                    held: true,
                    reserved: true,
                    ..live(Some("feat"))
                },
                busy(Some("feat"), BusyReason::Occupied("feat".to_string())),
            ),
            (
                "uncommitted work holds a slot with nobody in it",
                SlotFacts {
                    dirty: 2,
                    held: true,
                    ..live(Some("feat"))
                },
                busy(Some("feat"), BusyReason::Dirty(2)),
            ),
            // `wt pool get --path --no-tmux`: the caller works from its own shell, so nothing derived
            // will ever show it in there. The hold is the only evidence, and it lasts until return.
            (
                "a hold keeps a slot whose holder is never seen",
                SlotFacts {
                    held: true,
                    ..live(Some("feat"))
                },
                busy(Some("feat"), BusyReason::Held),
            ),
            (
                "a comparison half is held by its owner, not by anything in it",
                SlotFacts {
                    paired_to: Some(3),
                    ..live(None)
                },
                busy(None, BusyReason::Paired(3)),
            ),
            // The one fact that cannot be observed: the gap between a dispatch taking a slot and its
            // agent showing up in tmux.
            (
                "a reservation holds a slot nothing has appeared in yet",
                SlotFacts {
                    reserved: true,
                    ..live(Some("feat"))
                },
                busy(Some("feat"), BusyReason::Reserved),
            ),
        ];
        for (label, facts, expected) in cases {
            assert_eq!(slot_state(&facts, TIP), expected, "{label}");
        }
    }

    // --- hold_live --------------------------------------------------------------------------

    #[test]
    fn a_hold_from_a_previous_boot_is_void() {
        assert!(!hold_live(Some("a"), Some("b")));
        assert!(hold_live(Some("a"), Some("a")));
        // An unknown boot keeps the hold.
        assert!(hold_live(None, Some("a")));
        assert!(hold_live(Some("a"), None));
    }

    // --- pick_for ---------------------------------------------------------------------------

    #[test]
    fn a_branch_already_checked_out_is_reused_wherever_it_sits() {
        let states = BTreeMap::from([(2, idle(None, Warmth::Fresh)), (3, busy_on("feat"))]);
        assert_eq!(pick_for("feat", &states, 4), Pick::Reuse(3));

        // Reuse is decided from the checkout, not from whether anyone is home — so a re-dispatch
        // lands back in its own warm checkout instead of leaving two checkouts on the branch.
        let quiet = BTreeMap::from([
            (2, idle(None, Warmth::Fresh)),
            (3, idle(Some("feat"), Warmth::Stale)),
        ]);
        assert_eq!(pick_for("feat", &quiet, 4), Pick::Reuse(3));

        let dirty = BTreeMap::from([(2, busy(Some("feat"), BusyReason::Dirty(1)))]);
        assert_eq!(pick_for("feat", &dirty, 4), Pick::Reuse(2));
    }

    #[test]
    fn the_warmest_free_slot_wins_before_the_lowest_number() {
        let states = BTreeMap::from([
            (2, SlotState::Cold),
            (3, idle(None, Warmth::Unbuilt)),
            (4, idle(None, Warmth::Stale)),
            (5, idle(None, Warmth::Fresh)),
        ]);
        assert_eq!(pick_for("feat", &states, 5), Pick::Take(5));

        let no_fresh = BTreeMap::from([
            (2, SlotState::Cold),
            (3, idle(None, Warmth::Unbuilt)),
            (4, idle(None, Warmth::Stale)),
        ]);
        assert_eq!(pick_for("feat", &no_fresh, 5), Pick::Take(4));

        // Equally warm slots go lowest first.
        let equal = BTreeMap::from([
            (2, busy_on("other")),
            (3, idle(None, Warmth::Fresh)),
            (4, idle(None, Warmth::Fresh)),
        ]);
        assert_eq!(pick_for("feat", &equal, 4), Pick::Take(3));
    }

    #[test]
    fn pick_for_edges() {
        let cases = [
            // Nothing on disk yet is the emptiest a slot can be; the caller creates it.
            (
                "a slot that was never built is free",
                BTreeMap::new(),
                4,
                Pick::Take(2),
            ),
            // Free and lowest-numbered, and still not a candidate: slot 1 is the reserved main slot.
            (
                "the main slot is never picked for a worker",
                BTreeMap::from([(1, idle(None, Warmth::Fresh)), (2, busy_on("other"))]),
                2,
                Pick::Full,
            ),
            // …not even when it is the slot holding the very branch being asked for. Slot 2 has never
            // been built, so building it is the right answer — reusing slot 1 would not be.
            (
                "the main slot is not reused even on the asked branch",
                BTreeMap::from([(1, busy_on("feat"))]),
                2,
                Pick::Take(2),
            ),
            (
                "every worker busy is a full pool",
                BTreeMap::from([(2, busy_on("a")), (3, busy(None, BusyReason::Held))]),
                3,
                Pick::Full,
            ),
        ];
        for (label, states, size, expected) in cases {
            assert_eq!(pick_for("feat", &states, size), expected, "{label}");
        }
    }

    // --- return_plan ------------------------------------------------------------------------

    #[test]
    fn return_plan() {
        let occupied = SlotFacts {
            occupants: vec!["agent".to_string()],
            ..live(Some("feat"))
        };
        let dirty = SlotFacts {
            dirty: 4,
            ..live(Some("feat"))
        };
        let paired = SlotFacts {
            paired_to: Some(3),
            ..live(None)
        };
        let cases = [
            (
                "returning ends holds and reservations rather than being blocked by them",
                SlotFacts {
                    held: true,
                    reserved: true,
                    ..live(Some("feat"))
                },
                false,
                Return::Reset,
            ),
            (
                "an occupant refuses a return without force",
                occupied.clone(),
                false,
                Return::Refuse(BusyReason::Occupied("agent".to_string())),
            ),
            (
                "force returns an occupied slot",
                occupied,
                true,
                Return::Reset,
            ),
            (
                "uncommitted work refuses a return without force",
                dirty.clone(),
                false,
                Return::Refuse(BusyReason::Dirty(4)),
            ),
            ("force returns a dirty slot", dirty, true, Return::Reset),
            (
                "a comparison half is returned through its owner even with force",
                paired,
                true,
                Return::Refuse(BusyReason::Paired(3)),
            ),
            (
                "a slot with nothing on disk only drops its records",
                SlotFacts {
                    held: true,
                    ..SlotFacts::default()
                },
                false,
                Return::Forget,
            ),
        ];
        for (label, facts, force, expected) in cases {
            assert_eq!(super::return_plan(&facts, force), expected, "{label}");
        }
    }
}
