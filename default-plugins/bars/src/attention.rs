//! Tabs that need attention (`TabInfo::needs_attention`, eg. an AI agent in one of their panes
//! finished) blink in the tab bar until they are switched to, with the "blink"
//! `tab_attention_style`: while any does, a timer (see `crate::timers`) flips the blink every
//! `BLINK_SECONDS` and renders the bars again. With "markers", the tab bar shows the markers of
//! the attention system instead (see `crate::tab_marker`).

use std::sync::atomic::{AtomicBool, Ordering};
use zellij_tile::prelude::*;

pub const BLINK_SECONDS: f64 = 0.5;

// (read where the tabs are drawn, which is far from the plugin's state)
static IS_LIT: AtomicBool = AtomicBool::new(true);

/// Whether `mode_info` asks for blinking tabs rather than attention markers (when the option is
/// not known, as the attention system does).
pub fn blinks(mode_info: &ModeInfo) -> bool {
    mode_info.tab_attention_style.as_deref() == Some("blink")
}

#[derive(Debug, Default)]
pub struct AttentionBlink {
    enabled: bool,
    any_tab_needs_it: bool,
    timer_is_set: bool,
    // (the tab bar subscribes to timers, but not every bar does)
    is_subscribed: bool,
}

impl AttentionBlink {
    /// Returns whether a blink timer should be started.
    pub fn mode_updated(&mut self, mode_info: &ModeInfo) -> bool {
        self.enabled = blinks(mode_info);
        self.arm_if_needed()
    }
    /// Returns whether a blink timer should be started.
    pub fn tabs_updated(&mut self, tabs: &[TabInfo]) -> bool {
        self.any_tab_needs_it = tabs.iter().any(|tab| tab.needs_attention);
        self.arm_if_needed()
    }
    fn is_needed(&self) -> bool {
        self.enabled && self.any_tab_needs_it
    }
    fn arm_if_needed(&mut self) -> bool {
        if self.is_needed() && !self.timer_is_set {
            IS_LIT.store(true, Ordering::Relaxed);
            self.arm();
            true
        } else {
            false
        }
    }
    /// The blink timer went off. Returns whether the bars should render (and a new timer be
    /// started).
    pub fn tick(&mut self) -> bool {
        self.timer_is_set = false;
        if !self.is_needed() {
            return false;
        }
        IS_LIT.fetch_xor(true, Ordering::Relaxed);
        self.arm();
        true
    }
    fn arm(&mut self) {
        if !self.is_subscribed {
            #[cfg(not(test))]
            subscribe(&[EventType::Timer]);
            self.is_subscribed = true;
        }
        self.timer_is_set = true;
    }
}

/// How a tab blinks right now, if it does: `Some(true)` while lit.
pub fn blink_of(tab: &TabInfo, blink: bool) -> Option<bool> {
    if blink && tab.needs_attention && !tab.active {
        Some(IS_LIT.load(Ordering::Relaxed))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mode_info(style: Option<&str>) -> ModeInfo {
        ModeInfo {
            tab_attention_style: style.map(|s| s.to_owned()),
            ..Default::default()
        }
    }

    fn tab(needs_attention: bool, active: bool) -> TabInfo {
        TabInfo {
            needs_attention,
            active,
            ..Default::default()
        }
    }

    #[test]
    fn only_the_blink_style_blinks() {
        assert!(blinks(&mode_info(Some("blink"))));
        assert!(!blinks(&mode_info(Some("markers"))));
        assert!(!blinks(&mode_info(None)));
        assert!(blink_of(&tab(true, false), true).is_some());
        assert_eq!(blink_of(&tab(true, false), false), None);
        // the active tab does not blink (it is being looked at)
        assert_eq!(blink_of(&tab(true, true), true), None);
        assert_eq!(blink_of(&tab(false, false), true), None);
    }

    #[test]
    fn the_timer_runs_only_while_a_tab_needs_attention_with_the_blink_style() {
        let mut blink = AttentionBlink::default();
        assert!(!blink.tabs_updated(&[tab(true, false)]));
        assert!(blink.mode_updated(&mode_info(Some("blink"))));
        // already set
        assert!(!blink.tabs_updated(&[tab(true, false)]));
        assert!(blink.tick());
        blink.tabs_updated(&[tab(false, false)]);
        assert!(!blink.tick());
        // switching to markers stops it
        blink.tabs_updated(&[tab(true, false)]);
        blink.mode_updated(&mode_info(Some("markers")));
        assert!(!blink.tick());
    }
}
