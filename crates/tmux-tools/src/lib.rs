//! Standalone tmux tools that work with or without workspan. Each module backs a small binary in
//! `src/bin/`; workspan also calls them in-process for its own `workspan tmux-*` subcommands.

pub mod git_seg;
pub mod selection;
