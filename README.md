# Workspan

Move work between projects, agents, and machines.

Workspan is a local development execution layer: manage Git worktrees, launch and steer coding
agents, supervise commands, and move between projects and machines without rebuilding your
workspace every time. Entire captures agent sessions and checkpoints; Workspan handles execution.

## What it does

- **Workspaces.** `workspan wt` manages bare-clone worktrees and warm pools; `workspan tat` opens
  the project/worktree picker.
- **Agents.** `workspan agent launch`, `workspan agent live`, and `workspan agent msg` launch,
  observe, and steer agents. Shared skills and MCP integration configure their tools.
- **Execution.** `workspan build`, `workspan verify`, and scheduled jobs run project commands
  with logs and verification evidence.
- **Machines.** `workspan machine` manages machine access and tunnel discovery.
- **Attention.** `workspan next` gathers actionable work from existing integrations.
- **Session history.** Project setup requires Entire capture with an explicitly approved private
  checkpoint destination. Workspan does not replace Entire or move your code hosting.
- **Dotfiles.** Shipped tmux, Claude, Copilot, and Git configuration live in `config/`.

`workspan --help` lists the command surface. `ws` is the short command alias.
Commands support `--json`.

## Install

From a release:

```sh
curl -fsSL https://raw.githubusercontent.com/eduuh/workspan/main/install.sh | bash
```

Piped, the installer clones the repo to `~/projects/bare/workspan.git` with its `main` worktree at
`~/projects/worktree/workspan/main` (`$WT_ROOT` replaces `~/projects`) and installs from there.

From source (Rust toolchain pinned in `rust-toolchain.toml`):

```sh
workspan wt clone https://github.com/eduuh/workspan
# In the checkout reported by the worktree manager:
./build.sh
```

Workspan runs on macOS, Linux and WSL. It needs `git`; `gh`, `tmux` and `fzf` unlock integrations.
Project onboarding also needs the [Entire CLI](https://docs.entire.com/installation).

## Project setup

Use the `setup-workspan` skill to configure agent tools and the
repository's build/verification commands. It includes required Entire setup.
To configure capture directly, save an approved `github:owner/private-checkpoints` destination in
`~/.config/bn/entire-checkpoint-remote`, then run from the project:

```sh
workspan-setup-entire copilot
# Or: workspan-setup-entire claude
```

The helper verifies the destination is private before enabling capture, writes local settings,
and preserves existing hooks through Entire's setup command. It never imports history or pushes
transcripts during setup. Missing prerequisites and failed privacy checks block onboarding.
See [the setup reference](config/reference/entire-setup.md).

## Compatibility

Workspan was previously named `workspan`. The installer provides `workspan` as the primary entry point
and `ws` as its short alias while keeping `workspan` as an executable compatibility alias.
An existing unrelated `ws` command is never replaced. Set `WORKSPAN_INSTALL_WP=1` during
installation to request an optional `wp` alias; an existing `wp` command is never replaced.

Existing `BN_*` environment variables, `~/.config/bn`, `.bn` project files, worktree paths,
internal crate names, and release
binary names remain compatible. Branch-note commands and MCP tools are retired. Workspan tasks
(file or Forge), task context, plans, and execution state do not require a branch note. Entire
owns session history. Existing historical note files are preserved, not imported or deleted;
existing users do not need to move their configuration or task data. New clones use
`bare/workspan.git` and `worktree/workspan/<branch>`; existing `workspan` clones and active worktrees
stay where they are.

Configuration: [docs/config.md](docs/config.md).
The name overlaps an existing WorkSpan software brand; this project is independent of that company.

## Layout

| Path | What |
|---|---|
| `crates/bn-cli` | CLI and compatibility binary |
| `crates/bn-core` | Shared execution, workspace, task, and integration logic |
| `crates/bn-mcp` | Stdio MCP server |
| `crates/bn-e2e` | Hermetic end-to-end tests |
| `config/` | Shared skills, agents, jobs, tmux configuration and stow packages |

## Security

[SECURITY.md](SECURITY.md).

## License

[MIT](LICENSE)

## Docs

<!-- workspan:blog:start -->
- [Practising the tmux features I keep overlooking](https://eduuh.com/blog/practising-tmux) — Five hands-on exercises for searching terminal output, extracting text, rearranging panes, floating a shell, and recovering earlier copies.
<!-- workspan:blog:end -->
