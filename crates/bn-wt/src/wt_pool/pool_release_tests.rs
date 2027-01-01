//! Pool **release** integration tests: `wt-cleanup` handing a merged slot back. Split out of
//! `pool_acquire_tests`; the git helpers live in `git_integration_tests`.

use super::super::git_integration_tests::build_repo_into;
use super::super::*;

/// The `wt-cleanup` sweep's merged-slot release: a stray uncommitted file must not pin the slot
/// forever, and must not be discarded either. It lands as a commit on the slot's branch, which
/// outlives the reset in the bare repo.
#[test]
fn release_merged_slot_rescues_dirty_work_onto_the_branch_then_returns() {
    let _g = bn_core::test_support::env_lock();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let bare = root.join("bare").join("bn.git");
    build_repo_into(&root.join("bn-src"), &bare);

    let _wt_root = bn_core::test_support::EnvGuard::set("WT_ROOT", root);
    let _state = bn_core::test_support::EnvGuard::set("BN_STATE_DIR", root.join("state"));
    // The rescue commits in the slot, which has no identity of its own; a runner without a
    // global git identity (or a guessable hostname) would refuse that commit.
    let _ident: Vec<_> = [
        ("GIT_AUTHOR_NAME", "t"),
        ("GIT_AUTHOR_EMAIL", "t@t"),
        ("GIT_COMMITTER_NAME", "t"),
        ("GIT_COMMITTER_EMAIL", "t@t"),
    ]
    .into_iter()
    .map(|(k, v)| bn_core::test_support::EnvGuard::set(k, v))
    .collect();
    TEST_OCCUPANTS.with(|c| *c.borrow_mut() = Some(BTreeMap::new()));

    let cfg = bn_core::test_support::config(root);
    let ctx = PoolCtx {
        bare: bare.clone(),
        repo: "bn".to_string(),
        pool_dir: root.join("worktree").join("bn").join("_pool"),
        worktree_dir: root.join("worktree"),
        size: 2,
    };
    let leased =
        acquire_slot(&ctx, "feat", None, None, SlotRole::Worker, false).expect("a free slot");
    std::fs::write(leased.slot.join("leftover.txt"), "keep me\n").unwrap();

    assert!(matches!(
        crate::wt_pool::release_slot(&cfg, &leased.slot, false),
        SlotRelease::Dirty { .. }
    ));
    assert!(matches!(
        crate::wt_pool::release_merged_slot(&cfg, &leased.slot),
        SlotRelease::Returned { .. }
    ));
    assert!(read_leases(&ctx.pool_dir).slots.is_empty());
    assert!(
        !leased.slot.join("leftover.txt").exists(),
        "the checkout is reset"
    );
    assert_eq!(
        wt::git_out(&[
            "--git-dir",
            &bare.to_string_lossy(),
            "show",
            "feat:leftover.txt"
        ])
        .as_deref(),
        Some("keep me"),
        "the rescued file lives on the branch"
    );
}

/// A process sitting in `slot` with no pane and no lease, the way T3 Code runs its agents.
struct Tenant(std::process::Child);

impl Tenant {
    fn start(slot: &Path, name: &str) -> Self {
        use std::os::unix::process::CommandExt;
        Tenant(
            Command::new("sleep")
                .arg0(name)
                .arg("300")
                .current_dir(slot)
                .stdin(std::process::Stdio::null())
                .spawn()
                .unwrap(),
        )
    }
}

impl Drop for Tenant {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn pool(root: &Path) -> (bn_core::resolver::Config, PoolCtx) {
    let bare = root.join("bare").join("bn.git");
    build_repo_into(&root.join("bn-src"), &bare);
    TEST_OCCUPANTS.with(|c| *c.borrow_mut() = Some(BTreeMap::new()));
    let ctx = PoolCtx {
        bare,
        repo: "bn".to_string(),
        pool_dir: root.join("worktree").join("bn").join("_pool"),
        worktree_dir: root.join("worktree"),
        size: 3,
    };
    (bn_core::test_support::config(root), ctx)
}

#[test]
fn a_slot_with_an_agent_outside_tmux_is_never_taken() {
    let _g = bn_core::test_support::env_lock();
    let tmp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    let _wt_root = bn_core::test_support::EnvGuard::set("WT_ROOT", &root);
    let _state = bn_core::test_support::EnvGuard::set("BN_STATE_DIR", root.join("state"));
    let (cfg, ctx) = pool(&root);
    let lease = |branch| acquire_slot(&ctx, branch, None, None, SlotRole::Worker, false).unwrap();
    let slot = lease("feat").slot;

    // A dev server gives way to --force; an agent does not.
    let server = Tenant::start(&slot, "node");
    assert!(matches!(
        release_slot(&cfg, &slot, false),
        SlotRelease::Occupied { .. }
    ));
    assert!(matches!(
        release_slot(&cfg, &slot, true),
        SlotRelease::Returned { .. }
    ));
    drop(server);

    let slot = lease("feat").slot;
    let _agent = Tenant::start(&slot, "claude");
    std::fs::write(slot.join("wip.txt"), "mine\n").unwrap();
    for outcome in [
        release_slot(&cfg, &slot, false),
        release_slot(&cfg, &slot, true),
        release_merged_slot(&cfg, &slot),
    ] {
        assert!(
            matches!(&outcome, SlotRelease::Occupied { holder, .. } if holder.contains("claude")),
            "{outcome:?}"
        );
    }
    assert!(slot.join("wip.txt").exists(), "neither reset nor committed");

    // Its lease lost some other way, the slot still goes to nobody else.
    write_leases(&ctx.pool_dir, &Leases::default()).unwrap();
    assert_ne!(lease("topic").slot, slot);
}

#[test]
fn a_scheduled_return_waits_for_the_agent_and_a_new_lease_withdraws_it() {
    let _g = bn_core::test_support::env_lock();
    let tmp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    let _wt_root = bn_core::test_support::EnvGuard::set("WT_ROOT", &root);
    let _state = bn_core::test_support::EnvGuard::set("BN_STATE_DIR", root.join("state"));
    let (cfg, ctx) = pool(&root);
    let lease = || acquire_slot(&ctx, "feat", None, None, SlotRole::Worker, false).unwrap();
    let leased = || read_leases(&ctx.pool_dir).slots.len();
    let slot = lease().slot;
    lease_store::pin_across_reboots(&ctx.pool_dir, &slot);

    let agent = Tenant::start(&slot, "claude");
    schedule_return(&slot).expect("scheduled");
    job_pool_returns(&cfg, None);
    assert_eq!(leased(), 1, "the agent is still in it");

    assert_eq!(lease().slot, slot);
    drop(agent);
    job_pool_returns(&cfg, None);
    assert_eq!(leased(), 1, "leasing the branch again withdrew the return");

    schedule_return(&slot).expect("scheduled");
    job_pool_returns(&cfg, None);
    assert_eq!(leased(), 0);
}
