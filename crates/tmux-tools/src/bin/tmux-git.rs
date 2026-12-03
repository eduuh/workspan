//! `tmux-git [--refresh] [path]` — print the git status segment for `path` (default: cwd).
//! See [`tmux_tools::git_seg`].

use tmux_tools::git_seg::{emit, Reexec};

fn main() {
    let mut refresh = false;
    let mut path = None;
    for arg in std::env::args().skip(1) {
        match arg.as_str() {
            "--refresh" => refresh = true,
            "-h" | "--help" => {
                println!("usage: tmux-git [--refresh] [path]");
                return;
            }
            _ => path = Some(arg),
        }
    }
    let reexec = Reexec {
        exe_stem: "tmux-git",
        subcommand: &[],
    };
    emit(path, refresh, &reexec);
}
