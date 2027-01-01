//! Asking the model about a batch of messages: what it is told, what it may answer, and which of
//! those answers may be acted on.

mod inference;
mod input;
mod parser;
pub mod prompt;
mod schema;
mod validate;

use anyhow::Result;
use chrono::{DateTime, Utc};
use serenity::model::Permissions;
use serenity::model::id::{ChannelId, GuildId, MessageId, UserId};

use crate::model::{Action, ActionType, GuildPreferences};

pub use inference::Llm;

pub const MAX_TIMEOUT_SECS: i64 = 28 * 24 * 60 * 60;
pub const MAX_BAN_SECS: i64 = 365 * 24 * 60 * 60;

const STAFF_PERMISSIONS: Permissions = Permissions::ADMINISTRATOR
    .union(Permissions::MANAGE_GUILD)
    .union(Permissions::BAN_MEMBERS)
    .union(Permissions::KICK_MEMBERS)
    .union(Permissions::MODERATE_MEMBERS)
    .union(Permissions::MANAGE_MESSAGES);

/// Whether the model is told that a member is staff. `permissions` are the server-wide ones.
pub fn is_staff(permissions: Permissions) -> bool {
    permissions.intersects(STAFF_PERMISSIONS)
}

/// A message as it is queued and shown to the model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatMessage {
    pub id: MessageId,
    pub channel_id: ChannelId,
    pub author_id: UserId,
    /// Used for authors who are not among the batch's users.
    pub author_name: String,
    pub sent_at: DateTime<Utc>,
    /// Mentions are already written out by name.
    pub content: String,
    pub media: Vec<Media>,
    pub reply_to: Option<Reply>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Media {
    /// What the model knows it by: the attachment's id for an upload, and one made from the message's
    /// id for a linked GIF, which Discord gives none.
    pub id: String,
    pub url: String,
    pub kind: MediaKind,
}

