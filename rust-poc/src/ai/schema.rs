//! Port of `ai/DynamicSchemaGenerator.java` (376 lines Java -> ~150 here).
//!
//! The Java builds Jackson `ObjectNode`s imperatively and then converts to a Map to feed the OpenAI
//! SDK's `putAdditionalProperty`. Here the schema is a plain `serde_json::Value` built with `json!`,
//! which is also exactly what the Responses API wants in `text.format.schema` (see `inference.rs`).
//!
//! IMPORTANT: key order is load-bearing ("the model writes its reason before committing to an
//! action"), so `serde_json` is built with `preserve_order`. Without that feature `json!` objects are
//! sorted alphabetically and the behaviour would silently change — covered by `property_order_is_preserved`.
//!
//! The Java reads `PreferencesManager.getInstance()` (global singleton) inside the generator. Here the
//! enabled-action set is a plain parameter, which makes the function pure and trivially testable.
use crate::action::ActionType;
use crate::ids::{ChannelId, GuildId, MessageId, UserId};
use indexmap::{IndexMap, IndexSet};
use serde_json::{Map, Value, json};

pub struct BatchMessage { pub message_id: MessageId, pub is_history_context_window: bool }
pub struct BatchChannel { pub channel_id: ChannelId, pub messages: Vec<BatchMessage> }
pub struct BatchUser { pub user_id: UserId, pub channels: Vec<BatchChannel> }
pub struct Batch { pub guild_id: GuildId, pub users: Vec<BatchUser>, pub history_users: Vec<BatchUser> }

const MAX_TIMEOUT_SECS: i64 = 28 * 24 * 60 * 60;
const MAX_BAN_SECS: i64 = 365 * 24 * 60 * 60;

fn string_enum(v: impl ToString) -> Value { json!({"type": "string", "enum": [v.to_string()]}) }

fn seal(mut node: Value, required: &[&str]) -> Value {
    let o = node.as_object_mut().expect("object");
    o.insert("required".into(), json!(required));
    o.insert("additionalProperties".into(), json!(false));
    node
}

fn fixed_array(schemas: Vec<Value>) -> Value {
    if schemas.is_empty() {
        json!({"type": "array", "maxItems": 0})
    } else {
        let n = schemas.len();
        json!({"type": "array", "items": {"oneOf": schemas}, "minItems": n, "maxItems": n})
    }
}

fn action_enum(enabled: &dyn Fn(ActionType) -> bool) -> Value {
    let mut vals = vec!["null".to_string()];
    for t in [ActionType::Warn, ActionType::Delete, ActionType::Timeout, ActionType::Kick, ActionType::Ban] {
        if enabled(t) { vals.push(t.value().to_string()); }
    }
    json!({"type": "string", "enum": vals})
}

fn channel_schemas(chs: &IndexMap<ChannelId, IndexSet<MessageId>>) -> Vec<Value> {
    chs.iter().map(|(cid, mids)| {
        let mut sorted: Vec<String> = mids.iter().map(|m| m.to_string()).collect(); // string sort, like Java
        sorted.sort();
        let mid_constraint = if sorted.is_empty() {
            json!({"type": "array", "items": {"type": "string"}, "maxItems": 0})
        } else {
            json!({"type": "array", "items": {"type": "string", "enum": sorted}})
        };
        seal(json!({"type": "object", "properties": {
            "channel_id": string_enum(cid),
            "message_ids_to_delete": mid_constraint,
        }}), &["channel_id", "message_ids_to_delete"])
    }).collect()
}

