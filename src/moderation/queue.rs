//! The messages waiting for a moderation run, per server. This is pure state: the pipeline owns the
//! workers and the timing, and asks here what each worker may do next.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, MutexGuard, PoisonError};

use serenity::model::id::{GuildId, MessageId};

use crate::ai::ChatMessage;

/// Names the worker that owns a server's queue. Tickets come from a counter that only goes up, so a
/// worker left over from an earlier queue of the same server can never match the current one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ticket(u64);

pub struct Queues {
    capacity: usize,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    next_ticket: u64,
    /// A server with no entry is idle.
    guilds: HashMap<GuildId, Guild>,
}

struct Guild {
    messages: VecDeque<ChatMessage>,
    phase: Phase,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// The worker holding this ticket is waiting for its window to end.
    Waiting(Ticket),
    /// The worker holding this ticket is running a batch.
    Running(Ticket),
}

impl Guild {
    /// Nothing is left to do, so the entry can go. A running worker keeps its entry until it
    /// finishes, otherwise a new worker could start while the old run is still in progress.
    fn retired(&self) -> bool {
        self.messages.is_empty() && matches!(self.phase, Phase::Waiting(_))
    }
}

impl Queues {
    /// `capacity` is the most messages one server may have queued. Zero is treated as one.
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            state: Mutex::default(),
        }
    }

    /// Queues `message`, replacing a queued message with the same id in place so that it keeps its
    /// arrival position. A full queue drops its oldest message. Returns a ticket when the server had
    /// no worker, in which case the caller must start one with it.
    pub fn push(&self, guild: GuildId, message: ChatMessage) -> Option<Ticket> {
        let mut state = self.lock();
        let State {
            next_ticket,
            guilds,
        } = &mut *state;
        match guilds.entry(guild) {
            Entry::Occupied(mut entry) => {
                enqueue(&mut entry.get_mut().messages, message, self.capacity);
                None
            }
            Entry::Vacant(entry) => {
                let ticket = issue(next_ticket);
                let mut messages = VecDeque::new();
                enqueue(&mut messages, message, self.capacity);
                entry.insert(Guild {
                    messages,
                    phase: Phase::Waiting(ticket),
                });
                Some(ticket)
            }
        }
    }

    /// Takes a message out of the queue, for example because it was deleted. If that leaves nothing
    /// and no run is in progress, the worker's ticket is retired, so a later message starts a fresh
    /// window instead of being run at the old worker's deadline.
    pub fn remove(&self, guild: GuildId, message: MessageId) {
        let mut state = self.lock();
        let Entry::Occupied(mut entry) = state.guilds.entry(guild) else {
            return;
        };
        let queued = entry.get_mut();
        queued.messages.retain(|queued| queued.id != message);
        if queued.retired() {
            entry.remove();
        }
    }

    /// Starts a run for `ticket` and returns the messages it covers, oldest arrival first. The
    /// messages stay queued until [`Queues::finish`] so that edits and deletions during the run
    /// are still seen. `None` if the ticket is stale or nothing is queued; the server is then idle.
    pub fn begin(&self, guild: GuildId, ticket: Ticket) -> Option<Vec<ChatMessage>> {
        let mut state = self.lock();
        let Entry::Occupied(mut entry) = state.guilds.entry(guild) else {
            return None;
        };
        let queued = entry.get_mut();
        if queued.phase != Phase::Waiting(ticket) {
            return None;
        }
        if queued.messages.is_empty() {
            entry.remove();
            return None;
        }
        queued.phase = Phase::Running(ticket);
        Some(queued.messages.iter().cloned().collect())
    }

    /// Ends the run for `ticket`, which covered `done`. Queued messages equal to those in `done`
    /// are removed; a message edited during the run stays queued. Returns `true` when messages are
    /// still waiting, in which case the ticket's worker should wait and then call
    /// [`Queues::begin`] again. Returns `false` when the server is idle. A stale ticket changes
    /// nothing and returns `false`.
    pub fn finish(&self, guild: GuildId, ticket: Ticket, done: &[ChatMessage]) -> bool {
        let mut state = self.lock();
        let Entry::Occupied(mut entry) = state.guilds.entry(guild) else {
            return false;
        };
        let queued = entry.get_mut();
        if queued.phase != Phase::Running(ticket) {
            return false;
        }
        queued.messages.retain(|queued| !done.contains(queued));
        if queued.messages.is_empty() {
            entry.remove();
            return false;
        }
        queued.phase = Phase::Waiting(ticket);
        true
    }

    /// Drops everything queued for a server that is no longer relevant. A run already in progress
    /// keeps its claim on the server until it finishes.
    pub fn evict(&self, guild: GuildId) {
        let mut state = self.lock();
        if let Entry::Occupied(mut entry) = state.guilds.entry(guild) {
            let queued = entry.get_mut();
            queued.messages.clear();
            if queued.retired() {
                entry.remove();
            }
        }
    }

    /// Evicts every server, as [`Queues::evict`] does, for shutdown.
    pub fn clear(&self) {
        let mut state = self.lock();
        state.guilds.retain(|_, queued| {
            queued.messages.clear();
            !queued.retired()
        });
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn issue(next_ticket: &mut u64) -> Ticket {
    let ticket = Ticket(*next_ticket);
    *next_ticket += 1;
    ticket
}

fn enqueue(messages: &mut VecDeque<ChatMessage>, message: ChatMessage, capacity: usize) {
    if let Some(queued) = messages.iter_mut().find(|queued| queued.id == message.id) {
        *queued = message;
        return;
    }
    if messages.len() >= capacity {
        messages.pop_front();
    }
    messages.push_back(message);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::fixtures::message;

    const GUILD: GuildId = GuildId::new(1);
    const OTHER: GuildId = GuildId::new(2);

    fn ids(messages: &[ChatMessage]) -> Vec<u64> {
        messages.iter().map(|message| message.id.get()).collect()
    }

    fn edited(message: &ChatMessage) -> ChatMessage {
        ChatMessage {
            content: format!("{} (edited)", message.content),
            ..message.clone()
        }
    }

    #[test]
    fn only_the_first_push_for_a_server_starts_a_worker() {
        let queues = Queues::new(10);
        assert!(queues.push(GUILD, message(1, 30, 10)).is_some());
        assert!(queues.push(GUILD, message(2, 30, 10)).is_none());
        assert!(queues.push(GUILD, message(3, 30, 11)).is_none());
        assert!(queues.push(OTHER, message(4, 30, 10)).is_some());
    }

    #[test]
    fn an_edited_message_replaces_the_queued_one_in_place() {
        let queues = Queues::new(10);
        let ticket = queues.push(GUILD, message(1, 30, 10)).unwrap();
        queues.push(GUILD, message(2, 30, 10));
        queues.push(GUILD, message(3, 30, 10));
        queues.push(GUILD, edited(&message(1, 30, 10)));

        let batch = queues.begin(GUILD, ticket).unwrap();
        assert_eq!(ids(&batch), [1, 2, 3]);
        assert_eq!(batch[0].content, "message 1 (edited)");
    }

    #[test]
    fn an_edit_to_a_full_queue_does_not_evict_and_arrivals_during_a_run_do() {
        let queues = Queues::new(2);
        let ticket = queues.push(GUILD, message(1, 30, 10)).unwrap();
        queues.push(GUILD, message(2, 30, 10));
        queues.push(GUILD, edited(&message(2, 30, 10)));
        let batch = queues.begin(GUILD, ticket).unwrap();
        assert_eq!(ids(&batch), [1, 2]);

        queues.push(GUILD, message(3, 30, 10));
        assert!(queues.finish(GUILD, ticket, &batch));
        assert_eq!(ids(&queues.begin(GUILD, ticket).unwrap()), [3]);
    }

    #[test]
    fn the_cap_evicts_the_oldest_arrival() {
        let queues = Queues::new(2);
        let ticket = queues.push(GUILD, message(1, 30, 10)).unwrap();
        queues.push(GUILD, message(2, 30, 10));
        queues.push(GUILD, message(3, 30, 10));
        assert_eq!(ids(&queues.begin(GUILD, ticket).unwrap()), [2, 3]);
    }

    #[test]
    fn a_stale_ticket_neither_starts_a_run_nor_disturbs_the_current_one() {
        let queues = Queues::new(10);
        let stale = queues.push(GUILD, message(1, 30, 10)).unwrap();
        queues.remove(GUILD, MessageId::new(1));
        let current = queues.push(GUILD, message(2, 30, 10)).unwrap();
        assert_ne!(stale, current);

        assert!(queues.begin(GUILD, stale).is_none());
        assert_eq!(ids(&queues.begin(GUILD, current).unwrap()), [2]);
        assert!(queues.begin(GUILD, stale).is_none());
        assert!(!queues.finish(GUILD, stale, &[message(2, 30, 10)]));
        assert!(queues.push(GUILD, message(3, 30, 10)).is_none());
    }

    #[test]
    fn a_message_edited_during_the_run_stays_queued_and_asks_for_another_run() {
        let queues = Queues::new(10);
        let ticket = queues.push(GUILD, message(1, 30, 10)).unwrap();
        queues.push(GUILD, message(2, 30, 10));
        let batch = queues.begin(GUILD, ticket).unwrap();

        queues.push(GUILD, edited(&message(2, 30, 10)));
        assert!(queues.finish(GUILD, ticket, &batch));
        assert_eq!(ids(&queues.begin(GUILD, ticket).unwrap()), [2]);
        assert!(!queues.finish(GUILD, ticket, &[edited(&message(2, 30, 10))]));
    }

    #[test]
    fn finishing_with_nothing_left_reports_idle_and_frees_the_server() {
        let queues = Queues::new(10);
        let ticket = queues.push(GUILD, message(1, 30, 10)).unwrap();
        let batch = queues.begin(GUILD, ticket).unwrap();

        assert!(!queues.finish(GUILD, ticket, &batch));
        assert!(queues.push(GUILD, message(2, 30, 10)).is_some());
    }

    #[test]
    fn removing_the_only_waiting_message_retires_the_ticket() {
        let queues = Queues::new(10);
        let first = queues.push(GUILD, message(1, 30, 10)).unwrap();
        queues.remove(GUILD, MessageId::new(1));

        let second = queues.push(GUILD, message(2, 30, 10)).unwrap();
        assert_ne!(first, second);
        assert!(queues.begin(GUILD, first).is_none());
        assert_eq!(ids(&queues.begin(GUILD, second).unwrap()), [2]);
    }

    #[test]
    fn removing_during_a_run_is_seen_by_finish() {
        let queues = Queues::new(10);
        let ticket = queues.push(GUILD, message(1, 30, 10)).unwrap();
        queues.push(GUILD, message(2, 30, 10));
        let batch = queues.begin(GUILD, ticket).unwrap();

        queues.remove(GUILD, MessageId::new(2));
        assert!(queues.push(GUILD, message(3, 30, 10)).is_none());
        assert!(queues.finish(GUILD, ticket, &batch[..1]));
        assert_eq!(ids(&queues.begin(GUILD, ticket).unwrap()), [3]);
    }

    #[test]
    fn removing_everything_during_a_run_leaves_the_run_in_charge() {
        let queues = Queues::new(10);
        let ticket = queues.push(GUILD, message(1, 30, 10)).unwrap();
        let batch = queues.begin(GUILD, ticket).unwrap();

        queues.remove(GUILD, MessageId::new(1));
        assert!(queues.push(GUILD, message(2, 30, 10)).is_none());
        assert!(queues.finish(GUILD, ticket, &batch));
        assert_eq!(ids(&queues.begin(GUILD, ticket).unwrap()), [2]);
    }

    #[test]
    fn evicting_a_waiting_server_drops_its_messages_and_ticket() {
        let queues = Queues::new(10);
        let ticket = queues.push(GUILD, message(1, 30, 10)).unwrap();
        queues.evict(GUILD);

        assert!(queues.begin(GUILD, ticket).is_none());
        assert!(queues.push(GUILD, message(2, 30, 10)).is_some());
    }

    #[test]
    fn evicting_a_running_server_does_not_let_a_second_worker_start() {
        let queues = Queues::new(10);
        let ticket = queues.push(GUILD, message(1, 30, 10)).unwrap();
        let batch = queues.begin(GUILD, ticket).unwrap();

        queues.evict(GUILD);
        assert!(queues.push(GUILD, message(2, 30, 10)).is_none());
        assert!(queues.finish(GUILD, ticket, &batch));
        assert_eq!(ids(&queues.begin(GUILD, ticket).unwrap()), [2]);
    }

    #[test]
    fn clear_empties_every_server_and_keeps_only_runs_in_progress() {
        let queues = Queues::new(10);
        let waiting = queues.push(GUILD, message(1, 30, 10)).unwrap();
        let running = queues.push(OTHER, message(2, 30, 10)).unwrap();
        let batch = queues.begin(OTHER, running).unwrap();

        queues.clear();
        assert!(queues.begin(GUILD, waiting).is_none());
        assert!(queues.push(GUILD, message(3, 30, 10)).is_some());
        assert!(queues.push(OTHER, message(4, 30, 10)).is_none());
        assert!(queues.finish(OTHER, running, &batch));
        assert_eq!(ids(&queues.begin(OTHER, running).unwrap()), [4]);
    }
}
