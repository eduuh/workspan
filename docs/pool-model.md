# Worktree pool model: warm, lease, return

Status: **core landed** (`crates/bn-core/src/pool/slot.rs`, `pool::warm_allowed`); the CLI
(`crates/bn-wt/src/wt_pool*`) still runs on the `leases.json` ledger and moves over in follow-ups.

## The idea in one line

A slot's state is **derived from the world** (git, tmux, process cwds), not read from a ledger.
Only facts nothing can observe are stored, and each of them has a clear end.

## Why

The ledger (`leases.json`: branch, holder, pid, boot_id, pinned, comparison_slot) records what
the pool handed out, not what is actually running, and the two drift apart. Four reconcilers
grew around that drift: `reclaim_stale` (pid/boot), `reclaim_leaked_leases`, `ledger_repair`
(adopt the real occupant) and `lease_abandoned`. Each one was added after the ledger got
something wrong in a new way. If state is derived, there is nothing left for them to reconcile.

## States

```
          create + build                 warm (only while you're away)
 Cold ───────────────────▶ Idle(Unbuilt) ─────────────▶ Idle(Fresh) ◀─┐
                                                          │  base moves  │
                                                          ▼              │
                                                     Idle(Stale) ── warm ┘
                                                          │
                     get / dispatch (pick_for)            │
                ┌─────────────────────────────────────────┘
                ▼
           Busy(Reserved) ──agent appears──▶ Busy(Occupied)
           Busy(Held)          (pool get --no-tmux; until return)
           Busy(Paired(n))     (comparison half of slot n)
           Busy(Dirty(k))      (uncommitted work, nobody in it)
                │
                │ return (return_plan) ─ or ─ agent exits clean
                ▼
           Idle(Fresh|Stale), still on its branch until reset
```

`slot_state(facts, base_tip)` applies these in a fixed precedence. The first match wins, and that
match is also the reason a message shows:

| Order | Fact | State |
|---|---|---|
| 1 | no live checkout | `Cold` |
| 2 | somebody in it (agent / pane / process cwd) | `Busy(Occupied)` |
| 3 | uncommitted entries | `Busy(Dirty)` |
| 4 | explicit hold, this boot | `Busy(Held)` |
| 5 | comparison half of another slot | `Busy(Paired)` |
| 6 | reservation younger than `RESERVATION_TTL_SECS` (5 min) | `Busy(Reserved)` |
| – | otherwise | `Idle { branch, warmth }` |

**Warmth** describes only a free slot and never makes a slot busy. It compares the slot's warm
stamp (the base sha its last *successful* build ran at) with the current `origin/<primary>` tip:
`Fresh` means they match (or the tip is unknown), `Stale` means the build ran at an older base,
and `Unbuilt` means there is no stamp.

## Stored facts (the whole ledger)

| Fact | Written by | Ends when |
|---|---|---|
| reservation `{slot, at}` | get / dispatch | TTL passes (agent is visible by then) or return |
| hold `{slot, holder, at, boot}` | `pool get` | `return`, or a reboot (`hold_live`) |
| pairing `{slot → owner}` | comparison lease | the owner's return |
| warm stamp `{slot, base, at}` | successful build | the checkout is recreated |
| dirty marks | warm | the reset that cleans the slot |

The dirty marks exist only as a cache: `git status` takes 12–22 s on a monorepo checkout. They are
not tenancy.

Dropped: `pid` (it records the caller's parent, usually a tmux server that outlives every agent),
pid-based liveness (`lease_liveness`), `ledger_repair`, `lease_abandoned`, and both reclaim sweeps.

## Lease (`pick_for`)

1. **Reuse**: a worker slot already on the branch, whether it is busy or idle. Re-dispatching
   returns to the same checkout and never opens a second one on the branch.
2. **Take**: otherwise the warmest free slot, in the order `Fresh` > `Stale` > `Unbuilt` > `Cold`,
   with the lowest slot number breaking ties.
3. **Full**: grow by one (up to `MAX_POOL_SIZE`) or fall back to a cold worktree.

Slot 1 (`MAIN_POOL_SLOT`) is never picked. A take writes a reservation, and `pool get` writes a
hold as well.

## Return (`return_plan`)

Returning is what *ends* a hold, a reservation or a pairing, so none of those can block it.

- A comparison half is refused, even with `--force`. Return its owner instead.
- With nothing on disk, return is `Forget`: it drops the records.
- An occupant or uncommitted work causes `Refuse` unless `--force`. Even then, the occupant is
  evicted only when the fleet reaper's own policy says that agent's work is finished.
- Otherwise return is `Reset`: detach at base and keep the ignored build output, so the slot comes
  back warm. If the base moved past its stamp, the slot reads `Stale` until the next warm.

An agent that exits and leaves a clean slot needs no return. It reads `Idle` on its own, so
nothing can leak.

## Warm: only while you're away

A warm is a fetch plus a full build in every idle slot, which on a monorepo takes minutes of every
core. `warm_allowed(last_input, now)` allows it only when every tmux client has gone
`AWAY_SECS` (15 min) without a keypress, or no client is attached.

This costs freshness, never a cold start, because a lease prefers a stale-but-built slot to a cold
one. Repos in `[pool] scheduled` keep their fixed overnight `pool-build`, which is already "while
away".

Today the `pool-warm` cron (`config/crons.toml`, every 2 h at :40) says "idle-gated", but
`plan_pool_refresh` only checks staleness and recent attempts. Wiring `warm_allowed` into it is
step 1 below.

## Migration (follow-ups)

1. Gate `job_pool_warm` with `warm_allowed`, reading tmux `list-clients -F '#{client_activity}'`.
   Fix the cron description.
2. Replace `leases.json` with the stored facts above, and have the reader migrate an old file.
   Map `pinned` to a hold, `comparison_slot` to a pairing, and drop `pid`.
3. Build `SlotFacts` per slot (git HEAD/dirty, `occupancy.rs`, state file). Route
   `get`/`dispatch` through `pick_for`, and `return`/`release_slot_core` through `return_plan`.
4. Make `pool status`/`PoolSlot` report `SlotState`. Delete `reclaim.rs`, `lease_liveness`,
   `ledger_repair`, `lease_abandoned`, `pick_slot` and `pick_built_slot`.

Open question: if the machine sleeps whenever you're away, the away gate may never fire. Should a
pool that stays hard-stale for more than N days warm anyway on wake?
