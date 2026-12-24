//! The task board: the AI tasks as cards in three columns, To do, Running and Review. Starting a
//! card creates a branch and a worktree for it (`<repository>/.wt/<branch>`) and runs its agent
//! there; the card moves to Running while the agent works (or needs you), and to Review when it
//! goes idle or exits. In Review: go to the agent, review its changes (comments for it, see
//! `review`), merge its branch, archive it (and remove its worktree).

use zellij_tile::prelude::*;

use crate::tasks::{self, RunStatus, Task, TaskState};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Column {
    ToDo,
    Running,
    Review,
}

impl Column {
    pub const ALL: [Column; 3] = [Column::ToDo, Column::Running, Column::Review];
    pub fn title(self) -> &'static str {
        match self {
            Column::ToDo => "To do",
            Column::Running => "Running",
            Column::Review => "Review",
        }
    }
    fn index(self) -> usize {
        self as usize
    }
}

/// A card: a task, as the board shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Card {
    pub id: u64,
    pub title: String,
    pub agent: String,
    pub branch: Option<String>,
    pub column: Column,
    pub needs_you: bool,
    /// eg. "working · 3m", "done 2m ago", "at 09:00"
    pub detail: String,
}

/// The cards of the tasks, by column (the latest change first; To do in the order created).
/// `live`: the state of the agent of a task, when its pane is in this session.
pub fn cards(
    tasks: &[Task],
    live: impl Fn(&Task) -> Option<ProgramState>,
    now: u64,
    offset: i32,
) -> [Vec<Card>; 3] {
    let mut columns: [Vec<Card>; 3] = [vec![], vec![], vec![]];
    for task in tasks.iter().filter(|task| !task.archived) {
        let since = |at: Option<u64>| {
            at.map(|at| tasks::format_duration(now.saturating_sub(at)))
                .unwrap_or_default()
        };
        let (column, needs_you, detail) = match live(task) {
            Some(ProgramState::Blocked) => (Column::Running, true, "needs you".to_owned()),
            Some(ProgramState::Working) => (
                Column::Running,
                false,
                format!("working · {}", since(task.run_updated)),
            ),
            Some(state) => (
                Column::Review,
                false,
                match state {
                    ProgramState::Error => {
                        format!("stopped (error) {} ago", since(task.run_updated))
                    },
                    _ => format!("done {} ago", since(task.run_updated)),
                },
            ),
            None => match task.state(now) {
                TaskState::Running | TaskState::NeedsInput => (
                    Column::Running,
                    false,
                    format!("working · {}", since(task.run_updated)),
                ),
                TaskState::Idle => (
                    Column::Review,
                    false,
                    format!("done {} ago", since(task.run_updated)),
                ),
                TaskState::Ended => (
                    Column::Review,
                    false,
                    match task.run_status {
                        Some(RunStatus::Exited(Some(code))) if code != 0 => {
                            format!("exited ({}) {} ago", code, since(task.run_updated))
                        },
                        _ => format!("ended {} ago", since(task.run_updated)),
                    },
                ),
                TaskState::NotStarted => (
                    Column::ToDo,
                    false,
                    match (task.at, task.usage_below) {
                        (_, Some(below)) => format!("when usage < {}%", below),
                        (Some(at), _) if at > now => {
                            format!("at {}", tasks::format_time(at, now, offset))
                        },
                        _ => "not started".to_owned(),
                    },
                ),
            },
        };
        let title = task
            .prompt
            .lines()
            .find(|line| !line.trim().is_empty())
            .unwrap_or_default()
            .trim()
            .to_owned();
        columns[column.index()].push(Card {
            id: task.id,
            title,
            agent: task.agent.clone(),
            branch: task.branch.clone(),
            column,
            needs_you,
            detail,
        });
    }
    // (the latest first, in Running and Review)
    for column in [Column::Running, Column::Review] {
        columns[column.index()].sort_by_key(|card| {
            std::cmp::Reverse(
                tasks
                    .iter()
                    .find(|task| task.id == card.id)
                    .and_then(|task| task.run_updated)
                    .unwrap_or(0),
            )
        });
    }
    columns
}

