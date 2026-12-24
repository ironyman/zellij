//! The page that opens an agent in a new worktree: which agent, the name of the new branch (the
//! worktree goes in the repository's `.wt` folder, see `worktrees`), and a first prompt to send
//! the agent once it is ready. A card of the task board uses it for the branch only (its agent
//! and prompt are the card's).

use zellij_tile::prelude::*;

use crate::multiline;
use crate::text_edit::TextEdit;
use crate::worktrees;

/// Where the cursor is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Agent,
    Branch,
    Prompt,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Form {
    /// to know it again when git answers
    pub id: u64,
    /// the folder it was opened for
    pub cwd: String,
    /// the repository's main worktree, once git said
    pub main: Option<String>,
    /// the agent chosen (its name, eg. "claude")
    pub agent: String,
    pub branch: TextEdit,
    pub prompt: TextEdit,
    pub field: Field,
    /// a card of the task board: started in the new worktree (its agent and prompt are fixed)
    pub task: Option<(u64, String)>,
    /// creating the worktree (waiting for git)
    pub creating: bool,
    pub error: Option<String>,
    /// the width it was last drawn at (to move up and down the prompt's rows)
    cols: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Changed,
    /// create the worktree and open the agent
    Submit,
    Close,
    Unhandled,
}

/// What `Submit` asks for: checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub main: String,
    pub branch: String,
    pub agent: String,
    pub prompt: Option<String>,
}

/// The columns of the labels (and where the fields start).
const LABELS: usize = 11;

