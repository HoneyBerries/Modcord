//! Reads the model's reply. Scalars are accepted in any JSON type, as not every provider holds the
//! model to the schema, but a reply that cannot be understood is rejected as a whole. What a
//! decision is allowed to do is judged separately, in `validate`.

use std::num::NonZeroU64;

use anyhow::{Context, Result, anyhow, ensure};
use serde_json::Value;
use serenity::model::id::UserId;

use crate::model::{ActionType, MessageDeletion};

/// What the model asked for. Nothing here has been checked against the batch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decision {
    pub user_id: UserId,
    pub kind: ActionType,
    pub reason: String,
    pub timeout_secs: i64,
    pub ban_secs: i64,
    pub deletions: Vec<MessageDeletion>,
}

/// Decisions that cannot be read are skipped with a warning, so that one bad entry does not cost the
/// others. A reply that is not JSON, or has no `users` list, is an error.
pub fn parse(reply: &str) -> Result<Vec<Decision>> {
    let root: Value = serde_json::from_str(reply).context("the model's reply is not valid JSON")?;
    let users = root
        .get("users")
        .and_then(Value::as_array)
        .context("the model's reply has no 'users' array")?;
    Ok(users
        .iter()
        .filter_map(|node| match decision(node) {
            Ok(decision) => Some(decision),
            Err(error) => {
                tracing::warn!("Skipping a decision the model gave: {error:#}");
                None
            }
        })
        .collect())
}

fn decision(node: &Value) -> Result<Decision> {
    let name = text(node, "action")?;
    let kind: ActionType = name
        .parse()
        .map_err(|_| anyhow!("the model's reply has an unknown 'action'"))?;
    // Lifting a ban is for moderators and for bans that run out, never for the model.
    ensure!(
        kind != ActionType::Unban,
        "the model's reply asks to unban, which it may not do"
    );

    let mut deletions = Vec::new();
    let channels = node.get("channels").and_then(Value::as_array);
    for channel in channels.into_iter().flatten() {
        let channel_id = id(channel, "channel_id")?.into();
        let messages = channel
            .get("message_ids_to_delete")
            .and_then(Value::as_array);
        for message in messages.into_iter().flatten() {
            match scalar(message).and_then(|text| text.parse::<NonZeroU64>().ok()) {
                Some(message_id) => deletions.push(MessageDeletion {
                    channel_id,
                    message_id: message_id.into(),
                }),
                None => tracing::warn!("Skipping a message id the model gave that is not valid"),
            }
        }
    }

    Ok(Decision {
        user_id: id(node, "user_id")?.into(),
        kind,
        reason: text(node, "reason")?,
        timeout_secs: integer(node, "timeout_duration"),
        ban_secs: integer(node, "ban_duration"),
        deletions,
    })
}

fn scalar(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        Value::Bool(flag) => Some(flag.to_string()),
        _ => None,
    }
}

// Errors name the field only: the values around it may quote people's messages.
fn text(node: &Value, field: &str) -> Result<String> {
    node.get(field)
        .and_then(scalar)
        .filter(|text| !text.trim().is_empty())
        .with_context(|| format!("the model's reply is missing '{field}'"))
}

fn id(node: &Value, field: &str) -> Result<NonZeroU64> {
    text(node, field)?
        .parse()
        .with_context(|| format!("the model's reply has a '{field}' that is not a Discord id"))
}

