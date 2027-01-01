//! The JSON schema the reply has to match. It confines the model to the users, channels and
//! messages of the batch. Property order matters: the model writes them in this order, so it states
//! its reason before it commits to an action.

use serde_json::{Map, Value, json};
use serenity::model::id::{ChannelId, UserId};

use super::{Batch, MAX_BAN_SECS, MAX_TIMEOUT_SECS, offered_actions};
use crate::model::{ActionType, GuildPreferences};

pub fn output_schema(batch: &Batch, preferences: &GuildPreferences) -> Value {
    let actions: Vec<&str> = offered_actions(preferences)
        .map(ActionType::as_str)
        .collect();
    let users = batch
        .subjects()
        .map(|user| user_schema(batch, user.id, &actions))
        .collect();
    object([
        ("guild_id", string_enum(&[batch.guild_id.to_string()])),
        ("users", fixed_array(users)),
    ])
}

fn user_schema(batch: &Batch, user: UserId, actions: &[&str]) -> Value {
    let channels = deletable(batch, user)
        .into_iter()
        .map(|(channel, messages)| channel_schema(channel, &messages))
        .collect();
    object([
        ("user_id", string_enum(&[user.to_string()])),
        ("reason", json!({"type": "string"})),
        ("action", string_enum(actions)),
        ("channels", fixed_array(channels)),
        ("timeout_duration", integer(0, MAX_TIMEOUT_SECS)),
        ("ban_duration", integer(-1, MAX_BAN_SECS)),
    ])
}

/// Every channel the user appears in, with the ids of their messages there that may be deleted.
fn deletable(batch: &Batch, user: UserId) -> Vec<(ChannelId, Vec<String>)> {
    let new = batch.messages.iter().map(|message| (message, true));
    let old = batch.history.iter().map(|message| (message, false));
    let mut channels: Vec<(ChannelId, Vec<String>)> = Vec::new();
    for (message, is_new) in new.chain(old) {
        if message.author_id != user {
            continue;
        }
        let index = channels
            .iter()
            .position(|(id, _)| *id == message.channel_id)
            .unwrap_or_else(|| {
                channels.push((message.channel_id, Vec::new()));
                channels.len() - 1
            });
        if is_new {
            channels[index].1.push(message.id.to_string());
        }
    }
    for (_, messages) in &mut channels {
        messages.sort_unstable();
        messages.dedup();
    }
    channels
}

fn channel_schema(channel: ChannelId, messages: &[String]) -> Value {
    let ids = if messages.is_empty() {
        json!({"type": "array", "items": {"type": "string"}, "maxItems": 0})
    } else {
        json!({"type": "array", "items": string_enum(messages)})
    };
    object([
        ("channel_id", string_enum(&[channel.to_string()])),
        ("message_ids_to_delete", ids),
    ])
}

/// An object with exactly these properties.
fn object<const N: usize>(properties: [(&str, Value); N]) -> Value {
    let required = properties.each_ref().map(|(name, _)| *name);
    let properties: Map<String, Value> = properties
        .into_iter()
        .map(|(name, schema)| (name.to_owned(), schema))
        .collect();
    json!({
        "type": "object",
        "properties": properties,
        "required": required.as_slice(),
        "additionalProperties": false,
    })
}

/// An array with one item for each of `schemas`, so that nobody and no channel is left out.
fn fixed_array(schemas: Vec<Value>) -> Value {
    let count = schemas.len();
    if count == 0 {
        return json!({"type": "array", "maxItems": 0});
    }
    json!({"type": "array", "items": {"oneOf": schemas}, "minItems": count, "maxItems": count})
}

fn string_enum<S: serde::Serialize>(values: &[S]) -> Value {
    json!({"type": "string", "enum": values})
}

fn integer(minimum: i64, maximum: i64) -> Value {
    json!({"type": "integer", "minimum": minimum, "maximum": maximum})
}

#[cfg(test)]
mod tests {
    use serenity::model::id::GuildId;

    use super::*;
    use crate::ai::fixtures::*;

    fn preferences() -> GuildPreferences {
        GuildPreferences::new(GuildId::new(GUILD))
    }

    fn user_schemas(schema: &Value) -> &Vec<Value> {
        schema["properties"]["users"]["items"]["oneOf"]
            .as_array()
            .unwrap()
    }

