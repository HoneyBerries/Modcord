//! The last check between the model and a moderation action. The schema already asks for all of
//! this, but not every provider enforces a schema, and a schema cannot express all of it.

use std::collections::HashSet;

use chrono::{DateTime, Utc};
use serenity::model::id::UserId;
use uuid::Uuid;

use super::parser::Decision;
use super::{Batch, MAX_BAN_SECS, MAX_TIMEOUT_SECS};
use crate::model::{Action, ActionType, GuildPreferences};

/// Turns what the model asked for into what may be done and recorded:
///
/// * a user who is not being judged, or who was already decided about, is dropped;
/// * only the user's own new messages can be deleted, each in the channel it is in;
/// * an action the server refuses (disabled, a timeout without a duration, a deletion with nothing
///   to delete) keeps its valid deletions as a plain deletion when the server allows that, and
///   otherwise becomes [`ActionType::Null`] and deletes nothing;
/// * if the server disabled deleting, "doing nothing" cannot delete either;
/// * durations are confined to what Discord and the bot support, and only kept where they apply.
pub fn actions(
    decisions: Vec<Decision>,
    batch: &Batch,
    preferences: &GuildPreferences,
    moderator_id: UserId,
    now: DateTime<Utc>,
) -> Vec<Action> {
    let subjects: HashSet<UserId> = batch.subjects().map(|user| user.id).collect();
    let mut decided = HashSet::new();
    let mut actions = Vec::new();
    for decision in decisions {
        let user_id = decision.user_id;
        if !subjects.contains(&user_id) {
            tracing::warn!(
                "Ignoring the model's {} of user {user_id}, who is not in the batch",
                decision.kind
            );
            continue;
        }
        if !decided.insert(user_id) {
            tracing::warn!(
                "Ignoring the model's second decision ({}) about user {user_id}",
                decision.kind
            );
            continue;
        }

        let own: HashSet<_> = batch
            .messages
            .iter()
            .filter(|message| message.author_id == user_id)
            .map(|message| (message.channel_id, message.id))
            .collect();
        let mut listed = HashSet::new();
        let mut deletions = decision.deletions;
        deletions.retain(|deletion| listed.insert(*deletion));
        let requested = deletions.len();
        deletions.retain(|deletion| own.contains(&(deletion.channel_id, deletion.message_id)));
        if deletions.len() < requested {
            tracing::warn!(
                "Not deleting {} messages the model listed for user {user_id} that are not \
                 theirs to delete",
                requested - deletions.len()
            );
        }

        let mut kind = decision.kind;
        let refusal = if !preferences.allows(kind) {
            Some("the server does not allow it")
        } else if kind == ActionType::Timeout && decision.timeout_secs <= 0 {
            Some("it has no duration")
        } else if kind == ActionType::Delete && deletions.is_empty() {
            Some("there is nothing it may delete")
        } else {
            None
        };
        if let Some(why) = refusal {
            tracing::warn!("Not carrying out the model's {kind} of user {user_id}: {why}");
            if !deletions.is_empty() && preferences.allows(ActionType::Delete) {
                kind = ActionType::Delete;
            } else {
                kind = ActionType::Null;
                deletions.clear();
            }
        }
        // Deleting and nothing else is the delete action, whatever it is called.
        if kind == ActionType::Null && !preferences.allows(ActionType::Delete) {
            deletions.clear();
        }

        let timeout_secs = match kind {
            ActionType::Timeout => decision.timeout_secs.min(MAX_TIMEOUT_SECS),
            _ => 0,
        };
        let ban_secs = match kind {
            ActionType::Ban if decision.ban_secs < 0 => Action::PERMANENT_BAN,
            ActionType::Ban => decision.ban_secs.min(MAX_BAN_SECS),
            _ => 0,
        };
        actions.push(Action {
            id: Uuid::new_v4(),
            created_at: now,
            guild_id: batch.guild_id,
            user_id,
            moderator_id,
            kind,
            reason: reason(decision.reason),
            timeout_secs,
            ban_secs,
            deletions,
        });
    }
    actions
}

const MAX_REASON_CHARS: usize = 1000;

/// The reason is stored and shown in the audit log, which cannot hold NUL characters.
fn reason(text: String) -> String {
    text.chars()
        .filter(|&character| character != '\0')
        .take(MAX_REASON_CHARS)
        .collect()
}

#[cfg(test)]
mod tests {
    use serenity::model::id::{ChannelId, GuildId, MessageId};

    use super::*;
    use crate::ai::fixtures::*;
    use crate::model::MessageDeletion;

    const BOT: u64 = 2;

    fn deletion(channel: u64, message: u64) -> MessageDeletion {
        MessageDeletion {
            channel_id: ChannelId::new(channel),
            message_id: MessageId::new(message),
        }
    }

