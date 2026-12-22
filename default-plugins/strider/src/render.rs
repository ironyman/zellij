//! Draws the file manager: the contexts and the folder on top, the listing (in detail mode with
//! each entry's age and size), and a status line - or the prompt, question or keys in its place.

use zellij_tile::prelude::*;

use crate::platform::Platform;
use crate::state::{Entry, Mode, PromptKind, State, Status, CONTEXTS};

const KEYS: &[(&str, &str)] = &[
    ("↑↓ j k  PgUp PgDn  g G", "move"),
    (
        "Enter → l",
        "open: go into a folder, edit a file (back here on quit)",
    ),
    ("← h Bksp", "parent folder"),
    ("e", "edit the file"),
    ("o", "open with the default application"),
    ("t !", "shell in this folder (back here on exit)"),
    ("/", "filter (Enter keeps it, Esc clears it)"),
    ("1 2 3 4", "contexts: four folders at once"),
    (
        "~  -  `  @",
        "home, previous folder, root, where it started",
    ),
    ("Space +", "select (and move down); selections span folders"),
    ("a  A", "select all, invert the selection"),
    ("p  v", "copy, move the selection here"),
    ("x Del", "delete the selection (or the entry), asks first"),
    ("n", "new file (a name ending with / makes a folder)"),
    ("r F2", "rename"),
    ("y", "copy the path(s) to the clipboard"),
    (".", "show hidden files"),
    ("d", "detail: age and size"),
    ("b", "show the contexts row (else the folder is in the title)"),
    ("f", "follow the focused terminal's folder"),
    ("s  S", "sort by name, size, time, extension; reverse"),
    ("F5", "read the folder again"),
    ("Esc", "clear the filter, then the selection, then quit"),
    ("q", "quit"),
];

pub fn render(state: &mut State, rows: usize, cols: usize) {
    state.rows = rows;
    state.cols = cols;
    state.now = now();
    sync_title(state);
    let top = if state.contexts_row {
        render_top(state, cols);
        1
    } else {
        0
    };
    if let Mode::Help { scroll } = state.mode {
        render_help(state, scroll, top, rows, cols);
        return;
    }
    let list_top = top;
    let list_rows = rows.saturating_sub(top + 1);
    state.list_top = list_top;
    state.list_rows = list_rows;
    render_list(state, list_top, list_rows, cols);
    render_bottom(state, rows.saturating_sub(1), cols);
}

/// The folder is in the pane's title while the contexts row is hidden.
fn sync_title(state: &mut State) {
    let title = state.wanted_title();
    if state.title.as_deref() == Some(title.as_str()) {
        return;
    }
    #[cfg(target_family = "wasm")]
    rename_plugin_pane(get_plugin_ids().plugin_id, &title);
    state.title = Some(title);
}

fn render_top(state: &State, cols: usize) {
    let mut line = String::new();
    let mut ranges = vec![];
    for index in 0..CONTEXTS {
        let start = line.chars().count();
        line.push_str(&format!(" {} ", index + 1));
        ranges.push((index, start, start + 3));
    }
    line.push(' ');
    let path_start = line.chars().count();
    let path = if state.in_drives {
        "Drives".to_owned()
    } else {
        state.host_path(state.path())
    };
    let room = cols.saturating_sub(path_start);
    line.push_str(&truncate_start(&path, room));
    let mut text = Text::from(line.clone());
    for (index, start, end) in ranges {
        let context = &state.contexts[index];
        if index == state.active {
            text = text.selected().color_range(3, start..end);
        } else if context.opened {
            text = text.color_range(2, start..end);
        } else {
            text = text.dim_range(start..end);
        }
    }
    text = text.color_range(1, path_start..line.chars().count());
    print_text_with_coordinates(text.opaque(), 0, 0, Some(cols), None);
}

fn render_list(state: &mut State, top: usize, rows: usize, cols: usize) {
    if state.in_drives {
        let drives: Vec<String> = state
            .drives
            .iter()
            .map(|drive| Platform::virtual_root_display_name(drive, state.platform))
            .collect();
        let cursor = state.context().cursor;
        let scroll = scroll_for(cursor, state.context().scroll, rows, drives.len());
        state.contexts[state.active].scroll = scroll;
        for (row, name) in drives.iter().enumerate().skip(scroll).take(rows) {
            let mut text = Text::from(pad(&format!("  {}", name), cols)).color_range(1, ..);
            if row == cursor {
                text = text.selected();
            }
            print_text_with_coordinates(text, 0, top + row - scroll, Some(cols), None);
        }
        if state.loading && drives.is_empty() {
            print_dim("  listing the drives…", top, cols);
        }
        return;
    }
    let visible: Vec<Entry> = state.visible().into_iter().cloned().collect();
    let picking = state.is_picking();
    let count = visible.len() + usize::from(picking);
    let cursor = state.context().cursor;
    let scroll = scroll_for(cursor, state.context().scroll, rows, count);
    state.contexts[state.active].scroll = scroll;
    for row in scroll..(scroll + rows).min(count) {
        let y = top + row - scroll;
        let mut text = if picking && row == 0 {
            let line = pad("  ./  (choose this folder)", cols);
            Text::from(line).color_range(2, 2..4).dim_range(4..)
        } else {
            let entry = &visible[row - usize::from(picking)];
            entry_text(state, entry, cols)
        };
        if row == cursor {
            text = text.selected();
        }
        print_text_with_coordinates(text, 0, y, Some(cols), None);
    }
    if count == 0 {
        let message = if state.loading {
            "  reading…"
        } else if !state.context().filter.is_empty() {
            "  nothing matches the filter"
        } else if !state.show_hidden && !state.entries.is_empty() {
            "  only hidden files (. shows them)"
        } else {
            "  empty folder"
        };
        print_dim(message, top, cols);
    }
}

