//! Standalone tmux tools that work with or without workspan. Each module backs a small binary in
//! `src/bin/`; workspan also calls them in-process for its own `workspan tmux-*` subcommands.

pub mod git_seg;
pub mod selection;

#[cfg(unix)]
pub mod bindings;
#[cfg(unix)]
pub mod clipboard;
#[cfg(unix)]
pub mod extract;
#[cfg(unix)]
pub mod layout;
#[cfg(unix)]
pub mod logging;
#[cfg(unix)]
mod pane;
