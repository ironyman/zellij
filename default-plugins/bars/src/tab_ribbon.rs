use crate::tab_marker::TabMarker;
use zellij_tile::graphemes;
use zellij_tile::prelude::*;

pub(crate) fn fit_tab_text(text: String, max_width: usize) -> String {
    if max_width == 0 || graphemes::display_width(&text) <= max_width {
        text
    } else {
        graphemes::truncate_end(&text, max_width, "…").into_owned()
    }
}

fn shown_players(focused_client_slots: &[usize]) -> Vec<usize> {
    focused_client_slots
        .iter()
        .copied()
        .filter(|slot| client_slot_to_colors(*slot, MultiplayerColors::default()).is_some())
        .collect()
}

/// What our options change in how a tab is drawn.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TabOptions {
    /// `compact_tabs`: the tabs other than the active one show only their number
    pub compact: bool,
    /// `tab_attention_style` "blink": tabs that need attention blink, without attention markers
    pub blink: bool,
}

impl TabOptions {
    pub fn of(mode_info: &ModeInfo) -> Self {
        TabOptions {
            compact: mode_info.compact_tabs == Some(true),
            blink: crate::attention::blinks(mode_info),
        }
    }
    /// The text of `tab` (its name, or `tabname` while being renamed), and its marker.
    pub fn text_and_marker(
        &self,
        mut tabname: String,
        tab: &TabInfo,
        arrow_fonts: bool,
    ) -> (String, Option<TabMarker>) {
        if self.compact && !tab.active {
            // only the number
            tabname = (tab.position + 1).to_string();
        } else if tab.is_fullscreen_active {
            tabname.push_str(" (FULLSCREEN)");
        } else if tab.is_sync_panes_active {
            tabname.push_str(" (SYNC)");
        }
        let marker = if self.blink {
            None
        } else {
            TabMarker::for_tab(tab, arrow_fonts)
        };
        (tabname, marker)
    }
}

pub struct TabLook {
    pub is_alternate_tab: bool,
    pub is_hovered: bool,
    pub is_dragged: bool,
    pub dimmed: bool,
    pub separator_width: usize,
    pub max_width: usize,
    /// blinking because it needs attention (see `crate::attention`): `Some(true)` while lit
    pub attention_blink: Option<bool>,
}

pub fn tab_ribbon(
    text: String,
    tab: &TabInfo,
    look: TabLook,
    marker: Option<TabMarker>,
) -> (String, usize) {
    let focused_clients = tab.other_focused_client_slots.as_slice();
    let players = shown_players(focused_clients);
    let on_hover_fill = !tab.active && (look.is_hovered || look.is_alternate_tab);
    let cursor_len = if focused_clients.is_empty() {
        0
    } else {
        players.len() + 2
    };
    let marker_len = marker.as_ref().map(|marker| marker.width()).unwrap_or(0);
    let decoration_len = (look.separator_width * 2) + 2 + cursor_len + marker_len;
    let text = fit_tab_text(text, look.max_width.saturating_sub(decoration_len));
    let tab_text_len = graphemes::display_width(&text) + decoration_len;

    let mut content = format!(" {} ", text);
    let text_range = 0..content.chars().count();
    let marker_range = match marker {
        Some(marker) => {
            let start = content.chars().count();
            content.push_str(&format!("{} ", marker.symbol));
            start..content.chars().count()
        },
        None => 0..0,
    };
    let mut bracket_indices = vec![];
    let mut player_indices = vec![];
    if !focused_clients.is_empty() {
        bracket_indices.push(content.chars().count());
        content.push('[');
        for player in &players {
            player_indices.push((*player, content.chars().count()));
            content.push(' ');
        }
        bracket_indices.push(content.chars().count());
        content.push(']');
    }

    let mut ribbon = Text::from(content).unpadded();
    if !look.dimmed {
        if tab.active {
            ribbon = ribbon.selected();
        } else if on_hover_fill {
            ribbon = ribbon.hovered();
        }
    }
    let flashing = tab.is_flashing_bell && !look.dimmed;
    if flashing {
        ribbon = ribbon
            .color_range(3, text_range.clone())
            .color_indices(3, bracket_indices.clone())
            .color_range(3, marker_range.clone());
    }
    if !look.dimmed {
        match look.attention_blink {
            Some(true) => ribbon = ribbon.selected().color_range(0, text_range.clone()),
            Some(false) => ribbon = ribbon.color_range(0, text_range.clone()),
            None => {},
        }
    }
    if look.dimmed {
        ribbon = ribbon
            .unbold_range(text_range.clone())
            .unbold_indices(bracket_indices.clone());
    }
    if look.dimmed || look.is_dragged {
        ribbon = ribbon
            .italic_range(text_range)
            .italic_indices(bracket_indices);
    }
    if let Some(marker) = marker {
        ribbon = marker.decorate(ribbon, marker_range);
    }
    for (player, index) in player_indices {
        ribbon = ribbon
            .player_color_indices(player, vec![index])
            .unbold_indices(vec![index]);
    }
    (serialize_ribbon(&ribbon), tab_text_len)
}