fn entry_text(state: &State, entry: &Entry, cols: usize) -> Text {
    let selected = state.selection.contains(&state.full_path(entry));
    let marker = if selected { "+" } else { " " };
    let suffix = if entry.is_dir {
        "/"
    } else if entry.is_symlink {
        "@"
    } else {
        ""
    };
    let mut line = format!("{} ", marker);
    if state.detail && cols >= 30 {
        let age = entry
            .modified
            .map(|modified| format_age(state.now.saturating_sub(modified)))
            .unwrap_or_default();
        let size = if entry.is_dir {
            String::new()
        } else {
            format_size(entry.size)
        };
        line.push_str(&format!("{:>4} {:>6}  ", age, size));
    }
    let name_start = line.chars().count();
    line.push_str(&entry.name);
    line.push_str(suffix);
    let name_end = line.chars().count();
    let line = pad(&truncate(&line, cols), cols);
    let len = line.chars().count();
    let mut text = Text::from(line);
    if selected {
        text = text.color_range(3, 0..1);
    }
    if state.detail && cols >= 30 {
        text = text.dim_range(2..name_start.min(len));
    }
    let name = name_start.min(len)..name_end.min(len);
    if entry.is_dir {
        text = text.color_range(1, name);
    } else if entry.is_symlink {
        text = text.color_range(2, name);
    } else if entry.is_hidden() {
        text = text.dim_range(name);
    }
    text
}

fn render_bottom(state: &State, y: usize, cols: usize) {
    let text = match &state.mode {
        Mode::Filter => {
            let line = format!("/{}▏  Enter keep  Esc clear", state.context().filter);
            Text::from(truncate(&line, cols))
                .color_range(3, 0..1)
                .color_substring(3, "Enter")
                .color_substring(3, "Esc")
        },
        Mode::Prompt { kind, input } => {
            let label = match kind {
                PromptKind::New => "new (end with / for a folder): ",
                PromptKind::Rename => "rename to: ",
            };
            let line = format!("{}{}▏  Enter ok  Esc cancel", label, input);
            Text::from(truncate(&line, cols))
                .color_range(2, 0..label.chars().count())
                .color_substring(3, "Enter")
                .color_substring(3, "Esc")
        },
        Mode::Confirm { question, .. } => {
            let line = format!("{}  y yes  any key no", question);
            Text::from(truncate(&line, cols))
                .error_color_range(0..question.chars().count())
                .color_substring(3, "y yes")
        },
        Mode::Normal | Mode::Help { .. } => match &state.status {
            Some(Status::Error(error)) => {
                Text::from(truncate(&format!("✗ {}", error), cols)).error_color_all()
            },
            Some(Status::Info(info)) => {
                Text::from(truncate(&format!("✓ {}", info), cols)).success_color_range(0..1)
            },
            None => status_line(state, cols),
        },
    };
    print_text_with_coordinates(text, 0, y, Some(cols), None);
}

fn status_line(state: &State, cols: usize) -> Text {
    let count = state.visible().len();
    let position = if state.in_drives {
        format!("{}/{}", state.context().cursor + 1, state.drives.len())
    } else if count == 0 {
        "0/0".to_owned()
    } else {
        let index = state
            .context()
            .cursor
            .saturating_sub(usize::from(state.is_picking()));
        format!("{}/{}", (index + 1).min(count), count)
    };
    let mut line = position;
    if !state.selection.is_empty() {
        line.push_str(&format!("  +{} selected", state.selection.len()));
    }
    line.push_str(&format!(
        "  {}{}",
        state.sort.label(),
        if state.reverse { "↑" } else { "" }
    ));
    if state.show_hidden {
        line.push_str("  .");
    }
    if !state.context().filter.is_empty() {
        line.push_str(&format!("  /{}", state.context().filter));
    }
    if let Some(entry) = state.current().filter(|_| !state.detail) {
        if !entry.is_dir {
            line.push_str(&format!("  {}", format_size(entry.size)));
        }
    }
    let hints = if state.is_picking() {
        "  Enter pick  ? keys  q quit"
    } else {
        "  ? keys  q quit"
    };
    let len = line.chars().count();
    let hints_fit = len + hints.chars().count() <= cols;
    if hints_fit {
        line.push_str(&" ".repeat(cols - len - hints.chars().count()));
        line.push_str(hints);
    }
    let mut text = Text::from(truncate(&line, cols)).dim_all();
    if hints_fit {
        for key in ["Enter", "?", "q"] {
            text = text.color_substring(3, format!(" {} ", key));
        }
    }
    if !state.selection.is_empty() {
        text = text.color_substring(3, format!("+{}", state.selection.len()));
    }
    text
}

