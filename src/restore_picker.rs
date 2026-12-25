//! `zellij restore --interactive`: a list of the sessions that exited, to pick the one to
//! resurrect, with a preview of the selected one's tabs and panes (as the session manager shows
//! them).

use std::collections::HashMap;
use std::io::{self, Write};
use std::time::SystemTime;

use crossterm::{
    cursor,
    event::{
        self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyEventKind,
        KeyModifiers, MouseButton, MouseEventKind,
    },
    execute, queue,
    style::{Attribute, Print, SetAttribute},
    terminal::{self, ClearType},
};
use zellij_utils::data::SavedSessionPreview;

/// The list's first row on screen (below the title and the search line).
const LIST_TOP: u16 = 3;

/// Shows the sessions (the one that exited last first) and returns the one picked, or `None` if
/// none was.
pub fn pick_session(sessions: Vec<(String, SystemTime)>) -> Option<String> {
    let mut out = io::stdout();
    terminal::enable_raw_mode().ok()?;
    let _screen = Screen;
    let _ = execute!(
        out,
        terminal::EnterAlternateScreen,
        EnableMouseCapture,
        cursor::Hide
    );
    let mut picker = Picker {
        sessions,
        query: String::new(),
        selected: 0,
        scroll: 0,
        previews: HashMap::new(),
    };
    picker.run(&mut out).ok().flatten()
}

/// Puts the terminal back as it was, however the picker ends.
struct Screen;

impl Drop for Screen {
    fn drop(&mut self) {
        let _ = execute!(
            io::stdout(),
            cursor::Show,
            DisableMouseCapture,
            terminal::LeaveAlternateScreen
        );
        let _ = terminal::disable_raw_mode();
    }
}

struct Picker {
    sessions: Vec<(String, SystemTime)>,
    query: String,
    /// The index of the selected one among `shown()`.
    selected: usize,
    /// The index among `shown()` of the list's first row on screen.
    scroll: usize,
    previews: HashMap<String, SavedSessionPreview>,
}

enum Outcome {
    Pick(String),
    Cancel,
    Continue,
}

impl Picker {
    fn run(&mut self, out: &mut impl Write) -> io::Result<Option<String>> {
        loop {
            self.draw(out)?;
            let outcome = match event::read()? {
                Event::Key(key) if key.kind != KeyEventKind::Release => self.on_key(key),
                Event::Mouse(mouse) => match mouse.kind {
                    MouseEventKind::Down(MouseButton::Left) => self.on_click(mouse.row),
                    MouseEventKind::ScrollUp => self.move_by(-1),
                    MouseEventKind::ScrollDown => self.move_by(1),
                    _ => Outcome::Continue,
                },
                _ => Outcome::Continue,
            };
            match outcome {
                Outcome::Pick(name) => return Ok(Some(name)),
                Outcome::Cancel => return Ok(None),
                Outcome::Continue => {},
            }
        }
    }

    /// The sessions whose name has the search in it.
    fn shown(&self) -> Vec<&(String, SystemTime)> {
        let query = self.query.to_lowercase();
        self.sessions
            .iter()
            .filter(|(name, _)| name.to_lowercase().contains(&query))
            .collect()
    }

    fn selected_name(&self) -> Option<String> {
        self.shown()
            .get(self.selected)
            .map(|(name, _)| name.clone())
    }

    fn list_rows() -> usize {
        let rows = terminal::size().map(|(_, rows)| rows).unwrap_or(24);
        // (the title, the search, a blank line, and the hints at the bottom)
        rows.saturating_sub(LIST_TOP + 1).max(1) as usize
    }

