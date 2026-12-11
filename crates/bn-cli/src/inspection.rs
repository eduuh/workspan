use crate::*;

enum ReadCommand {
    Version,
    StateDir,
    Discover(Vec<String>),
    Plan(Option<PlanCmd>),
    Timeline(bn_core::cmds::TimelineRead),
}

fn classify(cli: &Cli) -> Option<ReadCommand> {
    if cli.eduuhexperiment {
        return None;
    }
    if cli.state_dir {
        return cli.command.is_none().then_some(ReadCommand::StateDir);
    }
    match &cli.command {
        Some(Command::Misc(CmdMisc::Version)) => Some(ReadCommand::Version),
        None => Some(ReadCommand::Discover(Vec::new())),
        Some(Command::Coord(CmdCoord::Discover { task })) => {
            Some(ReadCommand::Discover(task.clone()))
        }
        Some(Command::Planning(CmdPlanning::Plan { action })) => match action {
            None => Some(ReadCommand::Plan(None)),
            Some(PlanCmd::Status) => Some(ReadCommand::Plan(Some(PlanCmd::Status))),
            Some(PlanCmd::Next) => Some(ReadCommand::Plan(Some(PlanCmd::Next))),
            _ => None,
        },
        Some(Command::Staff(CmdStaff::Cmd {
            name: Some(name),
            args,
            new: None,
            which: false,
            pick: false,
            ..
        })) if name == "runs" => {
            bn_core::cmds::TimelineRead::parse(args).map(ReadCommand::Timeline)
        }
        _ => None,
    }
}

pub(crate) fn state_dir(cfg: &Config) -> std::path::PathBuf {
    std::env::var_os("BN_STATE_DIR")
        .filter(|value| !value.is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| cfg.state_dir())
}

pub(crate) fn run(cli: Cli) {
    let command = classify(&cli).unwrap_or_else(|| {
        refuse_json(
            cli.json,
            "inspect",
            "inspection_not_supported",
            "This command or option is not audited for --inspect; nothing was run",
        )
    });
    let command = match command {
        ReadCommand::Version => {
            println!("{}", version::render(cli.json));
            return;
        }
        ReadCommand::Timeline(read) => {
            std::process::exit(cmd::user_cmd::emit_inspected_timeline(read, cli.json));
        }
        other => other,
    };
    let cfg = Config::load_passive().unwrap_or_else(|error| {
        let code = if error.kind() == std::io::ErrorKind::Unsupported {
            "inspection_requires_migration"
        } else {
            "inspection_unavailable"
        };
        fail_json(cli.json, "inspect", code, &error.to_string())
    });
    match command {
        ReadCommand::StateDir => {
            let dir = state_dir(&cfg);
            if cli.json {
                json_ok("state-dir", path_json_data(&dir));
            } else {
                println!("{}", dir.display());
            }
        }
        ReadCommand::Discover(task) => cmd::discover::emit_inspected(&cfg, &task, cli.json),
        ReadCommand::Plan(action) => cmd::plan::emit_plan(&cfg, action, cli.json),
        ReadCommand::Version | ReadCommand::Timeline(_) => unreachable!(),
    }
}

#[cfg(test)]
mod inspection_tests {
    use super::*;

    fn parse(args: &[&str]) -> Cli {
        let args = std::iter::once("workspan")
            .chain(args.iter().copied())
            .map(std::ffi::OsString::from)
            .collect();
        let regroup::Plan::Parse(args) = regroup::plan(args) else {
            panic!("expected command");
        };
        regroup::command()
            .try_get_matches_from(args)
            .and_then(|matches| <Cli as clap::FromArgMatches>::from_arg_matches(&matches))
            .unwrap()
    }

    #[test]
    fn inspection_is_variant_specific_and_preserves_grouping_and_child_arguments() {
        for (args, allowed) in [
            (vec!["--inspect", "--json", "version"], true),
            (vec!["plan", "next", "--inspect"], true),
            (vec!["--inspect", "plan", "path"], false),
            (vec!["--inspect", "plan", "check", "1"], false),
            (vec!["--inspect", "task", "add", "unsafe"], false),
            (vec!["--inspect", "cron", "register"], false),
            (
                vec!["--inspect", "machine", "connect", "--read-only"],
                false,
            ),
            (vec!["--json", "--inspect", "tmux", "status"], false),
            (vec!["tmux", "--inspect", "status"], false),
            (vec!["--inspect", "cmd", "runs", "--json"], false),
            (
                vec![
                    "cmd",
                    "runs",
                    "--timeline",
                    "fixture",
                    "--inspect",
                    "--json",
                ],
                true,
            ),
            (
                vec!["--inspect", "--state-dir", "task", "add", "unsafe"],
                false,
            ),
        ] {
            let cli = parse(&args);
            assert!(cli.inspect, "{args:?}");
            assert_eq!(classify(&cli).is_some(), allowed, "{args:?}");
        }
        let cli = parse(&["machine", "connect", "--read-only"]);
        assert!(!cli.inspect);
        assert!(matches!(
            cli.command,
            Some(Command::Automation(CmdAutomation::Connect {
                read_only: true,
                ..
            }))
        ));
        let cli = parse(&["build", "example", "--", "--inspect"]);
        assert!(!cli.inspect);
        assert!(matches!(
            cli.command,
            Some(Command::Misc(CmdMisc::Build { argv, .. })) if argv == ["--inspect"]
        ));
    }
}
