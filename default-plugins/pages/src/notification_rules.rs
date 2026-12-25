//! The "Notifications" page of an AI agent's pane (from its menu in the "Agent status" page):
//! what Zellij does when the agent starts working, needs you, is done, fails, is interrupted or
//! exits, for this pane, for every agent of its kind (eg. every Claude) or for every agent. See
//! `zellij_utils::agent_notifications`.
//!
//! A grid: a row per trigger, a column per action. A row the scope shown has no rules of its own
//! for follows broader ones (drawn dim, with where they come from); changing it gives the scope
//! rules of its own for it, starting from those.

use zellij_tile::prelude::*;
use zellij_utils::agent_notifications::{
    agent_label, flag_help, Actions, PaneNotifications, Rules, Scope, Sound, Target, Trigger,
    FLAG_NAMES,
};

use crate::text_edit::TextEdit;

/// A column of the grid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Column {
    Flag(&'static str),
    Sound,
    Command,
}

impl Column {
    fn all() -> Vec<Column> {
        let mut columns = vec![Column::Flag("desktop"), Column::Sound];
        columns.extend(
            FLAG_NAMES
                .iter()
                .filter(|name| **name != "desktop")
                .map(|name| Column::Flag(name)),
        );
        columns.push(Column::Command);
        columns
    }
    fn header(&self) -> &'static str {
        match self {
            Column::Flag("desktop") => "Desktop",
            Column::Flag("blink_tab") => "Blink",
            Column::Flag("flash_tab") => "Flash",
            Column::Flag("flash_pane") => "Frame",
            Column::Flag("bell") => "Bell",
            Column::Flag("terminal") => "Term",
            Column::Flag("notice") => "Notice",
            Column::Flag("focus") => "Go to",
            Column::Flag("speak") => "Speak",
            Column::Flag(_) => "",
            Column::Sound => "Sound",
            Column::Command => "Command",
        }
    }
    fn width(&self) -> usize {
        match self {
            Column::Sound => 9,
            Column::Command => 9,
            _ => self.header().chars().count().max(3) + 2,
        }
    }
    fn help(&self) -> &'static str {
        match self {
            Column::Flag(name) => flag_help(name),
            Column::Sound => {
                "a sound Zellij makes (<Space> the next one, played; <Backspace> none; <p> play)"
            },
            Column::Command => {
                "a command to run (<Enter> edit), with ZELLIJ_AGENT, ZELLIJ_AGENT_EVENT, \
                 ZELLIJ_AGENT_PANE_ID, ZELLIJ_AGENT_TAB, ZELLIJ_AGENT_TITLE and ZELLIJ_AGENT_TEXT"
            },
        }
    }
}

/// The scopes the page shows, the narrowest first.
const SCOPES: [Scope; 3] = [Scope::Pane, Scope::Agent, Scope::All];

const LABEL_WIDTH: usize = 16;
const GRID_Y: usize = 4;

/// What a key on the page comes to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Nothing,
    Changed,
    /// the rules of `target` are now `rules` (to send to Zellij)
    Save {
        target: String,
        rules: String,
    },
    /// play this sound, to hear it
    Play(Sound),
    Close,
    Unhandled,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RulesView {
    pub pane_id: u32,
    /// the agent and what it works on, eg. "Claude: fix the bar"
    pub title: String,
    /// the rules that apply to the pane, as Zellij says (see `update`)
    pub notifications: PaneNotifications,
    pub scope: Scope,
    pub row: usize,
    pub column: usize,
    /// the command of the selected row, being edited
    pub editing: Option<TextEdit>,
    /// a sound just picked, to play once it is saved
    pending_play: Option<Sound>,
    /// the first column drawn: a narrow pane doesn't fit them all, see `scroll_to_selected`
    first_column: usize,
}

