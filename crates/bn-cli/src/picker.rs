//! Shared helpers for the native fzf popups (`workspan jump`, `workspan tat`, …): paging a command's
//! output and holding a popup open until a key is pressed. The attention picker that used to live
//! here (`workspan doctor --pick`) folded into `workspan jump`, the one list of what needs you.

use std::io::{IsTerminal, Write};
use std::process::{Command, Stdio};

/// Pipe bytes through `$PAGER` (default `less -R`); on a missing pager, print and hold.
/// Shared with the `jump` picker (`workspan jump`'s cron dispatch).
pub(crate) fn page(bytes: &[u8]) {
    let pager = std::env::var("PAGER").unwrap_or_else(|_| "less -R".to_string());
    let mut parts = pager.split_whitespace();
    let prog = parts.next().unwrap_or("less");
    let mut cmd = Command::new(prog);
    cmd.args(parts).stdin(Stdio::piped());
    if let Ok(mut child) = cmd.spawn() {
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(bytes);
        }
        let _ = child.wait();
    } else {
        let _ = std::io::stdout().write_all(bytes);
        hold();
    }
}

/// Keep an interactive popup open until the user dismisses it, so a terminal message stays
/// readable before the `-E` popup tears down. Any of Enter, Escape, or EOF (Ctrl-D) closes it.
/// No-op when stdin isn't a tty (scripted / piped). Shared with `jump`.
pub(crate) fn hold() {
    if !std::io::stdin().is_terminal() {
        return;
    }
    print!("Press Enter or Esc to close…");
    let _ = std::io::stdout().flush();
    #[cfg(unix)]
    {
        // Read raw single bytes so a lone Escape (0x1b) — which never arrives in canonical,
        // line-buffered mode — dismisses the popup, matching fzf's esc:abort. Enter (\n/\r)
        // and EOF (read returns 0) close it too.
        if hold_raw() {
            return;
        }
    }
    let mut buf = String::new();
    let _ = std::io::stdin().read_line(&mut buf);
}

/// A key that should dismiss `hold()`'s "press a key to close" prompt: Enter (`\n`/`\r`) or
/// Escape (`0x1b`). EOF is handled separately by the read returning 0.
#[cfg(unix)]
fn is_dismiss_byte(b: u8) -> bool {
    matches!(b, b'\n' | b'\r' | 0x1b)
}

/// Put the tty in raw mode and block until the user presses Enter, Escape, or sends EOF.
/// Returns `true` once it has handled the keypress (and restored the terminal), or `false`
/// if raw mode couldn't be entered so the caller falls back to line-buffered `read_line`.
#[cfg(unix)]
#[allow(
    unsafe_code,
    reason = "raw terminal input requires the libc termios and read APIs"
)]
fn hold_raw() -> bool {
    use std::os::unix::io::AsRawFd;
    let fd = std::io::stdin().as_raw_fd();
    // SAFETY: termios is a plain C struct we fully initialise via tcgetattr before reading it.
    let mut orig: libc::termios = unsafe { std::mem::zeroed() };
    if unsafe { libc::tcgetattr(fd, &mut orig) } != 0 {
        return false;
    }
    let mut raw = orig;
    raw.c_lflag &= !(libc::ICANON | libc::ECHO);
    raw.c_cc[libc::VMIN] = 1;
    raw.c_cc[libc::VTIME] = 0;
    if unsafe { libc::tcsetattr(fd, libc::TCSANOW, &raw) } != 0 {
        return false;
    }
    let mut byte = [0u8; 1];
    loop {
        let n = unsafe { libc::read(fd, byte.as_mut_ptr() as *mut libc::c_void, 1) };
        if n <= 0 {
            break; // EOF or error
        }
        // Enter (\n \r) or Escape (0x1b) dismiss the popup.
        if is_dismiss_byte(byte[0]) {
            break;
        }
    }
    unsafe { libc::tcsetattr(fd, libc::TCSANOW, &orig) };
    println!();
    true
}