    fn decision(user: u64, kind: ActionType) -> Decision {
        Decision {
            user_id: UserId::new(user),
            kind,
            reason: format!("{kind} for {user}"),
            timeout_secs: 0,
            ban_secs: 0,
            deletions: Vec::new(),
        }
    }

    fn preferences() -> GuildPreferences {
        GuildPreferences::new(GuildId::new(GUILD))
    }

    fn without(kind: ActionType) -> GuildPreferences {
        let mut preferences = preferences();
        preferences.set_allowed(kind, false);
        preferences
    }

    fn check(decisions: Vec<Decision>, preferences: &GuildPreferences) -> Vec<Action> {
        actions(
            decisions,
            &batch(),
            preferences,
            UserId::new(BOT),
            time(900),
        )
    }

    fn only(decision: Decision, preferences: &GuildPreferences) -> Action {
        let mut actions = check(vec![decision], preferences);
        assert_eq!(actions.len(), 1);
        actions.remove(0)
    }

    #[test]
    fn a_valid_decision_becomes_an_action() {
        let mut ban = decision(ALICE, ActionType::Ban);
        ban.ban_secs = 3600;
        ban.deletions = vec![deletion(GENERAL, 101), deletion(MEMES, 102)];
        let action = only(ban, &preferences());
        assert_eq!(
            action,
            Action {
                id: action.id,
                created_at: time(900),
                guild_id: GuildId::new(GUILD),
                user_id: UserId::new(ALICE),
                moderator_id: UserId::new(BOT),
                kind: ActionType::Ban,
                reason: "ban for 10".into(),
                timeout_secs: 0,
                ban_secs: 3600,
                deletions: vec![deletion(GENERAL, 101), deletion(MEMES, 102)],
            }
        );
        assert!(!action.id.is_nil());
    }

    #[test]
    fn only_users_being_judged_can_be_acted_on() {
        let mut batch = batch();
        // Listed, but with no new message of their own.
        batch.users.push(user(CAROL, "Carol"));
        let decisions = [CAROL, 999, BOT, ALICE]
            .map(|id| decision(id, ActionType::Ban))
            .to_vec();
        let actions = actions(decisions, &batch, &preferences(), UserId::new(BOT), time(0));
        let users: Vec<_> = actions.iter().map(|action| action.user_id.get()).collect();
        assert_eq!(users, [ALICE]);
    }

    #[test]
    fn a_user_gets_one_decision() {
        let actions = check(
            vec![
                decision(ALICE, ActionType::Warn),
                decision(BOB, ActionType::Null),
                decision(ALICE, ActionType::Ban),
            ],
            &preferences(),
        );
        let kinds: Vec<_> = actions.iter().map(|action| action.kind).collect();
        assert_eq!(kinds, [ActionType::Warn, ActionType::Null]);
    }

    #[test]
    fn only_the_users_own_new_messages_can_be_deleted() {
        let mut warn = decision(ALICE, ActionType::Warn);
        warn.deletions = vec![
            deletion(GENERAL, 101),
            deletion(GENERAL, 101),
            // Bob's.
            deletion(GENERAL, 103),
            // Her own, but from the history.
            deletion(GENERAL, 51),
            // Her own, in the wrong channel.
            deletion(MEMES, 101),
            // Not in the batch at all.
            deletion(GENERAL, 7777),
            deletion(MEMES, 102),
        ];
        let action = only(warn, &preferences());
        assert_eq!(action.kind, ActionType::Warn);
        assert_eq!(
            action.deletions,
            [deletion(GENERAL, 101), deletion(MEMES, 102)]
        );
    }

    #[test]
    fn disabled_actions_fall_back_to_deleting() {
        for kind in ActionType::TOGGLEABLE {
            let mut proposed = decision(ALICE, kind);
            proposed.timeout_secs = 60;
            proposed.ban_secs = 60;
            proposed.deletions = vec![deletion(GENERAL, 101)];
            let action = only(proposed, &without(kind));
            if kind == ActionType::Delete {
                assert_eq!(action.kind, ActionType::Null, "{kind}");
                assert!(action.deletions.is_empty(), "{kind}");
            } else {
                assert_eq!(action.kind, ActionType::Delete, "{kind}");
                assert_eq!(action.deletions, [deletion(GENERAL, 101)], "{kind}");
            }
            assert_eq!((action.timeout_secs, action.ban_secs), (0, 0), "{kind}");
            assert_eq!(action.reason, format!("{kind} for 10"));
        }
    }

    #[test]
    fn a_refused_action_does_nothing_when_deleting_is_disabled_too() {
        for kind in ActionType::TOGGLEABLE {
            let mut preferences = without(kind);
            preferences.set_allowed(ActionType::Delete, false);
            let mut proposed = decision(ALICE, kind);
            proposed.deletions = vec![deletion(GENERAL, 101)];
            let action = only(proposed, &preferences);
            assert_eq!(action.kind, ActionType::Null, "{kind}");
            assert!(action.deletions.is_empty(), "{kind}");
        }
    }

