//! The "Inbox" page: what is waiting for the user, across the tabs: the panes that need them (an
//! AI agent asking for permission, a prompt), the commands or agents that failed or finished and
//! haven't been looked at. Going to a pane takes it off the list (it is seen); Ctrl x mutes it.
//! Docked (see docs/DOCKS.md), it is a to-do list that stays in view.

use zellij_tile::prelude::*;
use zellij_utils::attention::AttentionStatus;

use crate::pickers::{Item, Target};

/// How urgent a status is: the inbox lists the most urgent first. `None`: not in the inbox.
fn urgency(status: AttentionStatus) -> Option<u8> {
    match status {
        AttentionStatus::NeedsYou => Some(0),
        AttentionStatus::Failed => Some(1),
        AttentionStatus::Done => Some(2),
        _ => None,
    }
}

/// Whether a pane is waiting for the user: it needs them (even if seen, until it doesn't), or it
/// failed or finished and wasn't looked at since.
pub fn is_waiting(pane: &PaneInfo) -> bool {
    if pane.attention.is_muted() || pane.exited && pane.attention.status != AttentionStatus::Failed
    {
        return false;
    }
    match pane.attention.effective_status() {
        AttentionStatus::NeedsYou => true,
        AttentionStatus::Failed | AttentionStatus::Done => !pane.attention.seen,
        _ => false,
    }
}

/// The page's rows: the panes waiting for the user, most urgent first, then the latest first.
/// `now_ms` is the time the attention times are compared with; `is_hidden` leaves panes out (eg.
/// the palette's).
pub fn items(
    tabs: &[TabInfo],
    pane_manifest: &PaneManifest,
    now_ms: u64,
    is_hidden: impl Fn(&PaneInfo) -> bool,
) -> Vec<Item> {
    let mut waiting: Vec<(u8, u64, Item)> = vec![];
    for (position, panes) in &pane_manifest.panes {
        let tab_name = tabs
            .iter()
            .find(|tab| tab.position == *position)
            .map(|tab| tab.name.clone())
            .unwrap_or_default();
        for pane in panes {
            if is_hidden(pane) || !pane.is_selectable || !is_waiting(pane) {
                continue;
            }
            let status = pane.attention.effective_status();
            let Some(urgency) = urgency(status) else {
                continue;
            };
            let what = if pane.attention.text.is_empty() {
                describe(status).to_owned()
            } else {
                pane.attention.text.clone()
            };
            let pane_id = if pane.is_plugin {
                PaneId::Plugin(pane.id)
            } else {
                PaneId::Terminal(pane.id)
            };
            waiting.push((
                urgency,
                pane.attention.changed_ms,
                Item {
                    label: format!("{} {}", status.symbol(), pane.title),
                    detail: format!("{} · {}", what, tab_name),
                    badge: ago(now_ms, pane.attention.changed_ms),
                    target: Target::Pane(pane_id),
                    more: vec![],
                },
            ));
        }
    }
    waiting.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(&a.1)));
    waiting.into_iter().map(|(_, _, item)| item).collect()
}

fn describe(status: AttentionStatus) -> &'static str {
    match status {
        AttentionStatus::NeedsYou => "needs you",
        AttentionStatus::Failed => "failed",
        AttentionStatus::Done => "done",
        _ => "",
    }
}

/// How long ago, shortly: "now", "5m", "2h", "3d".
pub fn ago(now_ms: u64, then_ms: u64) -> String {
    if then_ms == 0 {
        return String::new();
    }
    let seconds = now_ms.saturating_sub(then_ms) / 1000;
    match seconds {
        0..=59 => "now".to_owned(),
        60..=3599 => format!("{}m", seconds / 60),
        3600..=86399 => format!("{}h", seconds / 3600),
        _ => format!("{}d", seconds / 86400),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pane(id: u32, status: AttentionStatus, seen: bool, changed_ms: u64) -> PaneInfo {
        let mut pane = PaneInfo {
            id,
            title: format!("pane {}", id),
            is_selectable: true,
            ..Default::default()
        };
        pane.attention.status = status;
        pane.attention.seen = seen;
        pane.attention.changed_ms = changed_ms;
        pane
    }

    #[test]
    fn the_inbox_lists_what_waits_for_the_user_most_urgent_first() {
        let mut manifest = PaneManifest::default();
        manifest.panes.insert(
            0,
            vec![
                pane(1, AttentionStatus::Done, false, 5_000),
                pane(2, AttentionStatus::NeedsYou, true, 1_000),
                pane(3, AttentionStatus::Failed, false, 2_000),
                // seen: no longer waiting
                pane(4, AttentionStatus::Done, true, 9_000),
                pane(5, AttentionStatus::Working, false, 9_000),
                pane(6, AttentionStatus::Done, false, 8_000),
            ],
        );
        let tabs = vec![TabInfo {
            position: 0,
            name: "work".to_owned(),
            ..Default::default()
        }];
        let items = items(&tabs, &manifest, 70_000, |_| false);
        let targets: Vec<Target> = items.iter().map(|item| item.target.clone()).collect();
        assert_eq!(
            targets,
            vec![
                Target::Pane(PaneId::Terminal(2)),
                Target::Pane(PaneId::Terminal(3)),
                Target::Pane(PaneId::Terminal(6)),
                Target::Pane(PaneId::Terminal(1)),
            ]
        );
        assert_eq!(items[0].detail, "needs you · work");
        assert_eq!(items[0].badge, "1m");
    }
}
