//! The CLI's one-liner into the notification policy gate ([`crate::notify::policy`]).
//!
//! The raw toast backend is `pub(crate)` inside `bn-core`, so every desktop notification in the
//! CLI comes through here. A call site's whole job is to declare *intent* — how loud this is
//! ([`Class`]) and the stable identity of the condition (the key) — and the gate decides whether
//! it is worth interrupting for. See the module docs on [`crate::notify::policy`] for why.
//!
//! Keys name the **condition**, not the observation: `orchestrate:bn/feat-x:question`, not
//! `orchestrate:bn/feat-x:question:<timestamp>`. A key that embeds the moment can never dedup,
//! which is the bug that had a parked lane re-toasting every fifteen seconds.

pub use crate::notify::policy::Class;
use crate::notify::policy::{deliver, Notification};

/// Offer one notification to the gate. Returns whether it actually reached the screen — almost no
/// caller cares (a toast is best-effort), so most sites discard it.
pub fn toast(class: Class, key: &str, source: &str, title: &str, body: &str) -> bool {
    let n = Notification::new(class, key, source, title, body);
    deliver(&n, crate::util::now_epoch_secs()).sent()
}

/// [`toast`] for a notification a human explicitly asked for with a flag — see
/// [`crate::notify::policy::Notification::user_requested`].
pub fn toast_requested(
    class: Class,
    key: &str,
    source: &str,
    title: &str,
    body: &str,
) -> bool {
    let n = Notification::new(class, key, source, title, body).requested();
    deliver(&n, crate::util::now_epoch_secs()).sent()
}
