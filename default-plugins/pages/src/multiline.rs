//! A text box of several lines (a queued prompt, a review comment): its editing keys, and how it
//! is drawn, the cursor kept in view.

use zellij_tile::prelude::*;

use crate::text_edit::TextEdit;

/// Edits `edit` with `key` (`width`: the box's, to move up and down its rows). Whether it was an
/// editing key. Enter adds a line when `enter_adds_line`, else Alt Enter does (and Enter is left
/// to the caller, eg. to save).
pub fn edit_key(
    edit: &mut TextEdit,
    width: usize,
    key: &KeyWithModifier,
    enter_adds_line: bool,
) -> bool {
    let plain = key.has_no_modifiers();
    let ctrl = key.has_modifiers(&[KeyModifier::Ctrl]);
    let alt = key.has_modifiers(&[KeyModifier::Alt]);
    let word = ctrl || alt;
    match key.bare_key {
        BareKey::Enter if (plain && enter_adds_line) || (alt && !enter_adds_line) => {
            edit.insert('\n')
        },
        BareKey::Up if plain => {
            edit.vertical(-1, width);
        },
        BareKey::Down if plain => {
            edit.vertical(1, width);
        },
        BareKey::Left if word => edit.word_left(),
        BareKey::Right if word => edit.word_right(),
        BareKey::Left if plain => edit.left(),
        BareKey::Right if plain => edit.right(),
        BareKey::Home if plain => edit.home(),
        BareKey::End if plain => edit.end(),
        BareKey::Char('a') if ctrl => edit.home(),
        BareKey::Char('e') if ctrl => edit.end(),
        BareKey::Backspace if word => edit.delete_word(),
        BareKey::Backspace if plain => edit.backspace(),
        BareKey::Delete if plain => edit.delete(),
        BareKey::Char('u') if ctrl => edit.delete_to_line_start(),
        BareKey::Char('w') | BareKey::Char('h') if ctrl => edit.delete_word(),
        BareKey::Char(c) if plain || key.has_modifiers(&[KeyModifier::Shift]) => edit.insert(c),
        _ => return false,
    }
    true
}

/// Draws `edit` in the box at `x`, `y` (a gutter, then the text): `width` columns of text (the
/// gutter is left of `x`), `height` rows. `placeholder` when it is empty.
pub fn render(edit: &TextEdit, x: usize, y: usize, width: usize, height: usize, placeholder: &str) {
    render_box(edit, x, y, width, height, placeholder, true)
}

/// Like `render`, the cursor shown only when `focused`.
pub fn render_box(
    edit: &TextEdit,
    x: usize,
    y: usize,
    width: usize,
    height: usize,
    placeholder: &str,
    focused: bool,
) {
    let gutter_x = x.saturating_sub(3);
    let text_rows = edit.rows(width);
    let (cursor_row, cursor_column) = edit.cursor_position(&text_rows);
    let first = (cursor_row + 1).saturating_sub(height);
    for screen_row in 0..height {
        let row_y = y + screen_row;
        let index = first + screen_row;
        let gutter = if screen_row == 0 && first > 0 {
            " ↑ "
        } else if screen_row == height - 1 && index + 1 < text_rows.len() {
            " ↓ "
        } else {
            " │ "
        };
        print_text_with_coordinates(Text::from(gutter).dim_all(), gutter_x, row_y, None, None);
        if edit.is_empty() && screen_row == 0 {
            let text = Text::from(crate::truncate(placeholder, width)).dim_all();
            print_text_with_coordinates(text, x, row_y, Some(width), None);
        } else if let Some(row) = text_rows.get(index) {
            let line: String = edit.chars()[row.start..row.end].iter().collect();
            print_text_with_coordinates(Text::from(line), x, row_y, Some(width), None);
        }
        if index == cursor_row && focused {
            let under = edit
                .chars()
                .get(edit.cursor())
                .filter(|c| **c != '\n')
                .copied()
                // (on the placeholder's first letter)
                .or_else(|| placeholder.chars().next().filter(|_| edit.is_empty()))
                .unwrap_or(' ');
            crate::print_cursor(under, x + cursor_column, row_y);
        }
    }
}
