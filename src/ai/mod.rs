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
use serde_json::Value;
use serenity::model::Permissions;
use serenity::model::id::{ChannelId, GuildId, MessageId, UserId};
use tracing::warn;

use crate::model::{Action, ActionType, GuildPreferences};

use inference::Failure;
pub use inference::Llm;
use input::Step;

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
    /// In bytes. Discord gives none for a linked GIF.
    pub size: Option<u32>,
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

/// One request and the decisions read from its reply.
async fn ask(
    llm: &Llm,
    instructions: &str,
    guild: GuildId,
    content: Vec<input::Part>,
    schema: Value,
) -> Result<Vec<parser::Decision>> {
    let reply = llm.generate(instructions, content, schema).await?;
    tracing::debug!("Model reply for server {guild}: {reply}");
    parser::parse(&reply)
}

/// Asks the model, with less and less media while a file could be what fails the request. One file
/// the provider cannot take fails all of it.
async fn ask_with_fallback(
    llm: &Llm,
    instructions: &str,
    batch: &Batch,
    schema: &Value,
) -> Result<Vec<parser::Decision>> {
    let limits = llm.media_limits();
    let build = |step| input::user_content(batch, Utc::now(), limits, step);
    let mut turn = build(Step::Everything)?;
    if turn.over_limit > 0 {
        warn!(guild = %batch.guild_id, count = turn.over_limit, "media of new messages is left out, over the configured limit");
    }
    let mut steps = [Step::NewMessages, Step::NewImages, Step::NoMedia].into_iter();
    loop {
        let sent = turn.sent;
        let error = match ask(
            llm,
            instructions,
            batch.guild_id,
            turn.parts,
            schema.clone(),
        )
        .await
        {
            Ok(decisions) => return Ok(decisions),
            Err(error) => error,
        };
        let failure = Failure::of(&error);
        if failure == Failure::Final {
            return Err(error);
        }
        // The next step that would change what is sent.
        turn = loop {
            let Some(step) = steps.next() else {
                return Err(error);
            };
            if failure == Failure::TimedOut && step != Step::NoMedia {
                continue;
            }
            let less = build(step)?;
            if less.sent != sent {
                break less;
            }
        };
        warn!(guild = %batch.guild_id, images = turn.sent.images, videos = turn.sent.videos, "asking the model again with less media, because the request failed: {error:#}");
    }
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
    let schema = schema::output_schema(batch, preferences);
    let decisions = ask_with_fallback(llm, instructions, batch, &schema).await?;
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

    use serde_json::json;
    use wiremock::matchers::{any, body_string_contains};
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
            max_images: 16,
            max_videos: 4,
        };
        let llm = Llm::new(&config, "sk-test").unwrap();
        (server, llm)
    }

    async fn decided(
        llm: &Llm,
        batch: &Batch,
        preferences: &GuildPreferences,
    ) -> Result<Vec<Action>> {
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

        let actions = decided(&llm, &batch, &preferences).await.unwrap();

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
        assert!(
            decided(&llm, &batch, &preferences)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(server.received_requests().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn an_answer_that_cannot_be_read_is_an_error() {
        let (_server, llm) = model(&json!("I think Bob should be banned")).await;
        let batch = fixtures::batch();
        let preferences = GuildPreferences::new(batch.guild_id);
        assert!(decided(&llm, &batch, &preferences).await.is_err());
    }

    /// A provider that refuses any request containing one of `refused`, and otherwise decides to do
    /// nothing.
    async fn refusing(refused: &[&str]) -> (MockServer, Llm) {
        failing(refused, ResponseTemplate::new(415), (16, 4)).await
    }

    const PATIENT: Duration = Duration::from_secs(5);

    /// As `refusing`, answering `failure` to what is refused, with these media limits.
    async fn failing(
        refused: &[&str],
        failure: ResponseTemplate,
        limits: (usize, usize),
    ) -> (MockServer, Llm) {
        waiting(refused, failure, limits, PATIENT).await
    }

    /// As `failing`, giving up on a request after `request_timeout`.
    async fn waiting(
        refused: &[&str],
        failure: ResponseTemplate,
        (max_images, max_videos): (usize, usize),
        request_timeout: Duration,
    ) -> (MockServer, Llm) {
        let server = MockServer::start().await;
        for part in refused {
            Mock::given(body_string_contains(*part))
                .respond_with(failure.clone())
                .mount(&server)
                .await;
        }
        let answer = json!({"users": []}).to_string();
        Mock::given(any())
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"choices": [{"message": {"content": answer}}]})),
            )
            .mount(&server)
            .await;
        let config = AiConfig {
            base_url: server.uri(),
            model_name: "m".into(),
            request_timeout,
            reasoning_effort: None,
            max_images,
            max_videos,
        };
        let llm = Llm::new(&config, "sk-test").unwrap();
        (server, llm)
    }

    fn one(id: &str, kind: MediaKind) -> Media {
        Media {
            id: id.into(),
            url: format!("https://cdn.example/{id}"),
            kind,
            size: None,
        }
    }

    /// A new image and video, and an image in the history.
    fn with_history_image(history: &str) -> Batch {
        let mut batch = with_media(&[MediaKind::Image, MediaKind::Video]);
        batch.history[0].media = vec![one(history, MediaKind::Image)];
        batch
    }

    fn with_media(kinds: &[MediaKind]) -> Batch {
        let mut batch = fixtures::batch();
        batch.messages[0].media = kinds
            .iter()
            .enumerate()
            .map(|(number, &kind)| Media {
                id: number.to_string(),
                url: format!("https://cdn.example/{number}"),
                kind,
                size: None,
            })
            .collect();
        batch
    }

    /// For each request: its image parts, video parts, and what the first message was said to hide.
    async fn attempts(server: &MockServer) -> Vec<(usize, usize, u64)> {
        server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .map(|request| {
                let body: Value = serde_json::from_slice(&request.body).unwrap();
                let parts = body["messages"][1]["content"].as_array().unwrap();
                let count = |kind: &str| parts.iter().filter(|part| part["type"] == kind).count();
                let text = parts[0]["text"].as_str().unwrap();
                let (_, json) = text.split_once("\n\n").unwrap();
                let json: Value = serde_json::from_str(json).unwrap();
                let hidden = json["channels"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .flat_map(|channel| channel["messages"].as_array().unwrap())
                    .filter_map(|message| message["media_not_shown"].as_u64())
                    .sum();
                (count("image_url"), count("video_url"), hidden)
            })
            .collect()
    }

    #[tokio::test]
    async fn a_refused_video_is_left_out_before_the_images_are() {
        let (server, llm) = refusing(&["video_url"]).await;
        let batch = with_media(&[MediaKind::Image, MediaKind::Video]);
        let preferences = GuildPreferences::new(batch.guild_id);
        decided(&llm, &batch, &preferences).await.unwrap();
        assert_eq!(attempts(&server).await, [(1, 1, 0), (1, 0, 1)]);
    }

    #[tokio::test]
    async fn refused_media_are_all_left_out_in_the_end() {
        for (kinds, expected) in [
            (
                &[MediaKind::Image, MediaKind::Video][..],
                &[(1, 1, 0), (1, 0, 1), (0, 0, 2)][..],
            ),
            (&[MediaKind::Image], &[(1, 0, 0), (0, 0, 1)]),
            (&[MediaKind::Video], &[(0, 1, 0), (0, 0, 1)]),
        ] {
            let (server, llm) = refusing(&["video_url", "image_url"]).await;
            let batch = with_media(kinds);
            let preferences = GuildPreferences::new(batch.guild_id);
            decided(&llm, &batch, &preferences).await.unwrap();
            assert_eq!(attempts(&server).await, expected, "{kinds:?}");
        }
    }

    #[tokio::test]
    async fn a_refused_image_in_history_costs_no_new_media() {
        let (server, llm) = refusing(&["cdn.example/bad"]).await;
        let batch = with_history_image("bad");
        let preferences = GuildPreferences::new(batch.guild_id);
        decided(&llm, &batch, &preferences).await.unwrap();
        assert_eq!(attempts(&server).await, [(2, 1, 0), (1, 1, 1)]);
    }

    #[tokio::test]
    async fn a_bad_key_and_a_rate_limit_are_not_asked_again() {
        for status in [401, 429] {
            let failure = ResponseTemplate::new(status);
            let (server, llm) = failing(&["model"], failure, (16, 4)).await;
            let batch = with_history_image("h");
            let preferences = GuildPreferences::new(batch.guild_id);
            assert!(decided(&llm, &batch, &preferences).await.is_err());
            assert_eq!(attempts(&server).await.len(), 1, "{status}");
        }
    }

    #[tokio::test]
    async fn a_link_the_provider_cannot_download_is_left_out() {
        let failure = ResponseTemplate::new(403);
        let (server, llm) = failing(&["video_url"], failure, (16, 4)).await;
        let batch = with_media(&[MediaKind::Video]);
        let preferences = GuildPreferences::new(batch.guild_id);
        decided(&llm, &batch, &preferences).await.unwrap();
        assert_eq!(attempts(&server).await, [(0, 1, 0), (0, 0, 1)]);
    }

    #[tokio::test]
    async fn after_a_timeout_only_a_request_without_media_is_tried() {
        let slow = ResponseTemplate::new(200).set_delay(Duration::from_secs(30));
        let short = Duration::from_millis(500);
        let (server, llm) = waiting(&["model"], slow, (16, 4), short).await;
        let batch = with_history_image("h");
        let preferences = GuildPreferences::new(batch.guild_id);
        assert!(decided(&llm, &batch, &preferences).await.is_err());
        assert_eq!(attempts(&server).await, [(2, 1, 0), (0, 0, 3)]);
    }

    #[tokio::test]
    async fn a_dead_link_answered_with_404_is_left_out() {
        let failure = ResponseTemplate::new(404);
        let (server, llm) = failing(&["cdn.example/gone"], failure, (16, 4)).await;
        let batch = with_history_image("gone");
        let preferences = GuildPreferences::new(batch.guild_id);
        decided(&llm, &batch, &preferences).await.unwrap();
        assert_eq!(attempts(&server).await, [(2, 1, 0), (1, 1, 1)]);
    }

    #[tokio::test]
    async fn a_timeout_reported_by_the_provider_also_goes_straight_to_no_media() {
        for status in [408, 504] {
            let failure = ResponseTemplate::new(status);
            let (server, llm) = failing(&["image_url"], failure, (16, 4)).await;
            let batch = with_history_image("h");
            let preferences = GuildPreferences::new(batch.guild_id);
            decided(&llm, &batch, &preferences).await.unwrap();
            assert_eq!(attempts(&server).await, [(2, 1, 0), (0, 0, 3)], "{status}");
        }
    }

    #[tokio::test]
    async fn the_configured_limits_decide_what_is_sent() {
        for (limits, expected) in [((1, 0), (1, 0, 2)), ((0, 1), (0, 1, 2))] {
            let (server, llm) = failing(&[], ResponseTemplate::new(415), limits).await;
            let batch = with_history_image("h");
            let preferences = GuildPreferences::new(batch.guild_id);
            decided(&llm, &batch, &preferences).await.unwrap();
            assert_eq!(attempts(&server).await, [expected], "{limits:?}");
        }
    }

    #[tokio::test]
    async fn the_last_error_is_returned_when_every_attempt_fails() {
        for (batch, requests) in [
            (with_history_image("h"), 4),
            (with_media(&[MediaKind::Image, MediaKind::Video]), 3),
            (with_media(&[MediaKind::Image]), 2),
            (with_media(&[MediaKind::Video]), 2),
            (with_media(&[]), 1),
        ] {
            // Every request names its model.
            let (server, llm) = refusing(&["model"]).await;
            let preferences = GuildPreferences::new(batch.guild_id);
            let error = decided(&llm, &batch, &preferences).await.unwrap_err();
            assert!(format!("{error:#}").contains("415"), "{error:#}");
            assert_eq!(attempts(&server).await.len(), requests);
        }
    }

    #[tokio::test]
    async fn an_unusable_reply_to_media_is_also_asked_again() {
        let (server, llm) = model(&json!("I cannot watch that")).await;
        let batch = with_media(&[MediaKind::Video]);
        let preferences = GuildPreferences::new(batch.guild_id);
        assert!(decided(&llm, &batch, &preferences).await.is_err());
        assert_eq!(attempts(&server).await, [(0, 1, 0), (0, 0, 1)]);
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
