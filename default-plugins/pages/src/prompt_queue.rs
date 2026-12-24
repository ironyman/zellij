//! Prompts queued for an AI agent's pane: sent to it one after the other, each when it goes idle
//! (eg. "/new", then "do this thing"). Configured on a page of their own (from the agent's menu in
//! "Agent status"): a list, each prompt edited on a page under it.

use std::collections::BTreeMap;

use zellij_tile::prelude::*;

use crate::text_edit::TextEdit;

/// After a prompt is sent, how long the agent may stay idle before the next one goes (a command
/// like "/new" doesn't make it work, so it never "becomes" idle).
pub const SETTLE_MS: u64 = 5_000;
/// After a prompt is typed in, when it is submitted (Enter): apart, so that the agent takes the
/// text first.
pub const ENTER_AFTER_MS: u64 = 300;

/// Milliseconds since the epoch.
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// What an agent's pane does, as far as its queue goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Activity {
    Busy,
    Ready,
}

impl Activity {
    pub fn of(state: ProgramState) -> Activity {
        match state {
            ProgramState::Working | ProgramState::Blocked => Activity::Busy,
            _ => Activity::Ready,
        }
    }
}

/// Where a queue is at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// waits for the agent to be idle (`seen_busy`: it worked since the queue started)
    Waiting { seen_busy: bool },
    /// a prompt was sent at `at_ms`: the next one goes when the agent worked and went idle
    /// again, or stayed idle for `SETTLE_MS`
    Sent { at_ms: u64, seen_busy: bool },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Queue {
    pub prompts: Vec<String>,
    pub phase: Phase,
}

impl Default for Queue {
    fn default() -> Self {
        Queue {
            prompts: vec![],
            phase: Phase::Waiting { seen_busy: false },
        }
    }
}

/// Something to write to an agent's pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Write {
    pub pane_id: u32,
    pub chars: String,
}

/// The queues, by pane (a terminal pane's id), and the Enters still to press.
#[derive(Debug, Default)]
pub struct Queues {
    by_pane: BTreeMap<u32, Queue>,
    // (pane, when): the Enter that submits a prompt typed in
    enters: Vec<(u32, u64)>,
}

impl Queues {
    pub fn get(&self, pane_id: u32) -> Option<&Queue> {
        self.by_pane.get(&pane_id)
    }
    pub fn prompts(&self, pane_id: u32) -> &[String] {
        self.by_pane
            .get(&pane_id)
            .map_or(&[], |queue| queue.prompts.as_slice())
    }
    /// The prompts of the pane, to change (its queue starts, waiting, if it had none).
    pub fn prompts_mut(&mut self, pane_id: u32) -> &mut Vec<String> {
        &mut self.by_pane.entry(pane_id).or_default().prompts
    }
    /// How many prompts are queued for the pane.
    pub fn len(&self, pane_id: u32) -> usize {
        self.prompts(pane_id).len()
    }
    /// Takes the state of the agents (`activity` of a pane; none when it closed or is no
    /// agent's anymore) at `now_ms`: what to write to them.
    pub fn tick(&mut self, now_ms: u64, activity: impl Fn(u32) -> Option<Activity>) -> Vec<Write> {
        let mut writes = vec![];
        self.by_pane
            .retain(|pane_id, _| activity(*pane_id).is_some());
        self.enters.retain(|(pane_id, at_ms)| {
            if *at_ms > now_ms {
                return true;
            }
            writes.push(Write {
                pane_id: *pane_id,
                chars: "\r".to_owned(),
            });
            false
        });
        let mut sent = vec![];
        for (pane_id, queue) in self.by_pane.iter_mut() {
            let Some(activity) = activity(*pane_id) else {
                continue;
            };
            let busy = activity == Activity::Busy;
            let due = match &mut queue.phase {
                Phase::Waiting { seen_busy } => {
                    *seen_busy |= busy;
                    // (idle already: the first goes now)
                    !busy
                },
                Phase::Sent { at_ms, seen_busy } => {
                    *seen_busy |= busy;
                    !busy && (*seen_busy || now_ms >= *at_ms + SETTLE_MS)
                },
            };
            if due {
                match send_next(*pane_id, queue, now_ms) {
                    Some(write) => {
                        writes.push(write);
                        sent.push(*pane_id);
                    },
                    // (the last one was done: a prompt queued now waits for the agent to work)
                    None => queue.phase = Phase::Waiting { seen_busy: false },
                }
            }
        }
        for pane_id in sent {
            self.enters.push((pane_id, now_ms + ENTER_AFTER_MS));
        }
        self.by_pane.retain(|_, queue| {
            !queue.prompts.is_empty() || matches!(queue.phase, Phase::Sent { .. })
        });
        writes
    }
    /// Sends the pane's next prompt now (whatever the agent does).
    pub fn send_now(&mut self, pane_id: u32, now_ms: u64) -> Option<Write> {
        let queue = self.by_pane.get_mut(&pane_id)?;
        let write = send_next(pane_id, queue, now_ms)?;
        self.enters.push((pane_id, now_ms + ENTER_AFTER_MS));
        Some(write)
    }
    /// When to look again: when an Enter is due, or a sent prompt settles.
    pub fn next_due_ms(&self) -> Option<u64> {
        let enters = self.enters.iter().map(|(_, at_ms)| *at_ms);
        let settles = self.by_pane.values().filter_map(|queue| match queue.phase {
            Phase::Sent {
                at_ms,
                seen_busy: false,
            } if !queue.prompts.is_empty() => Some(at_ms + SETTLE_MS),
            _ => None,
        });
        enters.chain(settles).min()
    }
}

