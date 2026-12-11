use crate::*;

/// Agent hooks, fed a Claude or Copilot payload on stdin. Run by the config/workflow/bin shims.
#[derive(Subcommand, Debug)]
pub(crate) enum HookCmd {
    /// Deny destructive git commands and unnamed tmux sessions (PreToolUse / preToolUse).
    GuardGit,
    /// A hook this binary does not know yet: do nothing and exit 0, so a newer settings file never
    /// blocks a tool call on an older binary.
    #[command(external_subcommand)]
    Unknown(#[allow(dead_code)] Vec<String>),
}
