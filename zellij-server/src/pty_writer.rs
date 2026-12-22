use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use zellij_utils::channels;
use zellij_utils::errors::{prelude::*, ContextType, PtyWriteContext};

use crate::route::NotificationEnd;
use crate::thread_bus::Bus;

// we separate these instruction to a different thread because some programs get deadlocked if
// you write into their STDIN while reading from their STDOUT (I'm looking at you, vim)
// while the same has not been observed to happen with resizes, it could conceivably happen and we have this
// here anyway, so
#[derive(Debug, Clone)]
pub enum PtyWriteInstruction {
    Write(Vec<u8>, u32, Option<NotificationEnd>),
    ResizePty(u32, u16, u16, Option<u16>, Option<u16>),
    StartCachingResizes,
    ApplyCachedResizes,
    Exit,
}

impl From<&PtyWriteInstruction> for PtyWriteContext {
    fn from(tty_write_instruction: &PtyWriteInstruction) -> Self {
        match *tty_write_instruction {
            PtyWriteInstruction::Write(..) => PtyWriteContext::Write,
            PtyWriteInstruction::ResizePty(..) => PtyWriteContext::ResizePty,
            PtyWriteInstruction::ApplyCachedResizes => PtyWriteContext::ApplyCachedResizes,
            PtyWriteInstruction::StartCachingResizes => PtyWriteContext::StartCachingResizes,
            PtyWriteInstruction::Exit => PtyWriteContext::Exit,
        }
    }
}

/// Maximum pending bytes per terminal before dropping the buffer.
///
/// Exposed (but not `pub`) so tests in this module can reference it.
#[allow(dead_code)]
const MAX_PENDING_BYTES: usize = 10 * 1024 * 1024;

/// When pending writes exist, poll for new instructions with this timeout
/// before retrying the drain. Keeps the thread responsive to new instructions
/// while still retrying stuck terminals.
const PENDING_DRAIN_TIMEOUT: Duration = Duration::from_millis(10);

/// Resizing terminals is flow controlled: a pane resized with the mouse is resized for every cell
/// the pointer crosses, and each resize has the program in it draw itself again (on Windows,
/// ConPTY repaints the whole screen too), which would pile up behind the pointer. So a terminal
/// is resized again only once it has drawn itself for its last size - its output came and went
/// quiet for `RESIZE_OUTPUT_QUIET` - or `RESIZE_ACK_TIMEOUT` passed (eg. a program that does not
/// redraw). Meanwhile only the last size asked for is kept: the pane follows the pointer as fast
/// as what is in it can keep up, never behind it.
const RESIZE_OUTPUT_QUIET: Duration = Duration::from_millis(40);
const RESIZE_ACK_TIMEOUT: Duration = Duration::from_millis(150);

/// When each terminal last had output (see `note_terminal_output`).
static LAST_OUTPUT: std::sync::Mutex<Option<HashMap<u32, Instant>>> = std::sync::Mutex::new(None);

/// Notes that a terminal had output (the flow control of resizes waits for it).
pub(crate) fn note_terminal_output(terminal_id: u32) {
    if let Ok(mut last) = LAST_OUTPUT.lock() {
        last.get_or_insert_with(HashMap::new)
            .insert(terminal_id, Instant::now());
    }
}

fn last_output(terminal_id: u32) -> Option<Instant> {
    LAST_OUTPUT
        .lock()
        .ok()
        .and_then(|last| last.as_ref().and_then(|last| last.get(&terminal_id).copied()))
}

/// The sizes terminals are to be resized to, and when each was last resized.
#[derive(Default)]
struct ResizeFlow {
    wanted: HashMap<u32, crate::os_input_output::TerminalSize>,
    sent: HashMap<u32, Instant>,
}

impl ResizeFlow {
    /// Whether a terminal resized at `sent_at` may be resized again.
    fn may_resize(terminal_id: u32, sent_at: Instant) -> bool {
        if sent_at.elapsed() >= RESIZE_ACK_TIMEOUT {
            return true;
        }
        last_output(terminal_id)
            .map_or(false, |at| at > sent_at && at.elapsed() >= RESIZE_OUTPUT_QUIET)
    }
    /// Resizes the terminals that may be, keeping the others' sizes for later.
    fn flush(&mut self, os_input: &dyn crate::os_input_output::ServerOsApi) {
        let now = Instant::now();
        let sent = &mut self.sent;
        self.wanted.retain(|terminal_id, size| {
            let ready = sent
                .get(terminal_id)
                .map_or(true, |at| Self::may_resize(*terminal_id, *at));
            if ready {
                let _ = os_input.resize_terminal_now(*terminal_id, *size);
                sent.insert(*terminal_id, now);
            }
            !ready
        });
        self.sent
            .retain(|_, at| now.duration_since(*at) < RESIZE_ACK_TIMEOUT * 4);
    }
}

/// A chunk of bytes waiting to be written to a terminal's stdin.
struct PendingWrite {
    bytes: Vec<u8>,
    offset: usize,
    _completion: Option<NotificationEnd>,
}