impl Form {
    /// `agent`: the one chosen first (the first installed one)
    pub fn new(id: u64, cwd: &str, agent: &str) -> Self {
        Form {
            id,
            cwd: cwd.to_owned(),
            main: None,
            agent: agent.to_owned(),
            branch: TextEdit::default(),
            prompt: TextEdit::default(),
            field: Field::Agent,
            task: None,
            creating: false,
            error: None,
            cols: 80,
        }
    }
    /// For a card of the board: its agent (command) and prompt; the branch named after it.
    pub fn for_card(id: u64, cwd: &str, task: u64, agent: &str, prompt: &str) -> Self {
        let branch = crate::board::branch_for(prompt);
        Form {
            branch: TextEdit::with_cursor(&branch, branch.chars().count()),
            field: Field::Branch,
            task: Some((task, prompt.to_owned())),
            ..Form::new(id, cwd, agent)
        }
    }
    fn fields(&self) -> &'static [Field] {
        if self.task.is_some() {
            &[Field::Branch]
        } else {
            &[Field::Agent, Field::Branch, Field::Prompt]
        }
    }
    fn move_field(&mut self, step: isize) {
        let fields = self.fields();
        let at = fields.iter().position(|f| *f == self.field).unwrap_or(0) as isize;
        let next = (at + step).rem_euclid(fields.len() as isize) as usize;
        self.field = fields[next];
    }
    fn choose_agent(&mut self, agents: &[(String, String)], step: isize) {
        if agents.is_empty() {
            return;
        }
        let at = agents
            .iter()
            .position(|(name, _)| *name == self.agent)
            .unwrap_or(0) as isize;
        let next = (at + step).rem_euclid(agents.len() as isize) as usize;
        self.agent = agents[next].0.clone();
    }
    /// What it asks for, or why it can't be done yet.
    pub fn request(&self) -> Result<Request, String> {
        let main = match (&self.main, &self.error) {
            (Some(main), _) => main.clone(),
            (None, Some(error)) => return Err(error.clone()),
            (None, None) => return Err("still looking for its repository".to_owned()),
        };
        let branch = worktrees::branch_name(&self.branch.text())?;
        let prompt = match &self.task {
            Some(_) => None,
            None => Some(self.prompt.text().trim().to_owned()).filter(|p| !p.is_empty()),
        };
        Ok(Request {
            main,
            branch,
            agent: self.agent.clone(),
            prompt,
        })
    }
    /// `agents`: the installed ones (name, label).
    pub fn handle_key(&mut self, key: &KeyWithModifier, agents: &[(String, String)]) -> Outcome {
        let cols = self.cols;
        if self.creating {
            return match key.bare_key {
                BareKey::Esc => Outcome::Close,
                _ => Outcome::Changed,
            };
        }
        let plain = key.has_no_modifiers();
        let shift = key.has_modifiers(&[KeyModifier::Shift]);
        let ctrl = key.has_modifiers(&[KeyModifier::Ctrl]);
        match key.bare_key {
            BareKey::Esc => return Outcome::Close,
            BareKey::Char('c') if ctrl => return Outcome::Close,
            BareKey::Enter if plain => return Outcome::Submit,
            BareKey::Char('s') if ctrl => return Outcome::Submit,
            BareKey::Tab if plain => self.move_field(1),
            BareKey::Tab if shift => self.move_field(-1),
            _ => {
                let width = prompt_width(cols);
                match self.field {
                    Field::Agent => match key.bare_key {
                        BareKey::Left | BareKey::Char('h') if plain => {
                            self.choose_agent(agents, -1)
                        },
                        BareKey::Right | BareKey::Char('l') | BareKey::Char(' ') if plain => {
                            self.choose_agent(agents, 1)
                        },
                        BareKey::Down | BareKey::Char('j') if plain => self.move_field(1),
                        BareKey::Up | BareKey::Char('k') if plain => self.move_field(-1),
                        // (its first letter picks it)
                        BareKey::Char(c) if plain || shift => {
                            let found = agents.iter().find(|(name, label)| {
                                name.starts_with(c.to_ascii_lowercase())
                                    || label.starts_with(c.to_ascii_uppercase())
                            });
                            match found {
                                Some((name, _)) => self.agent = name.clone(),
                                None => return Outcome::Unhandled,
                            }
                        },
                        _ => return Outcome::Unhandled,
                    },
                    Field::Branch => match key.bare_key {
                        BareKey::Down if plain && self.task.is_none() => self.move_field(1),
                        BareKey::Up if plain && self.task.is_none() => self.move_field(-1),
                        // (one line)
                        BareKey::Enter | BareKey::Up | BareKey::Down => {},
                        _ => {
                            if !multiline::edit_key(&mut self.branch, usize::MAX, key, false) {
                                return Outcome::Unhandled;
                            }
                        },
                    },
                    Field::Prompt => match key.bare_key {
                        BareKey::Up if plain => {
                            if !self.prompt.vertical(-1, width) {
                                self.move_field(-1);
                            }
                        },
                        BareKey::Down if plain => {
                            self.prompt.vertical(1, width);
                        },
                        _ => {
                            if !multiline::edit_key(&mut self.prompt, width, key, false) {
                                return Outcome::Unhandled;
                            }
                        },
                    },
                }
            },
        }
        self.error = self.error.take().filter(|_| self.main.is_none());
        Outcome::Changed
    }
    pub fn hints(&self) -> &'static str {
        if self.creating {
            return "creating the worktree…  <Esc> close";
        }
        if self.task.is_some() {
            return "<Enter> create it and start the card  <Esc> back to the board";
        }
        match self.field {
            Field::Agent => "<←→> agent  <Tab> next  <Enter> create, open it  <Esc> close",
            Field::Branch => "<Tab> next  <Enter> create, open the agent  <Esc> close",
            Field::Prompt => "<Alt Enter> new line  <Tab> next  <Enter> create, open the agent",
        }
    }
    pub fn keys() -> Vec<(&'static str, String)> {
        vec![
            ("Tab / Shift Tab", "next / previous field".to_owned()),
            ("← → (or its first letter)", "choose the agent".to_owned()),
            (
                "Enter / Ctrl s",
                "create the worktree and open the agent".to_owned(),
            ),
            ("Alt Enter", "a new line in the prompt".to_owned()),
            ("Esc", "close".to_owned()),
        ]
    }
    /// Draws the page in `rows` × `cols` (its footer is the caller's, below).
    pub fn render(&mut self, agents: &[(String, String)], rows: usize, cols: usize) {
        self.cols = cols;
        let line = |text: Text, y: usize| print_text_with_coordinates(text, 0, y, Some(cols), None);
        let title = match &self.task {
            Some(_) => " Start the card in a new worktree and branch",
            None => " Open an agent in a new worktree and branch",
        };
        line(Text::from(title).color_range(2, ..), 0);
        let repository = match (&self.main, &self.error) {
            (Some(main), _) => format!(" in {}", crate::agents::home_as_tilde(main)),
            (None, Some(_)) => format!(" in {}", crate::agents::home_as_tilde(&self.cwd)),
            (None, None) => " looking for the repository…".to_owned(),
        };
        line(
            Text::from(crate::truncate_start(&repository, cols)).dim_all(),
            1,
        );
        // the agent
        let mark = |field: Field| if self.field == field { "▌" } else { " " };
        let label = |field: Field, name: &str| {
            let text = format!("{}{:<width$}", mark(field), name, width = LABELS - 1);
            Text::from(text).color_range(if self.field == field { 3 } else { 0 }, ..)
        };
        print_text_with_coordinates(label(Field::Agent, "Agent"), 0, 3, None, None);
        match &self.task {
            Some(_) => {
                let text = format!("{}  (the card's)", self.agent);
                print_text_with_coordinates(
                    Text::from(crate::truncate(&text, cols.saturating_sub(LABELS))).dim_all(),
                    LABELS,
                    3,
                    None,
                    None,
                );
            },
            None if agents.is_empty() => {
                print_text_with_coordinates(
                    Text::from("none installed").error_color_all(),
                    LABELS,
                    3,
                    None,
                    None,
                );
            },
            None => {
                let mut text = String::new();
                let mut chosen = None;
                for (name, agent_label) in agents {
                    let start = text.chars().count();
                    if *name == self.agent {
                        text.push_str(&format!("‹ {} ›", agent_label));
                        chosen = Some(start..text.chars().count());
                    } else {
                        text.push_str(&format!("  {}  ", agent_label));
                    }
                    text.push(' ');
                }
                let mut shown = Text::from(crate::truncate(&text, cols.saturating_sub(LABELS)));
                if let Some(range) = chosen {
                    shown = shown.color_range(3, range);
                }
                print_text_with_coordinates(shown, LABELS, 3, None, None);
            },
        }
        // the branch
        print_text_with_coordinates(label(Field::Branch, "Branch"), 0, 5, None, None);
        let width = cols.saturating_sub(LABELS + 1).max(1);
        multiline::render_box(
            &self.branch,
            LABELS + 2,
            5,
            width.saturating_sub(2),
            1,
            "the new branch's name",
            self.field == Field::Branch,
        );
        let branch = if self.branch.text().trim().is_empty() {
            "<branch>".to_owned()
        } else {
            worktrees::branch_name(&self.branch.text()).unwrap_or_else(|e| e)
        };
        let main = self.main.as_deref().unwrap_or(&self.cwd);
        let place = format!(
            "→ {}",
            crate::truncate_start(
                &worktrees::worktree_path(&crate::agents::home_as_tilde(main), &branch),
                width.saturating_sub(2)
            )
        );
        print_text_with_coordinates(Text::from(place).dim_all(), LABELS, 6, None, None);
        // the first prompt
        print_text_with_coordinates(label(Field::Prompt, "Prompt"), 0, 8, None, None);
        let height = rows.saturating_sub(11).max(1);
        match &self.task {
            Some((_, prompt)) => {
                let shown = TextEdit::new(prompt);
                multiline::render_box(
                    &shown,
                    LABELS + 2,
                    8,
                    prompt_width(cols),
                    height.min(4),
                    "",
                    false,
                );
            },
            None => multiline::render_box(
                &self.prompt,
                LABELS + 2,
                8,
                prompt_width(cols),
                height,
                "optional: sent to the agent once it's ready",
                self.field == Field::Prompt,
            ),
        }
        if let Some(error) = &self.error {
            line(
                Text::from(crate::truncate(&format!(" {}", error), cols)).error_color_all(),
                rows.saturating_sub(2),
            );
        }
    }
}

