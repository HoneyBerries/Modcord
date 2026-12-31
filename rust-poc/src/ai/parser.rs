//! Port of `ai/ActionDataJSONParser.java` (259 lines of Java, ~60% javadoc/null-checks).
//!
//! Behavioural quirks of the Jackson version that are preserved on purpose:
//!  * blank input -> empty list (not an error)
//!  * `requireText` uses `asText()`: numbers/bools are accepted and stringified; null/blank rejected
//!  * `timeout_duration`/`ban_duration` use `asLong(0)`: missing or non-numeric -> 0
//!  * action names are matched case-insensitively and `"null"` is a valid action
//!  * `channels` missing or not an array is silently ignored
use crate::action::{ActionData, ActionType, MessageDeletion};
use crate::ids::{ChannelId, GuildId, MessageId, UserId};
use chrono::Utc;
use serde_json::Value;
use uuid::Uuid;

#[derive(Debug, thiserror::Error)]
pub enum ParseError {
    #[error("invalid JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("{0}")]
    Malformed(String),
}

fn malformed<T>(msg: impl Into<String>) -> Result<T, ParseError> { Err(ParseError::Malformed(msg.into())) }

/// Jackson `JsonNode.asText()` for scalars.
fn as_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// Jackson `JsonNode.asLong(default)`: ints as-is, floats truncated, numeric strings parsed, else default.
fn as_long(v: Option<&Value>, default: i64) -> i64 {
    match v {
        Some(Value::Number(n)) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)).unwrap_or(default),
        Some(Value::String(s)) => s.trim().parse().unwrap_or(default),
        _ => default,
    }
}

fn require_text(node: &Value, field: &str) -> Result<String, ParseError> {
    match node.get(field) {
        Some(c) if !c.is_null() && !as_text(c).trim().is_empty() => Ok(as_text(c)),
        _ => malformed(format!("Missing required field '{field}' in: {node}")),
    }
}

fn parse_id<T: std::str::FromStr>(raw: String) -> Result<T, ParseError>
where T::Err: std::fmt::Display {
    raw.parse().map_err(|e: T::Err| ParseError::Malformed(e.to_string()))
}

fn parse_action_type(raw: &str) -> Result<ActionType, ParseError> {
    match raw.to_lowercase().as_str() {
        "null" => Ok(ActionType::Null),
        "delete" => Ok(ActionType::Delete),
        "warn" => Ok(ActionType::Warn),
        "timeout" => Ok(ActionType::Timeout),
        "kick" => Ok(ActionType::Kick),
        "ban" => Ok(ActionType::Ban),
        _ => malformed(format!("Unknown action type: '{raw}'")),
    }
}

pub fn parse(json: &str, guild_id: GuildId, moderator_id: UserId) -> Result<Vec<ActionData>, ParseError> {
    if json.trim().is_empty() {
        tracing::error!("Empty AI response received, returning empty ActionData list.");
        return Ok(vec![]);
    }
    let root: Value = serde_json::from_str(json)?;
    let Some(users) = root.get("users").and_then(Value::as_array) else {
        return malformed("Missing or invalid 'users' array in AI output");
    };
    users.iter().map(|u| parse_user(u, guild_id, moderator_id)).collect()
}

fn parse_user(node: &Value, guild_id: GuildId, moderator_id: UserId) -> Result<ActionData, ParseError> {
    let user_id: UserId = parse_id(require_text(node, "user_id")?)?;
    let action = parse_action_type(&require_text(node, "action")?)?;
    let reason = require_text(node, "reason")?;

    let mut deletions = Vec::new();
    if let Some(channels) = node.get("channels").and_then(Value::as_array) {
        for ch in channels {
            let channel_id: ChannelId = parse_id(require_text(ch, "channel_id")?)?;
            let Some(ids) = ch.get("message_ids_to_delete").and_then(Value::as_array) else { continue };
            for m in ids {
                deletions.push(MessageDeletion { channel_id, message_id: parse_id::<MessageId>(as_text(m))? });
            }
        }
    }

    let data = ActionData {
        id: Uuid::new_v4(),
        timestamp: Utc::now(),
        guild_id, user_id, moderator_id, action, reason,
        timeout_duration: as_long(node.get("timeout_duration"), 0),
        ban_duration: as_long(node.get("ban_duration"), 0),
        deletions,
    };
    tracing::debug!("Parsed ActionData: userId={}, action={}, deletions={}", data.user_id, data.action, data.deletions.len());
    Ok(data)
}

#[cfg(test)]
mod tests {
    use super::*;
    const G: GuildId = GuildId(1);
    const MOD: UserId = UserId(2);

    #[test]
    fn blank_is_empty() {
        assert!(parse("   ", G, MOD).unwrap().is_empty());
    }

    #[test]
    fn full_user_with_deletions() {
        let j = r#"{"guild_id":"1","users":[{"user_id":"42","reason":"spam","action":"Timeout",
            "timeout_duration":600,"ban_duration":0,
            "channels":[{"channel_id":"7","message_ids_to_delete":["100","101"]},
                        {"channel_id":"8","message_ids_to_delete":[]}]}]}"#;
        let a = parse(j, G, MOD).unwrap();
        assert_eq!(a.len(), 1);
        let a = &a[0];
        assert_eq!((a.user_id, a.action, a.timeout_duration), (UserId(42), ActionType::Timeout, 600));
        assert_eq!(a.deletions, vec![
            MessageDeletion { channel_id: ChannelId(7), message_id: MessageId(100) },
            MessageDeletion { channel_id: ChannelId(7), message_id: MessageId(101) }]);
    }

    #[test]
    fn jackson_leniency_preserved() {
        // numeric user_id (asText), missing durations (asLong(0)), no channels key
        let j = r#"{"users":[{"user_id":42,"reason":"x","action":"null"}]}"#;
        let a = &parse(j, G, MOD).unwrap()[0];
        assert_eq!((a.user_id, a.action, a.timeout_duration, a.ban_duration), (UserId(42), ActionType::Null, 0, 0));
        assert!(a.deletions.is_empty());
    }

    #[test]
    fn errors() {
        assert!(matches!(parse("not json", G, MOD), Err(ParseError::Json(_))));
        assert!(matches!(parse(r#"{"users":"x"}"#, G, MOD), Err(ParseError::Malformed(m)) if m.contains("'users'")));
        assert!(matches!(parse(r#"{"users":[{"user_id":"1","reason":"  ","action":"ban"}]}"#, G, MOD),
            Err(ParseError::Malformed(m)) if m.contains("'reason'")));
        assert!(matches!(parse(r#"{"users":[{"user_id":"1","reason":"r","action":"explode"}]}"#, G, MOD),
            Err(ParseError::Malformed(m)) if m.contains("Unknown action type")));
        assert!(parse(r#"{"users":[{"user_id":"abc","reason":"r","action":"ban"}]}"#, G, MOD).is_err());
    }
}