    fn on_key(&mut self, key: KeyEvent) -> Outcome {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Esc => Outcome::Cancel,
            KeyCode::Char('c') | KeyCode::Char('q') if ctrl => Outcome::Cancel,
            KeyCode::Enter => match self.selected_name() {
                Some(name) => Outcome::Pick(name),
                None => Outcome::Continue,
            },
            KeyCode::Up => self.move_by(-1),
            KeyCode::Char('p') | KeyCode::Char('k') if ctrl => self.move_by(-1),
            KeyCode::Down => self.move_by(1),
            KeyCode::Char('n') | KeyCode::Char('j') if ctrl => self.move_by(1),
            KeyCode::PageUp => self.move_by(-(Self::list_rows() as isize)),
            KeyCode::PageDown => self.move_by(Self::list_rows() as isize),
            KeyCode::Home => self.move_by(isize::MIN / 2),
            KeyCode::End => self.move_by(isize::MAX / 2),
            KeyCode::Backspace => {
                self.query.pop();
                self.selected = 0;
                self.scroll = 0;
                Outcome::Continue
            },
            KeyCode::Char('u') if ctrl => {
                self.query.clear();
                self.selected = 0;
                self.scroll = 0;
                Outcome::Continue
            },
            KeyCode::Char(c) if !ctrl => {
                self.query.push(c);
                self.selected = 0;
                self.scroll = 0;
                Outcome::Continue
            },
            _ => Outcome::Continue,
        }
    }

    /// A click on a row of the list selects it; a click on the selected one picks it.
    fn on_click(&mut self, row: u16) -> Outcome {
        if row < LIST_TOP {
            return Outcome::Continue;
        }
        let index = self.scroll + (row - LIST_TOP) as usize;
        if index >= self.shown().len().min(self.scroll + Self::list_rows()) {
            return Outcome::Continue;
        }
        if index == self.selected {
            if let Some(name) = self.selected_name() {
                return Outcome::Pick(name);
            }
        }
        self.selected = index;
        Outcome::Continue
    }

    fn move_by(&mut self, by: isize) -> Outcome {
        let count = self.shown().len();
        if count > 0 {
            self.selected = (self.selected as isize + by).clamp(0, count as isize - 1) as usize;
        }
        Outcome::Continue
    }

    fn draw(&mut self, out: &mut impl Write) -> io::Result<()> {
        let (cols, rows) = terminal::size()?;
        let (cols, rows) = (cols as usize, rows as usize);
        let list_rows = Self::list_rows();
        let shown: Vec<(String, SystemTime)> = self.shown().into_iter().cloned().collect();
        self.selected = self.selected.min(shown.len().saturating_sub(1));
        if self.selected < self.scroll {
            self.scroll = self.selected;
        } else if self.selected >= self.scroll + list_rows {
            self.scroll = self.selected + 1 - list_rows;
        }
        // the preview beside the list, when there is room for both
        let with_preview = cols >= 60;
        let list_width = if with_preview {
            (cols * 2 / 5).clamp(30, 48)
        } else {
            cols
        };

        queue!(out, terminal::Clear(ClearType::All))?;
        let title = format!(" Restore a session ({} exited)", self.sessions.len());
        queue!(
            out,
            cursor::MoveTo(0, 0),
            SetAttribute(Attribute::Bold),
            Print(fit(&title, cols)),
            SetAttribute(Attribute::Reset),
            cursor::MoveTo(0, 1),
        )?;
        if self.query.is_empty() {
            queue!(
                out,
                Print(" Search: "),
                SetAttribute(Attribute::Dim),
                Print("type to filter"),
                SetAttribute(Attribute::Reset)
            )?;
        } else {
            queue!(out, Print(fit(&format!(" Search: {}_", self.query), cols)))?;
        }

        if shown.is_empty() {
            queue!(
                out,
                cursor::MoveTo(1, LIST_TOP),
                SetAttribute(Attribute::Dim),
                Print(if self.sessions.is_empty() {
                    "No exited sessions to restore."
                } else {
                    "No session matches."
                }),
                SetAttribute(Attribute::Reset)
            )?;
        }
        let now = SystemTime::now();
        for (row, (name, exited)) in shown.iter().enumerate().skip(self.scroll).take(list_rows) {
            let y = LIST_TOP + (row - self.scroll) as u16;
            let age = format!("{} ago ", ago(now, *exited));
            let name_width = list_width.saturating_sub(age.chars().count() + 4);
            let line = format!(
                " {} {:<name_width$} {}",
                if row == self.selected { ">" } else { " " },
                fit(name, name_width),
                age,
            );
            queue!(out, cursor::MoveTo(0, y))?;
            if row == self.selected {
                queue!(
                    out,
                    SetAttribute(Attribute::Reverse),
                    Print(fit(&line, list_width)),
                    SetAttribute(Attribute::Reset)
                )?;
            } else {
                queue!(out, Print(fit(&line, list_width)))?;
            }
        }
        if shown.len() > self.scroll + list_rows {
            let more = format!(" + {} more", shown.len() - self.scroll - list_rows);
            queue!(
                out,
                cursor::MoveTo(0, (LIST_TOP as usize + list_rows).min(rows - 1) as u16),
                SetAttribute(Attribute::Dim),
                Print(fit(&more, list_width)),
                SetAttribute(Attribute::Reset)
            )?;
        }

        if with_preview {
            let x = list_width as u16 + 1;
            for y in LIST_TOP..rows.saturating_sub(1) as u16 {
                queue!(
                    out,
                    cursor::MoveTo(x, y),
                    SetAttribute(Attribute::Dim),
                    Print("│"),
                    SetAttribute(Attribute::Reset)
                )?;
            }
            if let Some(name) = shown.get(self.selected).map(|(name, _)| name.clone()) {
                let width = cols.saturating_sub(list_width + 4);
                let lines = self.preview_lines(&name);
                let height = rows.saturating_sub(LIST_TOP as usize + 1);
                for (i, (text, style)) in lines.into_iter().take(height).enumerate() {
                    queue!(
                        out,
                        cursor::MoveTo(x + 2, LIST_TOP + i as u16),
                        SetAttribute(style),
                        Print(fit(&text, width)),
                        SetAttribute(Attribute::Reset)
                    )?;
                }
            }
        }

        let hints = " ↑↓ select · type to filter · Enter or click restore · Esc cancel";
        queue!(
            out,
            cursor::MoveTo(0, rows.saturating_sub(1) as u16),
            SetAttribute(Attribute::Dim),
            Print(fit(hints, cols)),
            SetAttribute(Attribute::Reset)
        )?;
        out.flush()
    }

    /// The selected session's folder, tabs and panes, each line with its style.
    fn preview_lines(&mut self, name: &str) -> Vec<(String, Attribute)> {
        let preview = self
            .previews
            .entry(name.to_owned())
            .or_insert_with(|| zellij_server::session_previews::saved_session_preview(name));
        let mut lines = vec![(preview.session_name.clone(), Attribute::Bold)];
        if let Some(folder) = &preview.folder {
            lines.push((folder.clone(), Attribute::Dim));
        }
        if let Some(error) = &preview.error {
            lines.push((String::new(), Attribute::Reset));
            lines.push((error.clone(), Attribute::Reset));
            return lines;
        }
        for tab in &preview.tabs {
            lines.push((String::new(), Attribute::Reset));
            let marker = if tab.focused { "● " } else { "  " };
            lines.push((format!("{}{}", marker, tab.name), Attribute::Bold));
            for pane in &tab.panes {
                let what = pane
                    .command
                    .clone()
                    .or_else(|| pane.title.clone())
                    .unwrap_or_else(|| "shell".to_owned());
                lines.push((format!("    {}", what), Attribute::Reset));
                if let Some(cwd) = pane
                    .cwd
                    .as_ref()
                    .filter(|cwd| Some(*cwd) != preview.folder.as_ref())
                {
                    lines.push((format!("      {}", cwd), Attribute::Dim));
                }
            }
        }
        lines
    }
}

/// The text cut to `width` characters.
fn fit(text: &str, width: usize) -> String {
    if text.chars().count() <= width {
        text.to_owned()
    } else if width == 0 {
        String::new()
    } else {
        let mut cut: String = text.chars().take(width - 1).collect();
        cut.push('…');
        cut
    }
}

/// How long ago `then` was, shortly: "5s", "12m", "3h", "2d".
fn ago(now: SystemTime, then: SystemTime) -> String {
    let secs = now.duration_since(then).map(|d| d.as_secs()).unwrap_or(0);
    match secs {
        s if s < 60 => format!("{}s", s),
        s if s < 60 * 60 => format!("{}m", s / 60),
        s if s < 60 * 60 * 24 => format!("{}h", s / 3600),
        s => format!("{}d", s / 86400),
    }
}
