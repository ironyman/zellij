//! Zellij Remote: links Zellij (its AI tasks, Claude sessions and panes) with the Zellij Remote
//! mobile and Pebble apps, end to end encrypted, directly (TCP hole punching) when it can and
//! through the server otherwise. See remote/README.md and remote/docs/PROTOCOL.md.

pub mod crypto;
pub mod pairing;
pub mod punch;
pub mod wire;
pub mod device;
pub mod link;
pub mod forward;

#[cfg(feature = "host")]
pub mod host;