    #[test]
    fn the_reason_is_cleaned_and_cut_to_a_length() {
        let mut warn = decision(ALICE, ActionType::Warn);
        warn.reason = format!("a\0b{}", "é".repeat(2000));
        let action = only(warn, &preferences());
        assert_eq!(action.reason, format!("ab{}", "é".repeat(998)));

        let mut short = decision(ALICE, ActionType::Warn);
        short.reason = "spam\0".into();
        assert_eq!(only(short, &preferences()).reason, "spam");
    }

    #[test]
    fn the_model_cannot_unban() {
        let action = only(decision(ALICE, ActionType::Unban), &preferences());
        assert_eq!(action.kind, ActionType::Null);
    }

    #[test]
    fn disabling_deletion_also_stops_silent_deletion() {
        let mut nothing = decision(ALICE, ActionType::Null);
        nothing.deletions = vec![deletion(GENERAL, 101)];
        let action = only(nothing.clone(), &preferences());
        assert_eq!(action.deletions, [deletion(GENERAL, 101)]);
        let action = only(nothing, &without(ActionType::Delete));
        assert!(action.deletions.is_empty());

        // Removing messages alongside another action is that action's business.
        let mut warn = decision(ALICE, ActionType::Warn);
        warn.deletions = vec![deletion(GENERAL, 101)];
        let action = only(warn, &without(ActionType::Delete));
        assert_eq!(action.deletions, [deletion(GENERAL, 101)]);
    }

    #[test]
    fn a_delete_with_nothing_to_delete_does_nothing() {
        let mut delete = decision(ALICE, ActionType::Delete);
        assert_eq!(only(delete.clone(), &preferences()).kind, ActionType::Null);
        delete.deletions = vec![deletion(GENERAL, 103)];
        assert_eq!(only(delete.clone(), &preferences()).kind, ActionType::Null);
        delete.deletions.push(deletion(GENERAL, 101));
        let action = only(delete, &preferences());
        assert_eq!(action.kind, ActionType::Delete);
        assert_eq!(action.deletions, [deletion(GENERAL, 101)]);
    }

    #[test]
    fn timeouts_are_clamped_and_need_a_duration() {
        let timeout = |secs| {
            let mut timeout = decision(ALICE, ActionType::Timeout);
            timeout.timeout_secs = secs;
            timeout.deletions = vec![deletion(GENERAL, 101)];
            only(timeout, &preferences())
        };
        for (asked, given) in [
            (1, 1),
            (600, 600),
            (MAX_TIMEOUT_SECS, MAX_TIMEOUT_SECS),
            (MAX_TIMEOUT_SECS + 1, MAX_TIMEOUT_SECS),
            (i64::MAX, MAX_TIMEOUT_SECS),
        ] {
            let action = timeout(asked);
            assert_eq!(
                (action.kind, action.timeout_secs),
                (ActionType::Timeout, given),
                "{asked}"
            );
        }
        for asked in [0, -1, i64::MIN] {
            let action = timeout(asked);
            assert_eq!(action.kind, ActionType::Delete, "{asked}");
            assert_eq!(action.timeout_secs, 0);
            assert_eq!(action.deletions, [deletion(GENERAL, 101)]);
        }
        let mut untimed = decision(ALICE, ActionType::Timeout);
        untimed.timeout_secs = 0;
        assert_eq!(only(untimed, &preferences()).kind, ActionType::Null);
    }

    #[test]
    fn ban_lengths_stay_in_range() {
        for (asked, given) in [
            (-1, Action::PERMANENT_BAN),
            (i64::MIN, Action::PERMANENT_BAN),
            (0, 0),
            (3600, 3600),
            (i64::MAX, MAX_BAN_SECS),
        ] {
            let mut ban = decision(ALICE, ActionType::Ban);
            ban.ban_secs = asked;
            ban.timeout_secs = 60;
            let action = only(ban, &preferences());
            assert_eq!(
                (action.kind, action.ban_secs, action.timeout_secs),
                (ActionType::Ban, given, 0),
                "{asked}"
            );
        }
    }

    #[test]
    fn durations_are_dropped_from_other_actions() {
        for kind in [ActionType::Warn, ActionType::Kick, ActionType::Null] {
            let mut proposed = decision(ALICE, kind);
            proposed.timeout_secs = 60;
            proposed.ban_secs = -1;
            let action = only(proposed, &preferences());
            assert_eq!(
                (action.kind, action.timeout_secs, action.ban_secs),
                (kind, 0, 0)
            );
        }
    }
}