fn send_next(pane_id: u32, queue: &mut Queue, now_ms: u64) -> Option<Write> {
    if queue.prompts.is_empty() {
        return None;
    }
    let prompt = queue.prompts.remove(0);
    queue.phase = Phase::Sent {
        at_ms: now_ms,
        seen_busy: false,
    };
    Some(Write {
        pane_id,
        chars: typed(&prompt),
    })
}

/// What to type for a prompt: as it is when it is one line, else pasted (a bracketed paste, so
/// that its lines don't each submit it), the lines ending as a terminal's paste ends them.
pub fn typed(prompt: &str) -> String {
    let prompt = prompt.trim_end_matches(['\n', '\r']);
    if prompt.contains('\n') {
        format!(
            "\x1b[200~{}\x1b[201~",
            prompt.replace("\r\n", "\n").replace('\n', "\r")
        )
    } else {
        prompt.to_owned()
    }
}

/// The page of a pane's queue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueueView {
    pub pane_id: u32,
    /// the agent and what it works on, eg. "Claude: fix the bar"
    pub title: String,
    /// the prompt selected (the row after the last: "Add a prompt")
    pub selected: usize,
    /// the prompt edited, on the page under the list
    pub editing: Option<Editing>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Editing {
    /// the prompt (none: a new one, added at the end)
    pub index: Option<usize>,
    pub text: TextEdit,
    pub width: usize,
}

/// What a key on the page comes to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Nothing,
    /// drawn again
    Changed,
    /// the next prompt goes now
    SendNow,
    Close,
    /// not a key of the page
    Unhandled,
}

