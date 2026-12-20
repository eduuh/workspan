use super::super::TARGET;
use super::*;

fn private_dir(path: &Path) {
    fs::create_dir_all(path).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}

fn field(dir: &Path, name: &str, text: &str) {
    let path = dir.join(name);
    fs::write(&path, text).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
}

fn binary(path: &Path, bytes: &str) -> String {
    fs::write(path, bytes).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    fingerprint(path, true).unwrap()
}

#[test]
fn receipt_owned_legacy_layout_round_trips_without_importing_user_data() {
    let fixture = tempfile::tempdir_in(".").unwrap();
    let base = fixture.path().canonicalize().unwrap();
    let home = base.join("home");
    let bin = home.join(".bin");
    let config = home.join(".config/bn");
    let store = base.join("state/workspan/installations");
    let run = store.join("run.1234567890");
    for dir in [
        &bin,
        &config,
        &store,
        &run,
        &store.join("owners"),
        &run.join("operations"),
    ] {
        private_dir(dir);
    }
    field(&run, "version", "1\n");
    field(&run, "status", "complete");
    field(&run, "components", "binaries,links\n");
    field(&run, "home-root", home.join(".bn").to_str().unwrap());
    field(&run, "bin-root", bin.to_str().unwrap());
    field(&run, "config-root", config.to_str().unwrap());
    let claim = |index: &str, target: &Path, component: &str, after: &str| {
        let op = run.join("operations").join(index);
        private_dir(&op);
        field(&op, "status", "applied");
        field(&op, "component", component);
        field(&op, "target", target.to_str().unwrap());
        field(&op, "parent", target.parent().unwrap().to_str().unwrap());
        field(&op, "after", after);
        let key = assets::sha256(target.as_os_str().as_encoded_bytes()).unwrap();
        field(
            &store.join("owners"),
            &key,
            &format!("run.1234567890/{index}"),
        );
    };
    let mut binaries = BTreeMap::new();
    let prepared = tempfile::tempdir_in(&base).unwrap();
    for (index, name) in [("00000001", "workspan"), ("00000002", "workspan-mcp")] {
        let hash = binary(&bin.join(name), "legacy");
        claim(
            index,
            &bin.join(name),
            "binaries",
            &format!("file:755:{hash}"),
        );
        binaries.insert(
            name.into(),
            binary(&prepared.path().join(name), "candidate"),
        );
    }
    let anchor = config.join("workspan");
    symlink(bin.join("workspan"), &anchor).unwrap();
    claim(
        "00000003",
        &anchor,
        "links",
        &format!("link:{}", bin.join("workspan").display()),
    );
    fs::write(config.join("personal"), "private").unwrap();
    let temp = tempfile::tempdir_in(&base).unwrap();
    let full = import(&home, &run, &temp).unwrap();
    assert!(!full);
    let mirror = temp.path().join("legacy");
    assert!(!mirror.join("config/personal").exists());
    fs::write(mirror.join("config/personal"), "mine").unwrap();
    let candidate = Receipt {
        target: TARGET.into(),
        version: "1.2.3".into(),
        revision: "a".repeat(40),
        manifest_sha256: "b".repeat(64),
        binaries,
        catalog: Default::default(),
        previous: None,
    };
    round_trip(&temp, prepared.path(), &candidate).unwrap();
    assert_eq!(fs::read(mirror.join("config/workspan")).unwrap(), b"legacy");
    assert_eq!(fs::read(mirror.join("config/personal")).unwrap(), b"mine");
    assert_eq!(fs::read(config.join("personal")).unwrap(), b"private");
    assert_eq!(fs::read_link(&anchor).unwrap(), bin.join("workspan"));
    assert_eq!(fs::read(&anchor).unwrap(), b"legacy");
    assert!(!home.join(".bn").exists());

    fs::write(bin.join("workspan-mcp"), "edited").unwrap();
    let rejected = tempfile::tempdir_in(&base).unwrap();
    assert!(import(&home, &run, &rejected).is_err());
    assert_eq!(fs::read(bin.join("workspan-mcp")).unwrap(), b"edited");
}
