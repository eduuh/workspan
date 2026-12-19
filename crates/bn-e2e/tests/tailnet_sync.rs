#![allow(
    clippy::panic_in_result_fn,
    reason = "assertions report test failures; Result propagates sandbox setup errors"
)]

//! `workspan machine tailnet --sync` edits ~/.ssh/config on every watchdog pass, so a re-run must
//! change nothing, a hand-written stanza must survive, and a machine that leaves the tailnet must
//! lose its block. `tailscale` and `ssh` are shims: no network.
//! Run with: `cargo test -p bn-e2e --test tailnet_sync -- --ignored --test-threads=1`

use bn_e2e::{shims::Behavior, Sandbox};
use serde_json::Value;

/// Shaped like `tailscale status --json`; names, ids and keys are made up.
fn status(with_box: bool) -> String {
    let boxp = if with_box {
        r#","k3": {"HostName": "box", "DNSName": "box.example.ts.net.", "OS": "linux", "Online": true,
                  "UserID": 7, "sshHostKeys": ["ssh-ed25519 AAAAbox"]}"#
    } else {
        ""
    };
    format!(
        r#"{{"BackendState": "Running",
            "Self": {{"HostName": "laptop", "DNSName": "laptop.example.ts.net.", "OS": "linux", "UserID": 7}},
            "Peer": {{
              "k1": {{"HostName": "station", "DNSName": "station.example.ts.net.", "OS": "linux",
                     "Online": true, "UserID": 7, "sshHostKeys": ["ssh-ed25519 AAAAstation"]}},
              "k2": {{"HostName": "phone", "DNSName": "phone.example.ts.net.", "OS": "iOS",
                     "Online": true, "UserID": 7}}{boxp}
            }}}}"#
    )
}

fn sandbox() -> anyhow::Result<Sandbox> {
    let sb = Sandbox::new()?;
    std::fs::create_dir_all(sb.path("home/.ssh"))?;
    std::fs::write(sb.path("home/.ssh/config"), "Host github.com\n  User git\n")?;
    std::fs::write(sb.path("tailscale-status.json"), status(true))?;
    let fixture = sb.path("tailscale-status.json");
    sb.fake_agent(
        "tailscale",
        &Behavior::Script(format!("cat '{}'\n", fixture.display())),
    )?;
    // station answers; box sits behind a `check` ACL.
    sb.fake_agent(
        "ssh",
        &Behavior::Script(
            "case \"$*\" in\n\
             *@station.example.ts.net*) echo 'workspan 9.9.9' ;;\n\
             *@box.example.ts.net*) echo '# Tailscale SSH requires an additional check.' >&2; exit 255 ;;\n\
             *) exit 255 ;;\n\
             esac\n"
                .into(),
        ),
    )?;
    Ok(sb)
}

fn states(run: &str) -> anyhow::Result<Vec<(String, String)>> {
    let v: Value = serde_json::from_str(run)?;
    Ok(v["data"]["machines"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|m| {
            (
                m["name"].as_str().unwrap_or("").to_string(),
                m["state"].as_str().unwrap_or("").to_string(),
            )
        })
        .collect())
}

#[test]
#[ignore = "e2e: needs a built workspan binary"]
fn sync_writes_one_block_per_machine_and_is_idempotent() -> anyhow::Result<()> {
    let sb = sandbox()?;
    #[cfg(unix)]
    {
        let config = sb.path("home/.ssh/config");
        let target = sb.path("home/managed-config");
        std::fs::rename(&config, &target)?;
        std::os::unix::fs::symlink(target, config)?;
    }
    let run = sb.workspan(["machine", "tailnet", "--sync", "--json"])?;
    run.expect_success()?;
    assert_eq!(
        states(&run.stdout)?,
        [
            ("box".into(), "check".into()),
            ("station".into(), "ok".into())
        ]
    );

    let config = std::fs::read_to_string(sb.path("home/.ssh/config"))?;
    #[cfg(unix)]
    assert!(sb.path("home/.ssh/config").is_symlink());
    assert!(
        config.starts_with("Host github.com\n  User git\n"),
        "{config}"
    );
    assert_eq!(config.matches("# >>> bn tailnet ").count(), 2, "{config}");
    assert!(
        config.contains("Host station\n  HostName station.example.ts.net\n"),
        "{config}"
    );
    assert!(!config.contains("phone"), "{config}");
    assert_eq!(
        std::fs::read_to_string(sb.path("home/.ssh/bn_tailnet_known_hosts"))?,
        "box.example.ts.net ssh-ed25519 AAAAbox\nstation.example.ts.net ssh-ed25519 AAAAstation\n"
    );
    let recorded = std::fs::read_to_string(sb.path("home/.cache/bn/tailnet.status"))?;
    assert!(
        recorded.contains("station ok ") && recorded.contains("box check "),
        "{recorded}"
    );

    sb.workspan(["machine", "tailnet", "--sync", "--json"])?
        .expect_success()?;
    assert_eq!(
        std::fs::read_to_string(sb.path("home/.ssh/config"))?,
        config
    );

    // box leaves the tailnet: its block goes, the rest stays.
    std::fs::write(sb.path("tailscale-status.json"), status(false))?;
    sb.workspan(["machine", "tailnet", "--sync", "--json"])?
        .expect_success()?;
    let after = std::fs::read_to_string(sb.path("home/.ssh/config"))?;
    assert!(
        !after.contains("bn tailnet box") && after.contains("bn tailnet station"),
        "{after}"
    );
    let damaged = format!("{after}# >>> bn tailnet old >>>\nHost keep-me\n");
    std::fs::write(sb.path("home/.ssh/config"), &damaged)?;
    let rejected = sb.workspan(["machine", "tailnet", "--sync"])?;
    assert_ne!(rejected.code, Some(0));
    assert_eq!(
        std::fs::read_to_string(sb.path("home/.ssh/config"))?,
        damaged
    );
    Ok(())
}