impl RulesView {
    pub fn new(pane_id: u32, title: String, notifications: Option<PaneNotifications>) -> Self {
        RulesView {
            pane_id,
            title,
            notifications: notifications.unwrap_or_default(),
            scope: Scope::Pane,
            row: Trigger::ALL
                .iter()
                .position(|t| *t == Trigger::Done)
                .unwrap_or(0),
            column: 0,
            editing: None,
            pending_play: None,
            first_column: 0,
        }
    }
    /// Takes what Zellij says about the pane's rules (`PaneInfo::agent_notifications`).
    pub fn update(&mut self, text: Option<&str>) {
        if let Some(notifications) = text.and_then(PaneNotifications::from_text) {
            self.notifications = notifications;
        }
    }
    /// Scrolls the columns so that the selected one is drawn whole in `cols` columns.
    fn scroll_to_selected(&mut self, cols: usize) {
        let columns = Column::all();
        let selected = self.column.min(columns.len() - 1);
        let width = |from: usize, to: usize| -> usize {
            columns[from..to].iter().map(|column| column.width()).sum()
        };
        // (a column is kept for the sign that there are more)
        let room = cols.saturating_sub(LABEL_WIDTH + 1);
        // (no further than needed, eg. back when the pane got wider)
        let mut last_first = columns.len() - 1;
        while last_first > 0 && width(last_first - 1, columns.len()) <= room {
            last_first -= 1;
        }
        self.first_column = self.first_column.min(last_first).min(selected);
        while self.first_column < selected && width(self.first_column, selected + 1) > room {
            self.first_column += 1;
        }
    }
    fn agent(&self) -> &str {
        &self.notifications.agent
    }
    fn target(&self) -> String {
        match self.scope {
            Scope::Pane => Target::Pane(self.pane_id).to_text(),
            Scope::Agent => Target::Agent(self.agent().to_owned()).to_text(),
            _ => Target::All.to_text(),
        }
    }
    fn scope_label(&self, scope: Scope) -> String {
        match scope {
            Scope::Pane => "This pane".to_owned(),
            Scope::Agent => format!("Every {}", agent_label(self.agent())),
            Scope::All => "Every agent".to_owned(),
            Scope::Builtin => "Zellij's default".to_owned(),
        }
    }
    fn trigger(&self) -> Trigger {
        Trigger::ALL[self.row.min(Trigger::ALL.len() - 1)]
    }
    fn selected_column(&self) -> Column {
        let columns = Column::all();
        columns[self.column.min(columns.len() - 1)]
    }
    /// Changes the selected row's actions in the scope shown (they become its own, starting from
    /// what it does now), and says what to save.
    fn change(&mut self, change: impl FnOnce(&mut Actions)) -> Outcome {
        let trigger = self.trigger();
        let (mut actions, _) = self.notifications.resolve_from(self.scope, trigger);
        change(&mut actions);
        let Some(rules) = self.notifications.rules_mut(self.scope) else {
            return Outcome::Nothing;
        };
        rules.triggers.insert(trigger, actions);
        self.save()
    }
    fn save(&self) -> Outcome {
        let rules = self
            .notifications
            .rules(self.scope)
            .cloned()
            .unwrap_or_default();
        Outcome::Save {
            target: self.target(),
            rules: rules.to_text(),
        }
    }
    /// Gives the selected row back to the broader rules.
    fn reset_row(&mut self) -> Outcome {
        let trigger = self.trigger();
        let Some(rules) = self.notifications.rules_mut(self.scope) else {
            return Outcome::Nothing;
        };
        if rules.triggers.remove(&trigger).is_none() {
            return Outcome::Changed;
        }
        self.save()
    }
    fn reset_scope(&mut self) -> Outcome {
        let Some(rules) = self.notifications.rules_mut(self.scope) else {
            return Outcome::Nothing;
        };
        *rules = Rules::default();
        self.save()
    }
    fn activate(&mut self, forward: bool) -> Outcome {
        match self.selected_column() {
            Column::Flag(name) => self.change(|actions| {
                let on = actions.flag(name);
                actions.set_flag(name, !on);
            }),
            Column::Sound => {
                let mut played = None;
                let outcome = self.change(|actions| {
                    actions.sound = Sound::cycle(actions.sound, forward);
                    played = actions.sound;
                });
                match (played, outcome) {
                    (Some(sound), Outcome::Save { target, rules }) => {
                        // (saved, then played: see `handle_key`'s caller)
                        self.pending_play = Some(sound);
                        Outcome::Save { target, rules }
                    },
                    (_, outcome) => outcome,
                }
            },
            Column::Command => {
                let (actions, _) = self.notifications.resolve_from(self.scope, self.trigger());
                self.editing = Some(TextEdit::new(actions.command.as_deref().unwrap_or("")));
                Outcome::Changed
            },
        }
    }
    pub fn handle_key(&mut self, key: &KeyWithModifier) -> Outcome {
        if self.editing.is_some() {
            return self.handle_editing_key(key);
        }
        let plain = key.has_no_modifiers();
        let shift = key.has_modifiers(&[KeyModifier::Shift]);
        let ctrl = key.has_modifiers(&[KeyModifier::Ctrl]);
        let columns = Column::all().len();
        match key.bare_key {
            BareKey::Esc => return Outcome::Close,
            BareKey::Char('c') if ctrl => return Outcome::Close,
            BareKey::Up if plain => self.row = self.row.saturating_sub(1),
            BareKey::Down if plain => self.row = (self.row + 1).min(Trigger::ALL.len() - 1),
            BareKey::Left if plain => self.column = self.column.saturating_sub(1),
            BareKey::Right if plain => self.column = (self.column + 1).min(columns - 1),
            BareKey::Home if plain => self.column = 0,
            BareKey::End if plain => self.column = columns - 1,
            BareKey::Tab if plain => self.scope = next_scope(self.scope, true),
            BareKey::Tab if shift => self.scope = next_scope(self.scope, false),
            BareKey::Char(' ') if plain => return self.activate(true),
            BareKey::Enter if plain => return self.activate(true),
            BareKey::Char(' ') if shift => return self.activate(false),
            BareKey::Backspace if plain => {
                return match self.selected_column() {
                    Column::Sound => self.change(|actions| actions.sound = None),
                    Column::Command => self.change(|actions| actions.command = None),
                    Column::Flag(name) => self.change(|actions| actions.set_flag(name, false)),
                }
            },
            BareKey::Char('p') if plain => {
                let (actions, _) = self.notifications.resolve_from(self.scope, self.trigger());
                return match actions.sound {
                    Some(sound) => Outcome::Play(sound),
                    None => Outcome::Nothing,
                };
            },
            BareKey::Char('x') | BareKey::Delete if plain => return self.reset_row(),
            BareKey::Char('X') if plain || shift => return self.reset_scope(),
            BareKey::Char('n') if plain => {
                // (nothing at all on this trigger, whatever the broader rules say)
                return self.change(|actions| *actions = Actions::default());
            },
            _ => return Outcome::Unhandled,
        }
        Outcome::Changed
    }
    fn handle_editing_key(&mut self, key: &KeyWithModifier) -> Outcome {
        let Some(edit) = self.editing.as_mut() else {
            return Outcome::Nothing;
        };
        match key.bare_key {
            BareKey::Esc => {
                self.editing = None;
                Outcome::Changed
            },
            BareKey::Enter if key.has_no_modifiers() => {
                let command = edit.text().trim().to_owned();
                self.editing = None;
                self.change(|actions| {
                    actions.command = (!command.is_empty()).then_some(command);
                })
            },
            _ => {
                if crate::multiline::edit_key(edit, 200, key, false) {
                    Outcome::Changed
                } else {
                    Outcome::Unhandled
                }
            },
        }
    }
    /// The sound to play once what `handle_key` said to save is sent (a sound just picked).
    pub fn take_pending_play(&mut self) -> Option<Sound> {
        self.pending_play.take()
    }
    /// A left click at `line`, `column`: selects the cell there and changes it, or picks a scope.
    pub fn click(&mut self, line: usize, column: usize) -> Outcome {
        if line == 2 {
            let mut x = 1 + "Rules of: ".chars().count();
            for scope in SCOPES {
                let width = self.scope_label(scope).chars().count() + 2;
                if column >= x && column < x + width {
                    self.scope = scope;
                    return Outcome::Changed;
                }
                x += width + 1;
            }
            return Outcome::Nothing;
        }
        let Some(row) = line.checked_sub(GRID_Y + 1) else {
            return Outcome::Nothing;
        };
        if row >= Trigger::ALL.len() {
            return Outcome::Nothing;
        }
        self.row = row;
        let mut x = LABEL_WIDTH;
        for (index, cell) in Column::all().iter().enumerate().skip(self.first_column) {
            if column >= x && column < x + cell.width() {
                self.column = index;
                return self.activate(true);
            }
            x += cell.width();
        }
        Outcome::Changed
    }
    pub fn hints(&self) -> &'static str {
        if self.editing.is_some() {
            "<Enter> save the command (empty: none)  <Esc> back, without saving"
        } else {
            "<arrows> move  <Space> change  <Tab> this pane / every agent of its kind / every agent  <x> as the broader rules  <p> play  <Esc> close"
        }
    }
    pub fn keys(&self) -> Vec<(&'static str, String)> {
        vec![
            (
                "<↑↓←→>",
                "pick a trigger (row) and an action (column)".to_owned(),
            ),
            (
                "<Space> / <Enter>",
                "turn the action on or off; the next sound (played); edit the command".to_owned(),
            ),
            ("<Shift Space>", "the sound before".to_owned()),
            (
                "<Backspace>",
                "turn the action off (no sound, no command)".to_owned(),
            ),
            (
                "<Tab> / <Shift Tab>",
                "the rules of this pane, of every agent of its kind, or of every agent".to_owned(),
            ),
            (
                "<x> / <Del>",
                "the trigger follows the broader rules again".to_owned(),
            ),
            (
                "<X>",
                "all of them follow the broader rules again".to_owned(),
            ),
            (
                "<n>",
                "nothing at all on this trigger, whatever the broader rules say".to_owned(),
            ),
            ("<p>", "play the trigger's sound".to_owned()),
            ("<Esc>", "close".to_owned()),
        ]
    }
    pub fn render(&mut self, rows: usize, cols: usize) {
        let title = format!(" Notifications for {}", self.title);
        print_text_with_coordinates(
            Text::from(crate::truncate(&title, cols)).color_range(2, ..),
            0,
            0,
            Some(cols),
            None,
        );
        print_text_with_coordinates(
            Text::from(crate::truncate(
                " What Zellij does when the agent changes status",
                cols,
            ))
            .dim_all(),
            0,
            1,
            Some(cols),
            None,
        );
        // the scopes
        let mut line = " Rules of: ".to_owned();
        let mut ranges = vec![];
        for scope in SCOPES {
            let label = format!(" {} ", self.scope_label(scope));
            let start = line.chars().count();
            line.push_str(&label);
            ranges.push((scope, start..start + label.chars().count()));
            line.push(' ');
        }
        let mut text = Text::from(crate::truncate(&line, cols));
        for (_, range) in ranges.iter().filter(|(_, range)| range.end <= cols) {
            text = text.color_range(0, range.clone());
        }
        print_text_with_coordinates(text, 0, 2, Some(cols), None);
        if let Some((scope, range)) = ranges
            .iter()
            .find(|(scope, range)| *scope == self.scope && range.end <= cols)
        {
            print_text_with_coordinates(
                Text::from(format!(" {} ", self.scope_label(*scope)))
                    .selected()
                    .color_range(3, ..),
                range.start,
                2,
                None,
                None,
            );
        }
        // the grid's header
        self.scroll_to_selected(cols);
        let columns = Column::all();
        // (the columns that fit whole; "‹" and "›" say there are more)
        let mut last_column = self.first_column;
        let mut grid_width = LABEL_WIDTH;
        while last_column < columns.len()
            && grid_width + columns[last_column].width() < cols.max(LABEL_WIDTH + 1)
        {
            grid_width += columns[last_column].width();
            last_column += 1;
        }
        let shown = || {
            columns
                .iter()
                .enumerate()
                .take(last_column)
                .skip(self.first_column)
        };
        let more_before = if self.first_column > 0 { "‹" } else { " " };
        let mut header = format!("{}{} ", " ".repeat(LABEL_WIDTH - 2), more_before);
        for (_, column) in shown() {
            header.push_str(&pad(column.header(), column.width()));
        }
        header.push_str(if last_column < columns.len() {
            "›"
        } else {
            "From"
        });
        print_text_with_coordinates(
            Text::from(crate::truncate(&header, cols)).color_range(0, ..),
            0,
            GRID_Y,
            Some(cols),
            None,
        );
        for (index, trigger) in Trigger::ALL.iter().enumerate() {
            let (actions, from) = self.notifications.resolve_from(self.scope, *trigger);
            let own = from == self.scope;
            let mut line = pad(&format!(" {}", trigger.label()), LABEL_WIDTH);
            let mut selected_range = None;
            for (column_index, column) in shown() {
                let cell = match column {
                    Column::Flag(name) => {
                        if actions.flag(name) {
                            "[x]".to_owned()
                        } else {
                            "[ ]".to_owned()
                        }
                    },
                    Column::Sound => actions
                        .sound
                        .map(|s| s.as_str().to_owned())
                        .unwrap_or_else(|| "-".to_owned()),
                    Column::Command => match &actions.command {
                        Some(_) => "[x] …".to_owned(),
                        None => "[ ]".to_owned(),
                    },
                };
                let start = line.chars().count();
                line.push_str(&pad(&cell, column.width()));
                if index == self.row && column_index == self.column {
                    selected_range = Some((start, cell.clone()));
                }
            }
            if last_column == columns.len() {
                line.push_str(&from.label(&agent_label(self.agent())));
            }
            let mut text = Text::from(crate::truncate(&line, cols));
            if !own {
                text = text.dim_all();
            }
            if index == self.row {
                text = text.color_range(2, 0..LABEL_WIDTH.min(cols));
            }
            print_text_with_coordinates(text, 0, GRID_Y + 1 + index, Some(cols), None);
            if let Some((x, cell)) =
                selected_range.filter(|(x, cell)| x + cell.chars().count() <= cols)
            {
                let mut cell = Text::from(cell).selected();
                if !own {
                    cell = cell.dim_all();
                }
                print_text_with_coordinates(cell, x, GRID_Y + 1 + index, None, None);
            }
        }
        // what the selected cell does, and the command
        let mut y = GRID_Y + 2 + Trigger::ALL.len();
        let column = self.selected_column();
        for line in wrap(&format!(" {}", column.help()), cols.max(10)) {
            if y + 1 >= rows {
                break;
            }
            print_text_with_coordinates(Text::from(line).dim_all(), 0, y, Some(cols), None);
            y += 1;
        }
        y += 1;
        let (actions, from) = self.notifications.resolve_from(self.scope, self.trigger());
        if let Some(edit) = &self.editing {
            print_text_with_coordinates(
                Text::from(" Command:").color_range(2, ..),
                0,
                y.min(rows.saturating_sub(2)),
                Some(cols),
                None,
            );
            crate::multiline::render(
                edit,
                3,
                (y + 1).min(rows.saturating_sub(1)),
                cols.saturating_sub(4).max(1),
                1,
                "eg. notify-send \"$ZELLIJ_AGENT $ZELLIJ_AGENT_EVENT\"",
            );
        } else if y < rows {
            let summary = format!(
                " {}: {} ({})",
                self.trigger().label(),
                actions.summary(),
                from.label(&agent_label(self.agent()))
            );
            print_text_with_coordinates(
                Text::from(crate::truncate(&summary, cols)),
                0,
                y,
                Some(cols),
                None,
            );
            if let Some(command) = &actions.command {
                if y + 1 < rows {
                    print_text_with_coordinates(
                        Text::from(crate::truncate(&format!("   $ {}", command), cols)).dim_all(),
                        0,
                        y + 1,
                        Some(cols),
                        None,
                    );
                }
            }
        }
    }
}

