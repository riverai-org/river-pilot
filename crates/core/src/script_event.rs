//! Events a script on this machine posts into a thread with
//! `river-pilot daemon send`: the peer events `warp send` delivers between
//! threads, from a sender that is not a thread and carries no user
//! authorization.

use anyhow::{Result, bail};
use serde_json::{Value, json};

use crate::{app::Core, delegation::PeerKind, model::Placement};

/// The sender of an event a script posted, or the prefix of
/// `script:<label>` when it named itself. Never a thread id.
pub const SENDER: &str = "script";

const MAX_LABEL: usize = 64;

/// The peer-event sender for a script that names itself `label`.
pub fn sender(label: Option<&str>) -> Result<String> {
    let Some(label) = label else {
        return Ok(SENDER.to_owned());
    };
    if label.is_empty()
        || label.len() > MAX_LABEL
        || !label
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '@'))
    {
        bail!(
            "--from must be 1 to {MAX_LABEL} letters, digits, '-', '_', '.', or '@'; got {label:?}"
        );
    }
    Ok(format!("{SENDER}:{label}"))
}

/// Posts `text` into `recipient`'s peer inbox from the script `label`, the
/// way `warp send` posts a message or blocker, and wakes the thread for it.
/// A thread this daemon holds a replica of gets it through the peer outbox,
/// once its host's link is up.
pub fn post(
    core: &Core,
    recipient: &str,
    label: Option<&str>,
    kind: PeerKind,
    text: &str,
) -> Result<Value> {
    if !matches!(kind, PeerKind::Message | PeerKind::Blocker) {
        bail!("A script sends a message or a blocker");
    }
    let from = sender(label)?;
    let (event, forwarded) = {
        let mut store = core.state.store.lock();
        let Some(thread) = store.find_thread(recipient)? else {
            bail!(
                "No thread {recipient} on this host. Send to a thread this host's River Pilot owns or shows from a linked host, by its full id."
            );
        };
        if thread.placement == Placement::Retired {
            bail!(
                "Thread {recipient} is retired, so nothing would read the event. Restore it in River Pilot or send to another thread."
            );
        }
        let forwarded = (!store.owns(&thread)).then(|| thread.host.clone());
        let event = store.post_peer(recipient, &from, None, kind, text)?;
        (event, forwarded)
    };
    crate::delegation::emit_peers(core, recipient, std::slice::from_ref(&event));
    core.state.agent.wake_peer(core, recipient)?;
    let mut result = json!({
        "thread": recipient,
        "event": event.id,
        "from": from,
        "kind": kind,
    });
    if let Some(host) = forwarded {
        result["forwardedTo"] = json!(host);
        result["note"] = json!(
            "The thread lives on a linked host; the event is queued for it and delivered when that host's link is up."
        );
    }
    Ok(result)
}