impl QueueView {
    pub fn new(pane_id: u32, title: String) -> Self {
        QueueView {
            pane_id,
            title,
            selected: 0,
            editing: None,
        }
    }
    pub fn handle_key(&mut self, queues: &mut Queues, key: &KeyWithModifier) -> Outcome {
        if self.editing.is_some() {
            return self.handle_editing_key(queues, key);
        }
        let plain = key.has_no_modifiers();
        let ctrl = key.has_modifiers(&[KeyModifier::Ctrl]);
        let moving = key.has_modifiers(&[KeyModifier::Alt])
            || key.has_modifiers(&[KeyModifier::Shift])
            || ctrl;
        let len = queues.len(self.pane_id);
        self.selected = self.selected.min(len);
        match key.bare_key {
            BareKey::Esc => return Outcome::Close,
            BareKey::Char('c') if ctrl => return Outcome::Close,
            BareKey::Char('s') if plain => return Outcome::SendNow,
            BareKey::Up if moving => {
                if self.selected > 0 && self.selected < len {
                    queues
                        .prompts_mut(self.pane_id)
                        .swap(self.selected, self.selected - 1);
                    self.selected -= 1;
                }
            },
            BareKey::Down if moving => {
                if self.selected + 1 < len {
                    queues
                        .prompts_mut(self.pane_id)
                        .swap(self.selected, self.selected + 1);
                    self.selected += 1;
                }
            },
            BareKey::Up if plain => self.selected = self.selected.saturating_sub(1),
            BareKey::Down if plain => self.selected = (self.selected + 1).min(len),
            BareKey::Home if plain => self.selected = 0,
            BareKey::End if plain => self.selected = len,
            BareKey::Enter if plain => {
                let (index, text) = match queues.prompts(self.pane_id).get(self.selected) {
                    Some(prompt) => (Some(self.selected), prompt.clone()),
                    None => (None, String::new()),
                };
                self.editing = Some(Editing {
                    index,
                    text: TextEdit::new(&text),
                    width: 40,
                });
            },
            BareKey::Char('a') | BareKey::Char('n') if plain => {
                self.editing = Some(Editing {
                    index: None,
                    text: TextEdit::new(""),
                    width: 40,
                });
            },
            BareKey::Delete | BareKey::Char('x') | BareKey::Char('d') if plain => {
                if self.selected < len {
                    queues.prompts_mut(self.pane_id).remove(self.selected);
                    self.selected = self.selected.min(len - 1);
                }
            },
            _ => return Outcome::Unhandled,
        }
        Outcome::Changed
    }
    fn handle_editing_key(&mut self, queues: &mut Queues, key: &KeyWithModifier) -> Outcome {
        let Some(editing) = self.editing.as_mut() else {
            return Outcome::Nothing;
        };
        let ctrl = key.has_modifiers(&[KeyModifier::Ctrl]);
        let edit = &mut editing.text;
        match key.bare_key {
            BareKey::Esc => self.editing = None,
            BareKey::Char('s') if ctrl => {
                let text = edit.text().trim_end().to_owned();
                let index = editing.index;
                self.editing = None;
                let prompts = queues.prompts_mut(self.pane_id);
                match index {
                    Some(index) if index < prompts.len() => {
                        if text.trim().is_empty() {
                            prompts.remove(index);
                        } else {
                            prompts[index] = text;
                        }
                    },
                    _ if text.trim().is_empty() => {},
                    _ => {
                        prompts.push(text);
                        self.selected = prompts.len() - 1;
                    },
                }
            },
            _ => {
                let width = editing.width;
                if !crate::multiline::edit_key(&mut editing.text, width, key, true) {
                    return Outcome::Unhandled;
                }
            },
        }
        Outcome::Changed
    }
    /// The keys, for the footer.
    pub fn hints(&self) -> &'static str {
        if self.editing.is_some() {
            "<Ctrl s> save  <Enter> new line  <Esc> back, without saving"
        } else {
            "<Enter> edit  <a> add  <x> delete  <Alt ↑↓> move  <s> send the next now  <Esc> close"
        }
    }
    /// What the keys do, for the page that lists them.
    pub fn keys(&self) -> Vec<(&'static str, String)> {
        if self.editing.is_some() {
            vec![
                (
                    "<Ctrl s>",
                    "save the prompt (an empty one is deleted)".to_owned(),
                ),
                ("<Enter>", "a new line".to_owned()),
                ("<Esc>", "back to the list, without saving".to_owned()),
            ]
        } else {
            vec![
                (
                    "<Enter>",
                    "edit the prompt (on \"Add a prompt\": a new one)".to_owned(),
                ),
                ("<a>", "add a prompt, at the end".to_owned()),
                ("<x> / <Del>", "delete the prompt".to_owned()),
                (
                    "<Alt ↑↓>",
                    "move the prompt up or down the queue".to_owned(),
                ),
                (
                    "<s>",
                    "send the next prompt now, whatever the agent does".to_owned(),
                ),
                ("<Esc>", "close (the queue goes on)".to_owned()),
            ]
        }
    }
    pub fn render(&mut self, queues: &Queues, rows: usize, cols: usize) {
        let title = match &self.editing {
            Some(Editing { index: Some(i), .. }) => format!(" Prompt {} for {}", i + 1, self.title),
            Some(Editing { index: None, .. }) => format!(" New prompt for {}", self.title),
            None => format!(" Queued prompts for {}", self.title),
        };
        print_text_with_coordinates(
            Text::from(crate::truncate(&title, cols)).color_range(2, ..),
            0,
            0,
            Some(cols),
            None,
        );
        if let Some(editing) = self.editing.as_mut() {
            render_editing(editing, rows, cols);
            return;
        }
        let what = match queues.get(self.pane_id).map(|queue| queue.phase) {
            _ if queues.len(self.pane_id) == 0 => {
                "Each prompt is sent in turn, as the agent goes idle".to_owned()
            },
            Some(Phase::Waiting { .. }) | None => {
                "The first goes as soon as the agent is idle (<s>: now)".to_owned()
            },
            Some(Phase::Sent { .. }) => "The next goes when the agent goes idle again".to_owned(),
        };
        print_text_with_coordinates(
            Text::from(crate::truncate(&format!(" {}", what), cols)).dim_all(),
            0,
            1,
            Some(cols),
            None,
        );
        let prompts = queues.prompts(self.pane_id);
        self.selected = self.selected.min(prompts.len());
        let list_height = rows.saturating_sub(4).max(1);
        let first = (self.selected + 1).saturating_sub(list_height);
        for (row, index) in (first..=prompts.len()).take(list_height).enumerate() {
            let y = 3 + row;
            let selected = index == self.selected;
            let line = match prompts.get(index) {
                Some(prompt) => {
                    let mut lines = prompt.lines();
                    let first_line = lines.next().unwrap_or_default();
                    let more = lines.count();
                    let more = if more > 0 {
                        format!("  (+{} line{})", more, if more == 1 { "" } else { "s" })
                    } else {
                        String::new()
                    };
                    format!(" {:>2}. {}{}", index + 1, first_line, more)
                },
                None => "  +  Add a prompt".to_owned(),
            };
            let mut text = Text::from(crate::truncate(&line, cols));
            if prompts.get(index).is_none() {
                text = text.dim_all();
            }
            if selected {
                text = text.selected();
            }
            print_text_with_coordinates(text, 0, y, Some(cols), None);
        }
    }
}