pub(crate) fn pty_writer_main(bus: Bus<PtyWriteInstruction>) -> Result<()> {
    let err_context = || "failed to write to pty".to_string();
    let mut pending: HashMap<u32, VecDeque<PendingWrite>> = HashMap::new();
    // (see `RESIZE_ACK_TIMEOUT`)
    let mut resizes = ResizeFlow::default();

    loop {
        // the resizes waiting for their terminals to have drawn themselves
        if !resizes.wanted.is_empty() {
            if let Some(os_input) = bus.os_input.clone() {
                resizes.flush(&*os_input);
            }
        }
        // If we have pending writes (or resizes), use a short timeout so we can keep
        // draining. Otherwise, block until a new instruction arrives.
        let has_pending =
            pending.values().any(|q| !q.is_empty()) || !resizes.wanted.is_empty();
        let timeout = has_pending.then_some(PENDING_DRAIN_TIMEOUT.min(RESIZE_OUTPUT_QUIET));
        let event = if let Some(timeout) = timeout {
            match bus.recv_timeout(timeout) {
                Ok(pair) => Some(pair),
                Err(channels::RecvTimeoutError::Timeout) => None,
                Err(channels::RecvTimeoutError::Disconnected) => return Ok(()),
            }
        } else {
            Some(bus.recv().with_context(err_context)?)
        };

        let mut os_input = bus
            .os_input
            .clone()
            .context("no OS input API found")
            .with_context(err_context)?;

        // Process the instruction if we received one
        if let Some((event, mut err_ctx)) = event {
            err_ctx.add_call(ContextType::PtyWrite((&event).into()));
            match event {
                PtyWriteInstruction::Write(bytes, terminal_id, completion) => {
                    let queue = pending.entry(terminal_id).or_default();
                    let queued: usize = queue
                        .iter()
                        .map(|w| w.bytes.len().saturating_sub(w.offset))
                        .sum();
                    if queued + bytes.len() > MAX_PENDING_BYTES {
                        log::error!(
                            "dropping write buffer for terminal {} \
                             ({} + {} bytes exceeds {} limit)",
                            terminal_id,
                            queued,
                            bytes.len(),
                            MAX_PENDING_BYTES,
                        );
                        queue.clear();
                    } else {
                        queue.push_back(PendingWrite {
                            bytes,
                            offset: 0,
                            _completion: completion,
                        });
                    }
                },
                PtyWriteInstruction::ResizePty(
                    terminal_id,
                    columns,
                    rows,
                    width_in_pixels,
                    height_in_pixels,
                ) => {
                    os_input
                        .set_terminal_size_using_terminal_id(
                            terminal_id,
                            columns,
                            rows,
                            width_in_pixels,
                            height_in_pixels,
                        )
                        .with_context(err_context)
                        .non_fatal();
                },
                PtyWriteInstruction::StartCachingResizes => {
                    // we do this because there are some logic traps inside the screen/tab/layout code
                    // the cause multiple resizes to be sent to the pty - while the last one is always
                    // the correct one, many programs and shells debounce those (I guess due to the
                    // trauma of dealing with GUI resizes of the controlling terminal window), and this
                    // then causes glitches and missing redraws
                    // so we do this to play nice and always only send the last resize instruction to
                    // each pane
                    // the logic for this happens in the main Screen event loop
                    os_input.cache_resizes();
                },
                PtyWriteInstruction::ApplyCachedResizes => {
                    // (each terminal resized as soon as it may be, see `ResizeFlow`)
                    match os_input.take_cached_resizes() {
                        Some(taken) => {
                            resizes.wanted.extend(taken);
                            resizes.flush(&*os_input);
                        },
                        None => os_input.apply_cached_resizes(),
                    }
                },
                PtyWriteInstruction::Exit => {
                    return Ok(());
                },
            }
        }

        // Drain pending writes — one pass across all terminals.
        // For each terminal, write as much as the kernel accepts without
        // blocking, then move on to the next terminal.
        let terminal_ids: Vec<u32> = pending.keys().copied().collect();
        for tid in terminal_ids {
            let queue = match pending.get_mut(&tid) {
                Some(q) if !q.is_empty() => q,
                _ => continue,
            };

            while let Some(front) = queue.front_mut() {
                let remaining = front.bytes.get(front.offset..).unwrap_or_default();
                if remaining.is_empty() {
                    queue.pop_front();
                    continue;
                }
                match os_input.write_to_tty_stdin(tid, remaining) {
                    Ok(0) => break, // EAGAIN — move to next terminal
                    Ok(n) => {
                        front.offset = front.offset.saturating_add(n);
                        if front.offset >= front.bytes.len() {
                            queue.pop_front();
                        }
                    },
                    Err(e) => {
                        // Terminal error (EBADF, EIO, etc) — clear its queue
                        Err::<(), _>(e).with_context(err_context).non_fatal();
                        queue.clear();
                        break;
                    },
                }
            }
        }
        pending.retain(|_, q| !q.is_empty());
    }
}

#[cfg(test)]
#[path = "./unit/pty_writer_tests.rs"]
mod pty_writer_tests;