fn render_help(state: &State, scroll: usize, top: usize, rows: usize, cols: usize) {
    let height = rows.saturating_sub(top + 1);
    let scroll = scroll.min(KEYS.len().saturating_sub(height));
    let key_width = KEYS
        .iter()
        .map(|(key, _)| key.chars().count())
        .max()
        .unwrap_or(0);
    for (row, (key, what)) in KEYS.iter().skip(scroll).take(height).enumerate() {
        let line = format!(" {:<key_width$}  {}", key, what);
        let text = Text::from(pad(&truncate(&line, cols), cols)).color_range(3, 1..1 + key_width);
        print_text_with_coordinates(text, 0, top + row, Some(cols), None);
    }
    let footer = if state.is_picking() {
        "Picking for another plugin: Enter on a file (or ./) picks it.  Any key closes this."
    } else {
        "Files open in the editor set by scrollback_editor, else EDITOR or VISUAL, else nvim, vim, vi, edit or nano.  Any key closes this."
    };
    print_dim(footer, rows.saturating_sub(1), cols);
}

fn print_dim(line: &str, y: usize, cols: usize) {
    print_text_with_coordinates(
        Text::from(truncate(line, cols)).dim_all(),
        0,
        y,
        Some(cols),
        None,
    );
}

/// The first row shown, so that `cursor` is in view (keeping some context around it).
fn scroll_for(cursor: usize, scroll: usize, rows: usize, count: usize) -> usize {
    if rows == 0 {
        return 0;
    }
    let margin = (rows / 4).min(3);
    let mut scroll = scroll;
    if cursor < scroll + margin {
        scroll = cursor.saturating_sub(margin);
    } else if cursor + margin >= scroll + rows {
        scroll = (cursor + margin + 1).saturating_sub(rows);
    }
    scroll.min(count.saturating_sub(rows))
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|since| since.as_secs())
        .unwrap_or(0)
}

/// How long ago, in at most four characters: "now", "5m", "3h", "2d", "7w", "1y".
pub fn format_age(seconds: u64) -> String {
    match seconds {
        0..=59 => "now".to_owned(),
        60..=3599 => format!("{}m", seconds / 60),
        3600..=86399 => format!("{}h", seconds / 3600),
        86400..=1209599 => format!("{}d", seconds / 86400),
        1209600..=31535999 => format!("{}w", seconds / 604800),
        _ => format!("{}y", seconds / 31536000),
    }
}

pub fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "K", "M", "G", "T"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{}B", bytes)
    } else if value < 10.0 {
        format!("{:.1}{}", value, UNITS[unit])
    } else {
        format!("{:.0}{}", value, UNITS[unit])
    }
}

fn truncate(s: &str, width: usize) -> String {
    if s.chars().count() <= width {
        return s.to_owned();
    }
    let mut truncated: String = s.chars().take(width.saturating_sub(1)).collect();
    truncated.push('…');
    truncated
}

fn truncate_start(s: &str, width: usize) -> String {
    let len = s.chars().count();
    if len <= width {
        return s.to_owned();
    }
    let mut truncated = String::from("…");
    truncated.extend(s.chars().skip(len - width.saturating_sub(1)));
    truncated
}

fn pad(s: &str, width: usize) -> String {
    let len = s.chars().count();
    if len >= width {
        s.to_owned()
    } else {
        format!("{}{}", s, " ".repeat(width - len))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ages_fit_in_four_characters() {
        assert_eq!(format_age(5), "now");
        assert_eq!(format_age(300), "5m");
        assert_eq!(format_age(7200), "2h");
        assert_eq!(format_age(3 * 86400), "3d");
        assert_eq!(format_age(30 * 86400), "4w");
        assert_eq!(format_age(400 * 86400), "1y");
    }

    #[test]
    fn the_cursor_stays_in_view_with_a_margin() {
        assert_eq!(scroll_for(0, 0, 10, 100), 0);
        // (two rows of margin in ten)
        assert_eq!(scroll_for(9, 0, 10, 100), 2);
        assert_eq!(scroll_for(99, 0, 10, 100), 90);
        assert_eq!(scroll_for(5, 50, 10, 100), 3);
    }
}