fn render_editing(editing: &mut Editing, rows: usize, cols: usize) {
    let x = 3;
    let width = cols.saturating_sub(x + 1).max(1);
    editing.width = width;
    let height = rows.saturating_sub(4).max(1);
    crate::multiline::render(
        &editing.text,
        x,
        2,
        width,
        height,
        "what to send the agent, eg. /new (<Enter> adds a line)",
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(bare_key: BareKey) -> KeyWithModifier {
        KeyWithModifier::new(bare_key)
    }

    #[test]
    fn the_prompts_go_one_by_one_as_the_agent_goes_idle() {
        let mut queues = Queues::default();
        queues
            .prompts_mut(7)
            .extend(["/new".to_owned(), "do this thing".to_owned()]);
        let idle = |_: u32| Some(Activity::Ready);
        let busy = |_: u32| Some(Activity::Busy);
        // working: it waits for the agent to finish
        assert_eq!(queues.tick(10, busy), vec![]);
        let typed = queues.tick(20, idle);
        assert_eq!(
            typed,
            vec![Write {
                pane_id: 7,
                chars: "/new".to_owned()
            }]
        );
        // then Enter, apart
        assert_eq!(queues.tick(20 + ENTER_AFTER_MS - 1, idle), vec![]);
        assert_eq!(
            queues.tick(20 + ENTER_AFTER_MS, idle),
            vec![Write {
                pane_id: 7,
                chars: "\r".to_owned()
            }]
        );
        // "/new" doesn't make it work: the next goes once it settled
        assert_eq!(queues.next_due_ms(), Some(20 + SETTLE_MS));
        assert_eq!(queues.tick(20 + SETTLE_MS - 1, idle), vec![]);
        assert_eq!(
            queues.tick(20 + SETTLE_MS, idle),
            vec![Write {
                pane_id: 7,
                chars: "do this thing".to_owned()
            }]
        );
        assert!(queues.prompts(7).is_empty());
    }

    #[test]
    fn the_first_prompt_goes_at_once_to_an_idle_agent() {
        let mut queues = Queues::default();
        queues.prompts_mut(2).push("hi".to_owned());
        assert_eq!(
            queues.tick(0, |_| Some(Activity::Ready)),
            vec![Write {
                pane_id: 2,
                chars: "hi".to_owned()
            }]
        );
    }

    #[test]
    fn a_prompt_that_makes_the_agent_work_waits_for_it_to_finish() {
        let mut queues = Queues::default();
        queues
            .prompts_mut(1)
            .extend(["one".to_owned(), "two".to_owned()]);
        assert!(queues.send_now(1, 0).is_some());
        assert_eq!(queues.tick(100, |_| Some(Activity::Busy)).len(), 0);
        // (the Enter of "one")
        assert_eq!(
            queues.tick(ENTER_AFTER_MS, |_| Some(Activity::Busy)).len(),
            1
        );
        // busy past the settling time: nothing yet
        assert_eq!(queues.tick(SETTLE_MS * 3, |_| Some(Activity::Busy)), vec![]);
        assert_eq!(
            queues.tick(SETTLE_MS * 3 + 1, |_| Some(Activity::Ready)),
            vec![Write {
                pane_id: 1,
                chars: "two".to_owned()
            }]
        );
    }

    #[test]
    fn the_queue_of_a_pane_that_closed_goes() {
        let mut queues = Queues::default();
        queues.prompts_mut(3).push("hi".to_owned());
        assert_eq!(queues.tick(0, |_| None), vec![]);
        assert!(queues.get(3).is_none());
    }

    #[test]
    fn a_prompt_of_several_lines_is_pasted() {
        assert_eq!(typed("one line\n"), "one line");
        assert_eq!(typed("a\nb"), "\x1b[200~a\rb\x1b[201~");
    }

    #[test]
    fn prompts_are_added_edited_moved_and_deleted() {
        let mut queues = Queues::default();
        let mut view = QueueView::new(5, "Claude".to_owned());
        for prompt in ["first", "second"] {
            view.handle_key(&mut queues, &key(BareKey::Char('a')));
            for c in prompt.chars() {
                view.handle_key(&mut queues, &key(BareKey::Char(c)));
            }
            view.handle_key(&mut queues, &key(BareKey::Char('s')).with_ctrl_modifier());
        }
        assert_eq!(queues.prompts(5), ["first", "second"]);
        // "second" is selected: up the queue
        view.handle_key(&mut queues, &key(BareKey::Up).with_alt_modifier());
        assert_eq!(queues.prompts(5), ["second", "first"]);
        assert_eq!(view.selected, 0);
        // edited, with a line more
        view.handle_key(&mut queues, &key(BareKey::Enter));
        view.handle_key(&mut queues, &key(BareKey::End));
        view.handle_key(&mut queues, &key(BareKey::Enter));
        view.handle_key(&mut queues, &key(BareKey::Char('!')));
        view.handle_key(&mut queues, &key(BareKey::Char('s')).with_ctrl_modifier());
        assert_eq!(queues.prompts(5), ["second\n!", "first"]);
        // Esc leaves the edit unsaved
        view.handle_key(&mut queues, &key(BareKey::Enter));
        view.handle_key(&mut queues, &key(BareKey::Char('?')));
        view.handle_key(&mut queues, &key(BareKey::Esc));
        assert_eq!(queues.prompts(5), ["second\n!", "first"]);
        view.handle_key(&mut queues, &key(BareKey::Char('x')));
        assert_eq!(queues.prompts(5), ["first"]);
        assert_eq!(
            view.handle_key(&mut queues, &key(BareKey::Esc)),
            Outcome::Close
        );
    }
}
