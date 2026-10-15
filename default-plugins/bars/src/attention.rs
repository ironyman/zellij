//! Tabs that need attention (`TabInfo::needs_attention`, eg. an AI agent in one of their panes
//! finished) blink orange in the tab bar until they are switched to: while any does, a timer
//! flips the blink every `BLINK_SECONDS` and renders the bars again.

use std::sync::atomic::{AtomicBool, Ordering};
use zellij_tile::prelude::*;

const BLINK_SECONDS: f64 = 0.5;
// timers cannot be told apart but by how long they took: the bars' other timer (that hides the
// hint text) takes 5 seconds
const MAX_BLINK_TIMER_SECONDS: f64 = 2.5;

// (read where the tabs are drawn, which is far from the plugin's state)
static IS_LIT: AtomicBool = AtomicBool::new(true);

#[derive(Debug, Default)]
pub struct AttentionBlink {
    is_needed: bool,
    timer_is_set: bool,
    // (the tab bar subscribes to timers, but not every bar does)
    is_subscribed: bool,
}

impl AttentionBlink {
    pub fn tabs_updated(&mut self, tabs: &[TabInfo]) {
        self.is_needed = tabs.iter().any(|tab| tab.needs_attention);
        if self.is_needed && !self.timer_is_set {
            IS_LIT.store(true, Ordering::Relaxed);
            self.set_timer();
        }
    }
    pub fn is_blink_timer(elapsed: f64) -> bool {
        elapsed < MAX_BLINK_TIMER_SECONDS
    }
    /// The blink timer went off. Returns whether the bars should render.
    pub fn tick(&mut self) -> bool {
        self.timer_is_set = false;
        if !self.is_needed {
            return false;
        }
        IS_LIT.fetch_xor(true, Ordering::Relaxed);
        self.set_timer();
        true
    }
    fn set_timer(&mut self) {
        if !self.is_subscribed {
            subscribe(&[EventType::Timer]);
            self.is_subscribed = true;
        }
        set_timeout(BLINK_SECONDS);
        self.timer_is_set = true;
    }
}

/// The colors of a tab (foreground, background), blinking if it needs attention: orange (the color
/// the system meters warn in) behind its name, then its name in orange.
pub fn tab_colors(
    tab: &TabInfo,
    palette: &Styling,
    foreground: PaletteColor,
    background: PaletteColor,
) -> (PaletteColor, PaletteColor) {
    if !tab.needs_attention || tab.active {
        return (foreground, background);
    }
    let orange = palette.text_unselected.emphasis_0;
    if IS_LIT.load(Ordering::Relaxed) {
        (palette.text_unselected.background, orange)
    } else {
        (orange, background)
    }
}