    #[test]
    fn the_whole_schema_for_one_user() {
        let batch = Batch {
            guild_id: GuildId::new(GUILD),
            guild_name: "Server".into(),
            channels: vec![channel(GENERAL, "general"), channel(MEMES, "memes")],
            users: vec![user(ALICE, "Alice")],
            messages: vec![message(101, GENERAL, ALICE)],
            history: vec![message(52, MEMES, ALICE), message(50, GENERAL, ALICE)],
        };
        let expected = concat!(
            r#"{"type":"object","properties":{"#,
            r#""guild_id":{"type":"string","enum":["1"]},"#,
            r#""users":{"type":"array","items":{"oneOf":[{"type":"object","properties":{"#,
            r#""user_id":{"type":"string","enum":["10"]},"#,
            r#""reason":{"type":"string"},"#,
            r#""action":{"type":"string","enum":["null","warn","delete","timeout","kick","ban"]},"#,
            r#""channels":{"type":"array","items":{"oneOf":["#,
            r#"{"type":"object","properties":{"channel_id":{"type":"string","enum":["30"]},"#,
            r#""message_ids_to_delete":{"type":"array","items":{"type":"string","enum":["101"]}}},"#,
            r#""required":["channel_id","message_ids_to_delete"],"additionalProperties":false},"#,
            r#"{"type":"object","properties":{"channel_id":{"type":"string","enum":["31"]},"#,
            r#""message_ids_to_delete":{"type":"array","items":{"type":"string"},"maxItems":0}},"#,
            r#""required":["channel_id","message_ids_to_delete"],"additionalProperties":false}"#,
            r#"]},"minItems":2,"maxItems":2},"#,
            r#""timeout_duration":{"type":"integer","minimum":0,"maximum":2419200},"#,
            r#""ban_duration":{"type":"integer","minimum":-1,"maximum":31536000}},"#,
            r#""required":["user_id","reason","action","channels","timeout_duration","ban_duration"],"#,
            r#""additionalProperties":false}]},"minItems":1,"maxItems":1}},"#,
            r#""required":["guild_id","users"],"additionalProperties":false}"#,
        );
        assert_eq!(output_schema(&batch, &preferences()).to_string(), expected);
    }

    #[test]
    fn each_user_is_confined_to_their_own_new_messages() {
        let mut batch = batch();
        // Ids are listed in string order.
        batch.messages.push(message(1000, GENERAL, ALICE));
        batch.messages.push(message(99, GENERAL, ALICE));
        let schema = output_schema(&batch, &preferences());

        assert_eq!(schema["properties"]["users"]["minItems"], 2);
        let allowed: Vec<_> = user_schemas(&schema)
            .iter()
            .map(|user| {
                let channels: Vec<_> = user["properties"]["channels"]["items"]["oneOf"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|channel| {
                        let properties = &channel["properties"];
                        (
                            properties["channel_id"]["enum"][0].clone(),
                            properties["message_ids_to_delete"]["items"]["enum"].clone(),
                        )
                    })
                    .collect();
                (user["properties"]["user_id"]["enum"][0].clone(), channels)
            })
            .collect();
        assert_eq!(
            allowed,
            [
                (
                    json!("10"),
                    vec![
                        (json!("30"), json!(["1000", "101", "99"])),
                        (json!("31"), json!(["102"])),
                    ]
                ),
                (
                    json!("11"),
                    vec![(json!("30"), json!(["103"])), (json!("31"), Value::Null),]
                ),
            ]
        );
    }

    #[test]
    fn actions_the_server_disabled_are_not_offered() {
        let mut preferences = preferences();
        preferences.set_allowed(ActionType::Delete, false);
        preferences.set_allowed(ActionType::Ban, false);
        let schema = output_schema(&batch(), &preferences);
        for user in user_schemas(&schema) {
            assert_eq!(
                user["properties"]["action"]["enum"],
                json!(["null", "warn", "timeout", "kick"])
            );
        }
    }

    #[test]
    fn a_batch_without_subjects_allows_no_users() {
        let mut batch = batch();
        batch.users.clear();
        assert_eq!(
            output_schema(&batch, &preferences())["properties"]["users"],
            json!({"type": "array", "maxItems": 0})
        );
    }
}