/// Returns the JSON schema for the model's structured output.
pub fn build_schema(batch: &Batch, enabled: &dyn Fn(ActionType) -> bool) -> Value {
    let guild = batch.guild_id.to_string();
    if batch.users.is_empty() {
        tracing::warn!("Empty batch.users — no users to moderate");
        return seal(json!({"type": "object", "properties": {
            "guild_id": string_enum(&guild),
            "users": {"type": "array", "maxItems": 0},
        }}), &["guild_id", "users"]);
    }

    let mut ucm: IndexMap<UserId, IndexMap<ChannelId, IndexSet<MessageId>>> = IndexMap::new();
    for u in &batch.users {
        let mut ch = IndexMap::new();
        for c in &u.channels {
            let ids = c.messages.iter().filter(|m| !m.is_history_context_window).map(|m| m.message_id).collect();
            ch.insert(c.channel_id, ids); // later duplicate channel overwrites, as in Java's Map.put
        }
        ucm.insert(u.user_id, ch);
    }
    for h in &batch.history_users {
        if let Some(ch) = ucm.get_mut(&h.user_id) {
            for c in &h.channels { ch.entry(c.channel_id).or_default(); }
        }
    }

    let action = action_enum(enabled);
    let user_schemas = ucm.iter().map(|(uid, chs)| {
        // Property order matters for generation: reason is written before the action is committed to.
        let mut props = Map::new();
        props.insert("user_id".into(), string_enum(uid));
        props.insert("reason".into(), json!({"type": "string"}));
        props.insert("action".into(), action.clone());
        props.insert("channels".into(), fixed_array(channel_schemas(chs)));
        props.insert("timeout_duration".into(), json!({"type": "integer", "minimum": 0, "maximum": MAX_TIMEOUT_SECS}));
        props.insert("ban_duration".into(), json!({"type": "integer", "minimum": -1, "maximum": MAX_BAN_SECS}));
        seal(json!({"type": "object", "properties": props}),
             &["user_id", "reason", "action", "channels", "timeout_duration", "ban_duration"])
    }).collect();

    seal(json!({"type": "object", "properties": {
        "guild_id": string_enum(&guild),
        "users": fixed_array(user_schemas),
    }}), &["guild_id", "users"])
}

#[cfg(test)]
mod tests {
    use super::*;
    fn msg(id: u64, hist: bool) -> BatchMessage { BatchMessage { message_id: MessageId(id), is_history_context_window: hist } }
    fn batch() -> Batch {
        Batch {
            guild_id: GuildId(9),
            users: vec![BatchUser { user_id: UserId(5), channels: vec![BatchChannel {
                channel_id: ChannelId(1), messages: vec![msg(20, false), msg(100, false), msg(3, true)] }] }],
            history_users: vec![
                BatchUser { user_id: UserId(5), channels: vec![BatchChannel { channel_id: ChannelId(2), messages: vec![msg(7, true)] }] },
                BatchUser { user_id: UserId(6), channels: vec![BatchChannel { channel_id: ChannelId(3), messages: vec![] }] }, // not in batch: ignored
            ],
        }
    }
    const ALL: &dyn Fn(ActionType) -> bool = &|_| true;

    #[test]
    fn shape_and_constraints() {
        let s = build_schema(&batch(), ALL);
        assert_eq!(s["required"], json!(["guild_id", "users"]));
        assert_eq!(s["properties"]["guild_id"]["enum"], json!(["9"]));
        let users = &s["properties"]["users"];
        assert_eq!((&users["minItems"], &users["maxItems"]), (&json!(1), &json!(1)));
        let u = &users["items"]["oneOf"][0];
        assert_eq!(u["properties"]["user_id"]["enum"], json!(["5"]));
        assert_eq!(u["properties"]["action"]["enum"], json!(["null", "warn", "delete", "timeout", "kick", "ban"]));
        let chans = &u["properties"]["channels"]["items"]["oneOf"];
        // channel 1: history-window message 3 excluded, ids sorted as *strings* ("100" < "20")
        assert_eq!(chans[0]["properties"]["message_ids_to_delete"]["items"]["enum"], json!(["100", "20"]));
        // channel 2 only appears via history: present but nothing deletable
        assert_eq!(chans[1]["properties"]["channel_id"]["enum"], json!(["2"]));
        assert_eq!(chans[1]["properties"]["message_ids_to_delete"]["maxItems"], json!(0));
        // history user 6 isn't in the batch -> no extra user
        assert_eq!(users["maxItems"], json!(1));
    }

    #[test]
    fn disabled_actions_leave_the_enum() {
        let s = build_schema(&batch(), &|t| t != ActionType::Ban && t != ActionType::Kick);
        assert_eq!(s["properties"]["users"]["items"]["oneOf"][0]["properties"]["action"]["enum"],
                   json!(["null", "warn", "delete", "timeout"]));
    }

    #[test]
    fn property_order_is_preserved() {
        let s = build_schema(&batch(), ALL);
        let keys: Vec<_> = s["properties"]["users"]["items"]["oneOf"][0]["properties"].as_object().unwrap().keys().cloned().collect();
        assert_eq!(keys, ["user_id", "reason", "action", "channels", "timeout_duration", "ban_duration"]);
    }

    #[test]
    fn empty_batch() {
        let s = build_schema(&Batch { guild_id: GuildId(9), users: vec![], history_users: vec![] }, ALL);
        assert_eq!(s["properties"]["users"], json!({"type": "array", "maxItems": 0}));
        assert_eq!(s["additionalProperties"], json!(false));
    }
}