fn next_scope(scope: Scope, forward: bool) -> Scope {
    let index = SCOPES.iter().position(|s| *s == scope).unwrap_or(0);
    let len = SCOPES.len();
    SCOPES[if forward {
        (index + 1) % len
    } else {
        (index + len - 1) % len
    }]
}

fn pad(text: &str, width: usize) -> String {
    let len = text.chars().count();
    if len >= width {
        let mut cut: String = text.chars().take(width.saturating_sub(1)).collect();
        cut.push(' ');
        cut
    } else {
        format!("{}{}", text, " ".repeat(width - len))
    }
}

fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut lines = vec![];
    let mut line = String::new();
    for word in text.split(' ') {
        if !line.is_empty() && line.chars().count() + 1 + word.chars().count() > width {
            lines.push(std::mem::take(&mut line));
            line.push(' ');
        }
        if !line.is_empty() && !line.ends_with(' ') {
            line.push(' ');
        }
        line.push_str(word);
    }
    if !line.trim().is_empty() {
        lines.push(line);
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(bare_key: BareKey) -> KeyWithModifier {
        KeyWithModifier::new(bare_key)
    }

    fn view() -> RulesView {
        let notifications = PaneNotifications {
            agent: "claude".to_owned(),
            all: Rules::from_text("done \"bell\"").unwrap(),
            ..Default::default()
        };
        RulesView::new(7, "Claude: tests".to_owned(), Some(notifications))
    }

    fn saved(outcome: Outcome) -> (String, Rules) {
        match outcome {
            Outcome::Save { target, rules } => (target, Rules::from_text(&rules).unwrap()),
            other => panic!("expected a save, got {:?}", other),
        }
    }

    #[test]
    fn changing_a_row_that_follows_broader_rules_starts_from_them() {
        let mut view = view();
        // (on "Done", "Desktop")
        assert_eq!(view.trigger(), Trigger::Done);
        let (target, rules) = saved(view.handle_key(&key(BareKey::Char(' '))));
        assert_eq!(target, "pane:7");
        let done = rules.get(Trigger::Done).unwrap();
        assert!(done.bell, "the broader rules' bell is kept");
        assert!(done.desktop);
    }

    #[test]
    fn tab_switches_scope_and_saves_go_there() {
        let mut view = view();
        view.handle_key(&key(BareKey::Tab));
        assert_eq!(view.scope, Scope::Agent);
        view.handle_key(&key(BareKey::Right));
        let (target, rules) = saved(view.handle_key(&key(BareKey::Char(' '))));
        assert_eq!(target, "agent:claude");
        assert_eq!(rules.get(Trigger::Done).unwrap().sound, Some(Sound::Ding));
        assert_eq!(view.take_pending_play(), Some(Sound::Ding));
        view.handle_key(&key(BareKey::Tab));
        assert_eq!(view.scope, Scope::All);
        view.handle_key(&key(BareKey::Tab));
        assert_eq!(view.scope, Scope::Pane);
    }

    #[test]
    fn a_row_can_follow_the_broader_rules_again() {
        let mut view = view();
        view.handle_key(&key(BareKey::Char(' ')));
        assert!(view.notifications.pane.get(Trigger::Done).is_some());
        let (_, rules) = saved(view.handle_key(&key(BareKey::Char('x'))));
        assert!(rules.is_empty());
        let (_, from) = view.notifications.resolve_from(Scope::Pane, Trigger::Done);
        assert_eq!(from, Scope::All);
    }

    #[test]
    fn a_narrow_pane_scrolls_to_the_selected_column() {
        let mut view = view();
        view.scroll_to_selected(73);
        assert_eq!(view.first_column, 0);
        view.column = Column::all().len() - 1;
        view.scroll_to_selected(73);
        assert!(view.first_column > 0);
        // (a click lands on the column drawn there)
        let first = view.first_column;
        view.click(GRID_Y + 1, LABEL_WIDTH);
        assert_eq!(view.column, first);
        // (all of them fit again)
        view.scroll_to_selected(200);
        assert_eq!(view.first_column, 0);
    }

    #[test]
    fn the_command_is_edited_and_saved_with_enter() {
        let mut view = view();
        view.column = Column::all().len() - 1;
        assert_eq!(view.handle_key(&key(BareKey::Enter)), Outcome::Changed);
        for c in "echo hi".chars() {
            view.handle_key(&key(BareKey::Char(c)));
        }
        let (_, rules) = saved(view.handle_key(&key(BareKey::Enter)));
        assert_eq!(
            rules.get(Trigger::Done).unwrap().command.as_deref(),
            Some("echo hi")
        );
        assert!(view.editing.is_none());
    }
}