/// A branch name for a task, from its prompt: its first words, eg. "fix-the-login-bug".
pub fn branch_for(prompt: &str) -> String {
    let words: Vec<String> = prompt
        .split_whitespace()
        .map(|word| {
            word.chars()
                .filter(|c| c.is_alphanumeric() || *c == '-')
                .collect::<String>()
                .to_lowercase()
        })
        .filter(|word| !word.is_empty())
        .take(5)
        .collect();
    let name = words.join("-");
    let name: String = name.chars().take(40).collect();
    let name = name.trim_matches('-').to_owned();
    if name.is_empty() {
        "task".to_owned()
    } else {
        name
    }
}

/// What a key or a click on the board comes to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Changed,
    Unhandled,
    Close,
    /// a new card (the task form)
    New,
    Edit(u64),
    /// start it: a worktree, then its agent there
    Start(u64),
    /// go to its agent (or open one in its worktree, if its pane is gone)
    Open(u64),
    Review(u64),
    Merge(u64),
    Archive {
        id: u64,
        remove_worktree: bool,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BoardView {
    pub column: usize,
    pub selected: [usize; 3],
    /// archiving this card: asks first (and whether to remove its worktree)
    pub confirm_archive: Option<u64>,
    /// where the cards were last drawn, to click them
    pub hits: Hits,
}

/// The places of the cards as last drawn: (first row, last row, first column, last column,
/// column, index).
pub type Hits = Vec<(usize, usize, usize, usize, usize, usize)>;

impl BoardView {
    fn selected_card<'a>(&self, columns: &'a [Vec<Card>; 3]) -> Option<&'a Card> {
        columns[self.column].get(self.selected[self.column])
    }

    pub fn handle_key(&mut self, key: &KeyWithModifier, columns: &[Vec<Card>; 3]) -> Action {
        if let Some(id) = self.confirm_archive {
            self.confirm_archive = None;
            return match key.bare_key {
                BareKey::Char('y') => Action::Archive {
                    id,
                    remove_worktree: true,
                },
                BareKey::Char('a') => Action::Archive {
                    id,
                    remove_worktree: false,
                },
                _ => Action::Changed,
            };
        }
        let plain = key.has_no_modifiers();
        let card = self.selected_card(columns).cloned();
        match key.bare_key {
            BareKey::Left | BareKey::Char('h') if plain => {
                self.column = self.column.saturating_sub(1);
            },
            BareKey::Right | BareKey::Char('l') if plain => {
                self.column = (self.column + 1).min(2);
            },
            BareKey::Tab if plain => self.column = (self.column + 1) % 3,
            BareKey::Up | BareKey::Char('k') if plain => {
                self.selected[self.column] = self.selected[self.column].saturating_sub(1);
            },
            BareKey::Down | BareKey::Char('j') if plain => {
                let len = columns[self.column].len();
                self.selected[self.column] =
                    (self.selected[self.column] + 1).min(len.saturating_sub(1));
            },
            BareKey::Char('n') if plain => return Action::New,
            BareKey::Char('e') if plain => {
                if let Some(card) = card {
                    return Action::Edit(card.id);
                }
            },
            BareKey::Enter if plain => {
                if let Some(card) = card {
                    return match card.column {
                        Column::ToDo => Action::Start(card.id),
                        _ => Action::Open(card.id),
                    };
                }
            },
            BareKey::Char('s') if plain => {
                if let Some(card) = card.filter(|card| card.column == Column::ToDo) {
                    return Action::Start(card.id);
                }
            },
            BareKey::Char('r') if plain => {
                if let Some(card) = card {
                    return Action::Review(card.id);
                }
            },
            BareKey::Char('m') if plain => {
                if let Some(card) = card {
                    return Action::Merge(card.id);
                }
            },
            BareKey::Char('x') | BareKey::Delete if plain => {
                if let Some(card) = card {
                    self.confirm_archive = Some(card.id);
                }
            },
            BareKey::Esc | BareKey::Char('q') if plain => return Action::Close,
            BareKey::Char('c') if key.has_modifiers(&[KeyModifier::Ctrl]) => return Action::Close,
            _ => return Action::Unhandled,
        }
        Action::Changed
    }

    /// A click at `line`, `column` of the page: selects the card there.
    pub fn click(&mut self, line: usize, x: usize) -> bool {
        match self.hits.iter().find(|(top, bottom, left, right, _, _)| {
            line >= *top && line <= *bottom && x >= *left && x <= *right
        }) {
            Some((_, _, _, _, column, index)) => {
                self.column = *column;
                self.selected[*column] = *index;
                true
            },
            None => false,
        }
    }

    pub fn hints(&self, columns: &[Vec<Card>; 3]) -> &'static str {
        if self.confirm_archive.is_some() {
            return "<y> archive, remove its worktree and branch  <a> archive, keep them  <Esc> no";
        }
        match self.selected_card(columns).map(|card| card.column) {
            Some(Column::ToDo) => {
                "<Enter> start (new worktree)  <e> edit  <x> archive  <n> new  <←→> column"
            },
            Some(_) => "<Enter> go to  <r> review  <m> merge  <x> archive  <n> new  <←→> column",
            None => "<n> new card  <←→> column  <Esc> close",
        }
    }

    pub fn keys() -> Vec<(&'static str, String)> {
        vec![
            ("<←→> <h l> <Tab>", "the column".to_owned()),
            ("<↑↓> <j k>", "the card".to_owned()),
            ("<n>", "a new card (an AI task)".to_owned()),
            (
                "<Enter> <s>",
                "start the card: a branch and worktree for it, its agent there".to_owned(),
            ),
            (
                "<Enter>",
                "(running, in review) go to its agent, or open one in its worktree".to_owned(),
            ),
            ("<e>", "edit the card".to_owned()),
            (
                "<r>",
                "review its changes: comments on lines, sent to its agent".to_owned(),
            ),
            ("<m>", "merge its branch into the repository's".to_owned()),
            ("<x>", "archive it (and remove its worktree)".to_owned()),
            ("<Esc> <q>", "close".to_owned()),
        ]
    }

    /// Draws the board in `rows` × `cols` (its header first).
    pub fn render(&mut self, columns: &[Vec<Card>; 3], rows: usize, cols: usize) {
        let mut hits = vec![];
        for (index, column) in columns.iter().enumerate() {
            self.selected[index] = self.selected[index].min(column.len().saturating_sub(1));
        }
        let header = format!(
            " Task board · {} to do · {} running · {} to review",
            columns[0].len(),
            columns[1].len(),
            columns[2].len()
        );
        print_text_with_coordinates(
            Text::from(crate::truncate(&header, cols)).color_range(2, 1..11),
            0,
            0,
            Some(cols),
            None,
        );
        if let Some(id) = self.confirm_archive {
            let title = columns
                .iter()
                .flatten()
                .find(|card| card.id == id)
                .map_or(String::new(), |card| card.title.clone());
            let line = format!(" Archive \"{}\"?", title);
            print_text_with_coordinates(
                Text::from(crate::truncate(&line, cols)).color_range(3, ..),
                0,
                1,
                Some(cols),
                None,
            );
        }
        // side by side when there is room, else the column selected (and tabs for the others)
        let side_by_side = cols >= 66;
        let shown: Vec<usize> = if side_by_side {
            vec![0, 1, 2]
        } else {
            vec![self.column]
        };
        let width = if side_by_side { (cols - 2) / 3 } else { cols };
        let top = 2;
        for (slot, column_index) in shown.iter().enumerate() {
            let x = slot * (width + 1);
            let column = Column::ALL[*column_index];
            let focused = *column_index == self.column;
            let title = if side_by_side {
                format!(" {} ({}) ", column.title(), columns[*column_index].len())
            } else {
                Column::ALL
                    .iter()
                    .map(|c| {
                        if *c == column {
                            format!("[{} {}]", c.title(), columns[c.index()].len())
                        } else {
                            format!(" {} {} ", c.title(), columns[c.index()].len())
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(" ")
            };
            let fill = width.saturating_sub(title.chars().count());
            let line = format!("{}{}", title, "─".repeat(fill));
            let mut text = Text::from(crate::truncate(&line, width));
            text = if focused {
                text.color_range(2, ..title.chars().count())
            } else {
                text.dim_all()
            };
            print_text_with_coordinates(text, x, top, Some(width), None);
            // the cards: three rows each, and a row between them
            const CARD_ROWS: usize = 4;
            let room = rows.saturating_sub(top + 2) / CARD_ROWS;
            let cards = &columns[*column_index];
            let selected = self.selected[*column_index];
            let first = (selected + 1).saturating_sub(room.max(1));
            if cards.is_empty() {
                let empty = match column {
                    Column::ToDo => " no cards: <n> adds one",
                    Column::Running => " nothing running",
                    Column::Review => " nothing to review",
                };
                print_text_with_coordinates(
                    Text::from(crate::truncate(empty, width)).dim_all(),
                    x,
                    top + 1,
                    Some(width),
                    None,
                );
            }
            for (row, (index, card)) in cards.iter().enumerate().skip(first).take(room).enumerate()
            {
                let y = top + 1 + row * CARD_ROWS;
                let is_selected = focused && index == selected;
                let bar = if card.needs_you { "!" } else { "▌" };
                let lines = [
                    format!("{} {}", bar, card.title),
                    format!(
                        "  {}{}",
                        card.agent,
                        card.branch
                            .as_ref()
                            .map_or(String::new(), |branch| format!(" · {}", branch))
                    ),
                    format!("  {}", card.detail),
                ];
                for (part, line) in lines.iter().enumerate() {
                    let line = format!("{:<width$}", crate::truncate(line, width));
                    let mut text = Text::from(line.as_str());
                    text = match part {
                        0 if card.needs_you => text.error_color_range(0..1),
                        0 => text.color_range(column.index().min(3), 0..1),
                        _ => text.dim_all(),
                    };
                    if part == 2 && card.needs_you {
                        text = text.error_color_all();
                    }
                    if is_selected {
                        text = text.selected();
                    }
                    print_text_with_coordinates(text, x, y + part, Some(width), None);
                }
                hits.push((y, y + 2, x, x + width - 1, *column_index, index));
            }
        }
        self.hits = hits;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn task(id: u64, prompt: &str) -> Task {
        Task {
            id,
            prompt: prompt.to_owned(),
            cwd: "/tmp/repo".to_owned(),
            agent: "claude".to_owned(),
            ..Default::default()
        }
    }

    #[test]
    fn the_cards_follow_their_agents() {
        let now = 1_000_000;
        let mut running = task(2, "fix the bar");
        running.last_run = Some(now - 60);
        running.run_status = Some(RunStatus::Running);
        running.run_updated = Some(now - 60);
        running.last_pane = Some(7);
        let mut done = task(3, "write docs");
        done.last_run = Some(now - 600);
        done.run_status = Some(RunStatus::Done);
        done.run_updated = Some(now - 120);
        let mut archived = task(4, "old");
        archived.archived = true;
        let tasks = vec![
            task(1, "\n  add a board\nwith columns"),
            running,
            done,
            archived,
        ];
        // (the agent of task 2 asks for something)
        let columns = cards(
            &tasks,
            |task| (task.last_pane == Some(7)).then_some(ProgramState::Blocked),
            now,
            0,
        );
        let ids = |column: &Vec<Card>| column.iter().map(|card| card.id).collect::<Vec<_>>();
        assert_eq!(ids(&columns[0]), [1]);
        assert_eq!(columns[0][0].title, "add a board");
        assert_eq!(ids(&columns[1]), [2]);
        assert!(columns[1][0].needs_you);
        assert_eq!(ids(&columns[2]), [3]);
        assert_eq!(columns[2][0].detail, "done 2m ago");
        // it went idle: to review
        let columns = cards(
            &tasks,
            |task| (task.last_pane == Some(7)).then_some(ProgramState::Idle),
            now,
            0,
        );
        assert_eq!(ids(&columns[2]), [2, 3]);
    }

    #[test]
    fn a_branch_is_named_after_the_prompt() {
        assert_eq!(
            branch_for("Fix the login bug, please!"),
            "fix-the-login-bug-please"
        );
        assert_eq!(branch_for("  ?? "), "task");
    }

    #[test]
    fn enter_starts_a_card_to_do_and_goes_to_one_running() {
        let card = |id, column| Card {
            id,
            title: String::new(),
            agent: "claude".to_owned(),
            branch: None,
            column,
            needs_you: false,
            detail: String::new(),
        };
        let columns = [
            vec![card(1, Column::ToDo)],
            vec![card(2, Column::Running)],
            vec![],
        ];
        let mut view = BoardView::default();
        let enter = KeyWithModifier::new(BareKey::Enter);
        assert_eq!(view.handle_key(&enter, &columns), Action::Start(1));
        view.handle_key(&KeyWithModifier::new(BareKey::Right), &columns);
        assert_eq!(view.handle_key(&enter, &columns), Action::Open(2));
        view.handle_key(&KeyWithModifier::new(BareKey::Char('x')), &columns);
        assert_eq!(
            view.handle_key(&KeyWithModifier::new(BareKey::Char('a')), &columns),
            Action::Archive {
                id: 2,
                remove_worktree: false
            }
        );
    }
}