/// How a file is sent to the model. A GIF counts as a video, which is the only way it is accepted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaKind {
    Image,
    Video,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reply {
    pub message_id: MessageId,
    /// Absent when the original was deleted or did not come with the reply.
    pub original: Option<RepliedTo>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepliedTo {
    pub author_id: UserId,
    pub author_name: String,
    /// The start of the original message.
    pub preview: String,
}

/// Everything the model is told about one run of a server's queue.
#[derive(Debug, Clone)]
pub struct Batch {
    pub guild_id: GuildId,
    pub guild_name: String,
    /// The channels the messages are in.
    pub channels: Vec<BatchChannel>,
    /// The authors of `messages`. A new message whose author is missing here is left out.
    pub users: Vec<BatchUser>,
    /// Messages that have not been reviewed yet, oldest arrival first. Only these can be deleted.
    pub messages: Vec<ChatMessage>,
    /// Earlier conversation, shown for context only.
    pub history: Vec<ChatMessage>,
}

#[derive(Debug, Clone)]
pub struct BatchChannel {
    pub id: ChannelId,
    pub name: String,
    /// The channel's own guidelines, or the generic ones.
    pub guidelines: String,
}

/// A member the model has to decide about.
#[derive(Debug, Clone)]
pub struct BatchUser {
    pub id: UserId,
    /// The name the server shows them under.
    pub name: String,
    pub joined_at: DateTime<Utc>,
    pub is_staff: bool,
    /// Role names, highest first, without `@everyone`.
    pub roles: Vec<String>,
    /// Their recent actions that have not been reversed, newest first.
    pub past_actions: Vec<Action>,
}

impl Batch {
    /// The users the model decides about: those listed who wrote one of the new messages.
    pub fn subjects(&self) -> impl Iterator<Item = &BatchUser> {
        self.users.iter().filter(|user| {
            self.messages
                .iter()
                .any(|message| message.author_id == user.id)
        })
    }
}

/// What the model may choose here, in the order the prompt and the schema list it.
fn offered_actions(preferences: &GuildPreferences) -> impl Iterator<Item = ActionType> {
    [
        ActionType::Null,
        ActionType::Warn,
        ActionType::Delete,
        ActionType::Timeout,
        ActionType::Kick,
        ActionType::Ban,
    ]
    .into_iter()
    .filter(|kind| preferences.allows(*kind))
}

/// Asks the model about `batch` and returns the actions that may be carried out and recorded,
/// including the decisions to do nothing. `instructions` is the server's
/// [system prompt](prompt::system_prompt).
pub async fn decide(
    llm: &Llm,
    instructions: &str,
    batch: &Batch,
    preferences: &GuildPreferences,
    moderator_id: UserId,
) -> Result<Vec<Action>> {
    if batch.subjects().next().is_none() {
        return Ok(Vec::new());
    }
    let content = input::user_content(batch, Utc::now())?;
    let schema = schema::output_schema(batch, preferences);
    let reply = llm.generate(instructions, content, schema).await?;
    tracing::debug!("Model reply for server {}: {reply}", batch.guild_id);
    let decisions = parser::parse(&reply)?;
    Ok(validate::actions(
        decisions,
        batch,
        preferences,
        moderator_id,
        Utc::now(),
    ))
}

#[cfg(test)]
pub(crate) mod fixtures {
    use chrono::TimeDelta;

    use super::*;

    pub const GUILD: u64 = 1;
    pub const ALICE: u64 = 10;
    pub const BOB: u64 = 11;
    /// Someone who only appears in the history.
    pub const CAROL: u64 = 12;
    pub const GENERAL: u64 = 30;
    pub const MEMES: u64 = 31;

    pub fn time(seconds: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_790_000_000, 0).unwrap() + TimeDelta::seconds(seconds)
    }

    /// A message sent `id` seconds after the epoch of the fixtures.
    pub fn message(id: u64, channel: u64, author: u64) -> ChatMessage {
        ChatMessage {
            id: MessageId::new(id),
            channel_id: ChannelId::new(channel),
            author_id: UserId::new(author),
            author_name: format!("name-{author}"),
            sent_at: time(id.cast_signed()),
            content: format!("message {id}"),
            media: Vec::new(),
            reply_to: None,
        }
    }

    pub fn user(id: u64, name: &str) -> BatchUser {
        BatchUser {
            id: UserId::new(id),
            name: name.into(),
            joined_at: time(-3600),
            is_staff: false,
            roles: Vec::new(),
            past_actions: Vec::new(),
        }
    }

    pub fn channel(id: u64, name: &str) -> BatchChannel {
        BatchChannel {
            id: ChannelId::new(id),
            name: name.into(),
            guidelines: format!("about {name}"),
        }
    }

    /// Alice wrote 101 in general and 102 in memes, Bob wrote 103 in general. Before that, Carol
    /// and Alice talked in general and Bob in memes.
    pub fn batch() -> Batch {
        Batch {
            guild_id: GuildId::new(GUILD),
            guild_name: "Server".into(),
            channels: vec![channel(GENERAL, "general"), channel(MEMES, "memes")],
            users: vec![user(ALICE, "Alice"), user(BOB, "Bob")],
            messages: vec![
                message(101, GENERAL, ALICE),
                message(102, MEMES, ALICE),
                message(103, GENERAL, BOB),
            ],
            history: vec![
                message(50, GENERAL, CAROL),
                message(51, GENERAL, ALICE),
                message(52, MEMES, BOB),
            ],
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use serde_json::{Value, json};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;
    use crate::config::AiConfig;
    use crate::model::MessageDeletion;

    /// A provider that answers every request with `answer` as the model's text.
    async fn model(answer: &Value) -> (MockServer, Llm) {
        let server = MockServer::start().await;
        let reply = json!({"choices": [{"message": {"content": answer.to_string()}}]});
        Mock::given(wiremock::matchers::any())
            .respond_with(ResponseTemplate::new(200).set_body_json(reply))
            .mount(&server)
            .await;
        let config = AiConfig {
            base_url: server.uri(),
            model_name: "m".into(),
            request_timeout: Duration::from_secs(5),
            reasoning_effort: None,
        };
        let llm = Llm::new(&config, "sk-test").unwrap();
        (server, llm)
    }

    async fn ask(llm: &Llm, batch: &Batch, preferences: &GuildPreferences) -> Result<Vec<Action>> {
        decide(llm, "instructions", batch, preferences, UserId::new(2)).await
    }

    #[tokio::test]
    async fn a_batch_is_sent_with_its_schema_and_the_answer_is_checked() {
        let (server, llm) = model(&json!({"guild_id": "1", "users": [
            {
                "user_id": "11", "reason": "rude", "action": "ban", "ban_duration": 60,
                "channels": [{"channel_id": "30", "message_ids_to_delete": ["103", "101"]}],
            },
            {"user_id": "999", "reason": "made up", "action": "kick"},
        ]}))
        .await;
        let batch = fixtures::batch();
        let mut preferences = GuildPreferences::new(batch.guild_id);
        preferences.set_allowed(ActionType::Kick, false);

        let actions = ask(&llm, &batch, &preferences).await.unwrap();

        assert_eq!(actions.len(), 1);
        assert_eq!(actions[0].user_id.get(), fixtures::BOB);
        assert_eq!(
            (actions[0].kind, actions[0].ban_secs),
            (ActionType::Ban, 60)
        );
        assert_eq!(
            actions[0].deletions,
            [MessageDeletion {
                channel_id: ChannelId::new(fixtures::GENERAL),
                message_id: MessageId::new(103),
            }]
        );

        let requests = server.received_requests().await.unwrap();
        let body: Value = serde_json::from_slice(&requests[0].body).unwrap();
        assert_eq!(
            body["messages"][0],
            json!({"role": "system", "content": "instructions"})
        );
        assert_eq!(
            body["response_format"]["json_schema"]["schema"].to_string(),
            schema::output_schema(&batch, &preferences).to_string()
        );
        let sent = body["messages"][1]["content"][0]["text"].as_str().unwrap();
        assert!(sent.contains(r#""message_id":"103""#));
    }

    #[tokio::test]
    async fn nothing_is_asked_when_there_is_nobody_to_decide_about() {
        let (server, llm) = model(&json!({"users": []})).await;
        let mut batch = fixtures::batch();
        batch.users.clear();
        let preferences = GuildPreferences::new(batch.guild_id);
        assert!(ask(&llm, &batch, &preferences).await.unwrap().is_empty());
        assert!(server.received_requests().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn an_answer_that_cannot_be_read_is_an_error() {
        let (_server, llm) = model(&json!("I think Bob should be banned")).await;
        let batch = fixtures::batch();
        let preferences = GuildPreferences::new(batch.guild_id);
        assert!(ask(&llm, &batch, &preferences).await.is_err());
    }

    #[test]
    fn staff_are_anyone_who_can_moderate() {
        for permission in [
            Permissions::ADMINISTRATOR,
            Permissions::MANAGE_GUILD,
            Permissions::BAN_MEMBERS,
            Permissions::KICK_MEMBERS,
            Permissions::MODERATE_MEMBERS,
            Permissions::MANAGE_MESSAGES,
        ] {
            assert!(is_staff(permission | Permissions::SEND_MESSAGES));
        }
        assert!(!is_staff(
            Permissions::SEND_MESSAGES | Permissions::MANAGE_CHANNELS
        ));
    }

    #[test]
    fn only_listed_authors_of_new_messages_are_subjects() {
        let mut batch = fixtures::batch();
        batch
            .users
            .push(fixtures::user(fixtures::CAROL, "Carol only has history"));
        batch.users.remove(1);
        let subjects: Vec<_> = batch.subjects().map(|user| user.id.get()).collect();
        assert_eq!(subjects, [fixtures::ALICE]);
    }
}