fn prompt_width(cols: usize) -> usize {
    cols.saturating_sub(LABELS + 3).max(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(bare: BareKey) -> KeyWithModifier {
        KeyWithModifier::new(bare)
    }
    fn agents() -> Vec<(String, String)> {
        vec![
            ("claude".to_owned(), "Claude".to_owned()),
            ("opencode".to_owned(), "OpenCode".to_owned()),
        ]
    }

    #[test]
    fn it_asks_for_the_agent_the_branch_and_a_first_prompt() {
        let mut form = Form::new(1, "/repo", "claude");
        assert_eq!(
            form.request(),
            Err("still looking for its repository".to_owned())
        );
        form.main = Some("/repo".to_owned());
        assert_eq!(
            form.handle_key(&key(BareKey::Right), &agents()),
            Outcome::Changed
        );
        assert_eq!(form.agent, "opencode");
        form.handle_key(&key(BareKey::Tab), &agents());
        for c in "Fix the bar".chars() {
            form.handle_key(&key(BareKey::Char(c)), &agents());
        }
        assert!(form.request().is_ok_and(|r| r.prompt.is_none()));
        form.handle_key(&key(BareKey::Tab), &agents());
        assert_eq!(form.field, Field::Prompt);
        for c in "/new".chars() {
            form.handle_key(&key(BareKey::Char(c)), &agents());
        }
        form.handle_key(
            &KeyWithModifier::new(BareKey::Enter).with_alt_modifier(),
            &agents(),
        );
        form.handle_key(&key(BareKey::Char('x')), &agents());
        assert_eq!(
            form.handle_key(&key(BareKey::Enter), &agents()),
            Outcome::Submit
        );
        assert_eq!(
            form.request(),
            Ok(Request {
                main: "/repo".to_owned(),
                branch: "Fix-the-bar".to_owned(),
                agent: "opencode".to_owned(),
                prompt: Some("/new\nx".to_owned()),
            })
        );
    }

    #[test]
    fn a_card_only_asks_for_its_branch() {
        let mut form = Form::for_card(1, "/repo", 7, "claude", "Fix the bar please");
        assert_eq!(form.field, Field::Branch);
        assert_eq!(form.branch.text(), "fix-the-bar-please");
        form.handle_key(&key(BareKey::Tab), &agents());
        assert_eq!(form.field, Field::Branch);
        form.main = Some("/repo".to_owned());
        assert_eq!(form.request().map(|r| r.prompt), Ok(None));
    }

    #[test]
    fn a_folder_that_is_not_a_repository_says_so() {
        let mut form = Form::new(1, "/tmp", "claude");
        form.error = Some("not a git repository".to_owned());
        form.handle_key(&key(BareKey::Char('x')), &agents());
        assert_eq!(form.request(), Err("not a git repository".to_owned()));
    }
}
