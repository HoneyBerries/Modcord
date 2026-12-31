//! Reads the model's reply. Scalars are accepted in any JSON type, as not every provider holds the
//! model to the schema, but a reply that cannot be understood is rejected as a whole. What a
//! decision is allowed to do is judged separately, in `validate`.

use std::num::NonZeroU64;

use anyhow::{Context, Result, ensure};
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

pub fn parse(reply: &str) -> Result<Vec<Decision>> {
    if reply.trim().is_empty() {
        tracing::error!("The model sent a blank reply");
        return Ok(Vec::new());
    }
    let root: Value = serde_json::from_str(reply).context("the model's reply is not valid JSON")?;
    root.get("users")
        .and_then(Value::as_array)
        .context("the model's reply has no 'users' array")?
        .iter()
        .map(decision)
        .collect()
}

fn decision(node: &Value) -> Result<Decision> {
    let name = text(node, "action")?;
    let kind: ActionType = name.parse()?;
    // Lifting a ban is for moderators and for bans that run out, never for the model.
    ensure!(kind != ActionType::Unban, "unknown action type {name:?}");

    let mut deletions = Vec::new();
    let channels = node.get("channels").and_then(Value::as_array);
    for channel in channels.into_iter().flatten() {
        let channel_id = id(channel, "channel_id")?.into();
        let messages = channel
            .get("message_ids_to_delete")
            .and_then(Value::as_array);
        for message in messages.into_iter().flatten() {
            deletions.push(MessageDeletion {
                channel_id,
                message_id: scalar(message)
                    .and_then(|text| text.parse::<NonZeroU64>().ok())
                    .context("the model's reply has a message id that is not a Discord id")?
                    .into(),
            });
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
    fn a_blank_reply_decides_nothing() {
        assert!(parse(" \n").unwrap().is_empty());
        assert!(parse(r#"{"users":[]}"#).unwrap().is_empty());
    }

    #[test]
    fn replies_that_cannot_be_understood_are_rejected() {
        for reply in [
            "not json",
            "```json\n{\"users\":[]}\n```",
            "{\"users\":[",
            "[]",
            "{}",
            r#"{"users":{}}"#,
            r#"{"users":[null]}"#,
        ] {
            assert!(parse(reply).is_err(), "{reply}");
        }
    }

    #[test]
    fn one_bad_entry_rejects_the_whole_reply() {
        for changes in [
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
            json!({"channels": [{"channel_id": "30", "message_ids_to_delete": ["x"]}]}),
            json!({"channels": [{"channel_id": "30", "message_ids_to_delete": [null]}]}),
        ] {
            let good = user(json!({}));
            let reply = json!({"users": [good, user(changes.clone())]}).to_string();
            assert!(parse(&reply).is_err(), "{changes}");
        }
    }

    #[test]
    fn errors_do_not_quote_the_reply() {
        let error = one(json!({"reason": "you said hunter2", "user_id": "nobody"})).unwrap_err();
        let error = format!("{error:#}");
        assert!(
            error.contains("user_id") && !error.contains("hunter2"),
            "{error}"
        );
    }
}