/// Zero when the field is missing or is not a number.
fn integer(node: &Value, field: &str) -> i64 {
    match node.get(field) {
        // A float saturates at the ends of the range.
        Some(Value::Number(number)) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|float| float as i64)),
        Some(Value::String(text)) => text.trim().parse().ok(),
        _ => None,
    }
    .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use serenity::model::id::{ChannelId, MessageId};

    use super::*;

    fn deletion(channel: u64, message: u64) -> MessageDeletion {
        MessageDeletion {
            channel_id: ChannelId::new(channel),
            message_id: MessageId::new(message),
        }
    }

    fn user(changes: Value) -> Value {
        let mut user = json!({"user_id": "10", "reason": "why", "action": "warn"});
        user.as_object_mut()
            .unwrap()
            .extend(changes.as_object().unwrap().clone());
        user
    }

    fn one(changes: Value) -> Result<Decision> {
        let reply = json!({"users": [user(changes)]}).to_string();
        Ok(parse(&reply)?.remove(0))
    }

    #[test]
    fn reads_every_field() {
        let reply = json!({"guild_id": "1", "users": [
            {
                "user_id": "10", "reason": "spam", "action": "Timeout",
                "channels": [
                    {"channel_id": "30", "message_ids_to_delete": ["101", "102"]},
                    {"channel_id": "31", "message_ids_to_delete": []},
                ],
                "timeout_duration": 600, "ban_duration": 0,
            },
            {"user_id": "11", "reason": "fine", "action": "null"},
        ]});
        let decisions = parse(&reply.to_string()).unwrap();
        assert_eq!(
            decisions,
            [
                Decision {
                    user_id: UserId::new(10),
                    kind: ActionType::Timeout,
                    reason: "spam".into(),
                    timeout_secs: 600,
                    ban_secs: 0,
                    deletions: vec![deletion(30, 101), deletion(30, 102)],
                },
                Decision {
                    user_id: UserId::new(11),
                    kind: ActionType::Null,
                    reason: "fine".into(),
                    timeout_secs: 0,
                    ban_secs: 0,
                    deletions: Vec::new(),
                },
            ]
        );
    }

    #[test]
    fn scalars_are_accepted_in_any_type() {
        let decision = one(json!({
            "user_id": 123_456_789_012_345_678_u64,
            "timeout_duration": "600", "ban_duration": 1.9,
            "channels": [{"channel_id": 30, "message_ids_to_delete": [101]}],
        }))
        .unwrap();
        assert_eq!(decision.user_id, UserId::new(123_456_789_012_345_678));
        assert_eq!((decision.timeout_secs, decision.ban_secs), (600, 1));
        assert_eq!(decision.deletions, [deletion(30, 101)]);

        let decision = one(json!({"timeout_duration": "long", "ban_duration": null})).unwrap();
        assert_eq!((decision.timeout_secs, decision.ban_secs), (0, 0));
        let decision = one(json!({"ban_duration": 1e300})).unwrap();
        assert_eq!(decision.ban_secs, i64::MAX);
    }

    #[test]
    fn channels_that_are_not_lists_delete_nothing() {
        for channels in [
            json!(null),
            json!("general"),
            json!([{"channel_id": "30"}]),
            json!([{"channel_id": "30", "message_ids_to_delete": "101"}]),
        ] {
            let decision = one(json!({"channels": channels})).unwrap();
            assert!(decision.deletions.is_empty());
        }
    }

    #[test]
    fn replies_that_cannot_be_understood_are_rejected() {
        for reply in [
            "not json",
            "",
            " \n",
            "```json\n{\"users\":[]}\n```",
            "{\"users\":[",
            "[]",
            "{}",
            r#"{"users":{}}"#,
        ] {
            assert!(parse(reply).is_err(), "{reply:?}");
        }
    }

    #[test]
    fn a_reply_with_no_decisions_decides_nothing() {
        assert!(parse(r#"{"users":[]}"#).unwrap().is_empty());
    }

    #[test]
    fn a_bad_decision_is_skipped_and_the_others_survive() {
        for changes in [
            json!(null),
            json!({"user_id": null}),
            json!({"user_id": "alice"}),
            json!({"user_id": "0"}),
            json!({"user_id": -1}),
            json!({"action": "softban"}),
            json!({"action": "unban"}),
            json!({"action": null}),
            json!({"reason": "  "}),
            json!({"reason": ["why"]}),
            json!({"channels": [{}]}),
        ] {
            let bad = if changes.is_null() {
                changes.clone()
            } else {
                user(changes.clone())
            };
            let reply = json!({"users": [
                user(json!({})),
                bad,
                user(json!({"user_id": "11"})),
            ]})
            .to_string();
            let ids: Vec<_> = parse(&reply)
                .unwrap_or_else(|error| panic!("{changes}: {error:#}"))
                .iter()
                .map(|decision| decision.user_id.get())
                .collect();
            assert_eq!(ids, [10, 11], "{changes}");
        }
    }

    #[test]
    fn a_bad_message_id_is_skipped_on_its_own() {
        let decision = one(json!({"channels": [{
            "channel_id": "30",
            "message_ids_to_delete": ["x", null, "0", "101", 102, -5],
        }]}))
        .unwrap();
        assert_eq!(decision.deletions, [deletion(30, 101), deletion(30, 102)]);
    }

    #[test]
    fn a_decision_that_cannot_be_read_does_not_quote_the_reply() {
        let node = user(json!({"reason": "you said hunter2", "user_id": "nobody"}));
        let error = format!("{:#}", decision(&node).unwrap_err());
        assert!(
            error.contains("user_id") && !error.contains("hunter2"),
            "{error}"
        );
    }
}
