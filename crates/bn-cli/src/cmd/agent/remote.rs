//! One short setup request owns checkout and launch. Only the separate view reconnects.

mod launch;
mod peer;

pub(super) use launch::launch_args;
pub(crate) use launch::run;
pub(crate) use peer::serve;

use bn_core::worker::transport::{RealSshRunner, SshRun, SshRunner};
use serde::{Deserialize, Serialize};
use std::io::{self, Error};
use std::path::PathBuf;
use std::time::Duration;

const REQUEST_LIMIT: usize = 1024 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Target {
    root: PathBuf,
    repo: String,
    branch: String,
}

impl Target {
    fn new(cfg: &crate::Config, host: &str, repo: &str, branch: &str) -> Self {
        let root = cfg
            .hosts
            .get(host)
            .and_then(|entry| entry.repo_root.as_ref())
            .map(PathBuf::from)
            .unwrap_or_else(|| cfg.worktree_dir.clone());
        Self {
            root,
            repo: repo.into(),
            branch: branch.into(),
        }
    }

    fn window(&self) -> String {
        bn_core::orchestrate::tmux_window_name(&self.branch)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    Launch {
        target: Target,
        launch: Box<launch::Launch>,
    },
    Editor {
        target: Target,
    },
    EditorAlive {
        socket: String,
    },
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Started {
    Started,
    Running,
}

#[derive(Debug, Serialize, Deserialize)]
enum Reply {
    Agent(Started),
    Editor(String),
    Alive(bool),
}

type Response = Result<Reply, String>;

fn request(ssh: &dyn SshRunner, host: &str, request: Request) -> io::Result<Reply> {
    if !super::safe_ssh_host(host) {
        return Err(Error::other("invalid ssh host alias"));
    }
    let payload = serde_json::to_vec(&request)?;
    if payload.len() > REQUEST_LIMIT {
        return Err(Error::other("oversized remote-v1 request"));
    }
    let mut args = vec!["-T".to_owned(), "-oStrictHostKeyChecking=yes".into()];
    args.extend(
        super::shared_ssh(host, 15)
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned()),
    );
    args.push(format!(
        "{} workspan agent remote-v1",
        super::mesh::REMOTE_PATH
    ));
    match ssh.run(&args, Some(&payload), Duration::from_secs(90)) {
        SshRun::SpawnFailed(e) => Err(Error::other(format!("ssh: {e}"))),
        SshRun::Spawned {
            status: Some(0),
            stdout,
            ..
        } => serde_json::from_str::<Response>(stdout.lines().last().unwrap_or_default())
            .map_err(|_| Error::other("invalid remote-v1 reply; check the peer before retrying"))?
            .map_err(Error::other),
        SshRun::Spawned {
            status: None | Some(255),
            ..
        } => Err(Error::other(
            "ssh failed; outcome unknown, check the peer before retrying",
        )),
        _ => Err(Error::other(
            "peer unavailable or does not support agent remote-v1; upgrade workspan there",
        )),
    }
}

pub(super) fn start(
    cfg: &crate::Config,
    host: &str,
    repo: &str,
    branch: &str,
    launch: &launch::Launch,
) -> Started {
    crate::harness_dispatch::refuse_if_agents_paused(false, "agent launch --host");
    if !super::safe_ssh_host(host) {
        eprintln!("workspan agent launch: '{host}' is not an ssh host alias");
        std::process::exit(2);
    }
    let target = Target::new(cfg, host, repo, branch);
    let window = target.window();
    let op = Request::Launch {
        target,
        launch: Box::new(launch.clone()),
    };
    match request(&RealSshRunner, host, op) {
        Ok(Reply::Agent(Started::Started)) => {
            eprintln!("workspan agent launch: started on {host} in tmux {repo}:{window}; it keeps running if this connection drops");
            Started::Started
        }
        Ok(Reply::Agent(Started::Running)) => {
            eprintln!("workspan agent launch: already running on {host} in tmux {repo}:{window}; attaching");
            Started::Running
        }
        Ok(_) => crate::fail("workspan agent launch: unexpected remote-v1 reply"),
        Err(why) => crate::fail(&format!("workspan agent launch: {host}: {why}")),
    }
}

pub(crate) fn editor_socket(
    cfg: &crate::Config,
    host: &str,
    repo: &str,
    branch: &str,
) -> io::Result<String> {
    let target = Target::new(cfg, host, repo, branch);
    match request(&RealSshRunner, host, Request::Editor { target })? {
        Reply::Editor(socket) if valid_socket(&socket) => Ok(socket),
        _ => Err(Error::other("invalid remote-v1 editor socket")),
    }
}

pub(crate) fn editor_alive(host: &str, socket: &str) -> bool {
    let op = Request::EditorAlive {
        socket: socket.into(),
    };
    matches!(request(&RealSshRunner, host, op), Ok(Reply::Alive(true)))
}

pub(crate) fn valid_socket(socket: &str) -> bool {
    socket.starts_with('/') && !socket.contains(':') && !socket.chars().any(char::is_control)
}

pub(crate) fn attach(host: &str, repo: &str, branch: &str) -> ! {
    let target = format!(
        "{}:{}",
        repo.replace('.', "_"),
        bn_core::orchestrate::tmux_window_name(branch)
    );
    crate::connect::attach_agent(host, &target)
}

/// The pane on `host` that a window target should type into: its agent pane when the window also
/// holds an editor or a shell (see `bn_core::agent::pick_agent_pane`), else the window itself.
pub(crate) fn agent_pane(host: &str, window: &str) -> String {
    let fmt = "#{pane_id}\t#{pane_current_command}\t#{pane_active}";
    super::shared_ssh(host, 10)
        .arg(format!(
            "{} tmux list-panes -t {} -F {}",
            super::mesh::REMOTE_PATH,
            crate::wt::shq(window),
            crate::wt::shq(fmt)
        ))
        .stdin(std::process::Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .filter(|rows| rows.lines().count() > 1)
        .and_then(|rows| bn_core::agent::pick_agent_pane(&rows))
        .unwrap_or_else(|| window.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use bn_core::worker::transport::FakeSshRunner;

    #[test]
    fn lost_ack_never_replays_launch_or_exposes_seed_in_ssh_argv() {
        let ssh = FakeSshRunner::new(vec![SshRun::Spawned {
            status: Some(255),
            stdout: String::new(),
            stderr: "connection lost".into(),
        }]);
        let plan = super::super::LaunchPlan {
            seed: Some("it's $HOME;\nsecond line".into()),
            yolo_force: false,
            fresh: true,
            session: None,
            resume_session: None,
            resume_prompt: None,
            add_dirs: vec![],
            one_shot: false,
            passthrough: vec!["--model".into(), "sonnet".into()],
        };
        let op = Request::Launch {
            target: Target {
                root: "/projects".into(),
                repo: "example".into(),
                branch: "feat/x".into(),
            },
            launch: Box::new(launch_args(
                super::super::Harness::Claude,
                &plan,
                "generated",
            )),
        };
        let err = request(&ssh, "box", op).unwrap_err();
        assert!(err.to_string().contains("outcome unknown"));
        let calls = ssh.calls.borrow();
        assert_eq!(calls.len(), 1);
        assert!(!calls[0].join(" ").contains("second line"));
        let wire: serde_json::Value =
            serde_json::from_slice(ssh.stdins.borrow()[0].as_ref().unwrap()).unwrap();
        assert_eq!(wire["launch"]["session"], "generated");
        assert_eq!(wire["launch"]["seed"], plan.seed.unwrap());
        assert_eq!(
            wire["launch"]["passthrough"],
            serde_json::json!(plan.passthrough)
        );
    }

    #[test]
    fn only_plain_aliases_reach_ssh() {
        assert!(crate::cmd::agent::safe_ssh_host("cloud-pc-0R6MD"));
        assert!(crate::cmd::agent::safe_ssh_host("edd@box.lan"));
        assert!(!crate::cmd::agent::safe_ssh_host(
            "-oProxyCommand=touch /tmp/x"
        ));
        assert!(!crate::cmd::agent::safe_ssh_host("host;rm"));
        assert!(!crate::cmd::agent::safe_ssh_host(""));
    }
}
