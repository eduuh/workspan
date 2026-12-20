use super::*;
use std::cell::Cell;
use std::ffi::OsStr;
use std::os::unix::net::UnixDatagram;

#[path = "ci_maintenance.rs"]
mod maintenance;

struct Fixture(PathBuf);

impl Fixture {
    fn new(name: &str) -> Self {
        let path = PathBuf::from(format!(".ci-{name}-{}", std::process::id()));
        DirBuilder::new().mode(0o700).create(&path).unwrap();
        Self(path)
    }

    fn isolate(&self) -> PathBuf {
        let mut vars = Vec::new();
        isolate(&self.0, &mut vars).unwrap();
        let vars = String::from_utf8(vars).unwrap();
        let vars: std::collections::BTreeMap<_, _> = vars
            .lines()
            .map(|line| line.split_once('=').unwrap())
            .collect();
        let root = PathBuf::from(vars["BN_E2E_TMPDIR"]);
        assert_eq!(root, Path::new(vars["TMPDIR"]));
        assert_eq!(root.parent(), Some(self.0.as_path()));
        assert_eq!(root.symlink_metadata().unwrap().mode() & 0o777, 0o700);
        root
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn cleanup_only_targets_the_private_sandbox_socket() {
    let fixture = Fixture::new("sweep");
    let root = fixture.isolate();
    let foreign = fixture.0.join("bn-e2e-foreign");
    fs::create_dir(&foreign).unwrap();
    let sandbox = root.join("bn-e2e-owned");
    let tmux = sandbox.join("tmux");
    let uid = root.metadata().unwrap().uid();
    let sockets = tmux.join(format!("tmux-{uid}"));
    fs::create_dir_all(&sockets).unwrap();
    let socket = sockets.join("default");
    let _socket = UnixDatagram::bind(&socket).unwrap();
    let stopped = Cell::new(false);
    sweep(&fixture.0, &root, |command| {
        let env: std::collections::BTreeMap<_, _> = command.get_envs().collect();
        assert_eq!(env[OsStr::new("TMUX")], None);
        assert_eq!(env[OsStr::new("TMUX_PANE")], None);
        assert_eq!(env[OsStr::new("TMUX_TMPDIR")], Some(tmux.as_os_str()));
        assert!(command.get_args().eq([
            OsStr::new("-S"),
            socket.as_os_str(),
            OsStr::new("kill-server")
        ]));
        stopped.set(true);
        Ok(())
    })
    .unwrap();
    assert!(stopped.get());
    assert!(!sandbox.exists());
    assert!(foreign.is_dir());
}

#[test]
fn cleanup_rejects_foreign_roots_and_linked_sandboxes_or_sockets() {
    let fixture = Fixture::new("links");
    let root = fixture.isolate();
    let other = fixture.0.join("other");
    fs::create_dir(&other).unwrap();
    let unexpected = |_| panic!("must not run tmux");
    sweep(&fixture.0, Path::new(""), unexpected).unwrap();
    assert!(sweep(&other, &root, unexpected).is_err());
    let alias = other.join("workspan-e2e.00000000");
    symlink(root.canonicalize().unwrap(), &alias).unwrap();
    assert!(sweep(&other, &alias.join("."), unexpected).is_err());
    let sandbox = root.join("bn-e2e-link");
    symlink(other.canonicalize().unwrap(), &sandbox).unwrap();
    assert!(sweep(&fixture.0, &root, unexpected).is_err());
    fs::remove_file(&sandbox).unwrap();
    fs::create_dir(&sandbox).unwrap();
    symlink(other.canonicalize().unwrap(), sandbox.join("tmux")).unwrap();
    assert!(sweep(&fixture.0, &root, unexpected).is_err());
    assert!(other.is_dir());
}

#[test]
fn cache_reuse_and_eviction_never_follow_a_redirected_cache() {
    let fixture = Fixture::new("cache");
    let root = fixture.0.canonicalize().unwrap();
    let state = root.join("runner");
    fs::create_dir(&state).unwrap();
    let target = root.join("target");
    cache(&state, &root, |_| Ok((0, 60_000))).unwrap();
    fs::write(target.join("warm"), b"cache").unwrap();
    cache(&state, &root, |_| Ok((40_000, 16_000))).unwrap();
    assert!(target.join("warm").exists());
    cache(&state, &root, |_| Ok((40_000, 14_000))).unwrap();
    assert!(!target.join("warm").exists());
    fs::remove_dir(state.join("target")).unwrap();
    symlink(&root, state.join("target")).unwrap();
    assert!(cache(&state, &root, |_| Ok((51_000, 10_000))).is_err());
    assert!(state.is_dir());
}

#[test]
fn job_roots_are_private_direct_children_of_runner_temp() {
    let fixture = Fixture::new("job-root");
    let root = fixture.0.join("workspan-ci-7-test");
    let actual = validate_job_root(&fixture.0, &root).unwrap();
    assert_eq!(actual, root);
    assert_eq!(actual.symlink_metadata().unwrap().mode() & 0o777, 0o700);
    assert!(validate_job_root(
        &fixture.0,
        &fixture.0.join("other").join("workspan-ci-escape")
    )
    .is_err());
}
