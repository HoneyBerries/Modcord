//! Assembles what the model is shown for one run of a server's queue.
//!
//! Every Discord request is bounded by the configured timeout. A lookup that fails costs only its own
//! piece of context: a channel whose history cannot be read is skipped, and an author whose member
//! cannot be loaded gets no decision. Only a server that cannot be described at all, or a database
//! that cannot answer, fails the whole batch.

use std::collections::{HashMap, HashSet};
use std::hash::Hash;
use std::time::Duration;

use anyhow::{Context as _, Result};
use chrono::{DateTime, TimeDelta, Utc};
use futures::future;
use futures::stream::{self, StreamExt};
use serenity::client::Context;
use serenity::model::channel::{Channel, Message};
use serenity::model::guild::{Member, Role};
use serenity::model::id::{ChannelId, GuildId, MessageId, RoleId, UserId};
use tracing::warn;

use super::timed;
use crate::ai::prompt::text_or;
use crate::ai::{self, Batch, BatchChannel, BatchUser, ChatMessage};
use crate::app::App;
use crate::discord::content::{Names, add_missing_media, chat_message, is_conversation};

/// How many lookups of one kind run at the same time.
const LOOKUPS_IN_FLIGHT: usize = 8;
/// The most messages Discord returns in one request.
const DISCORD_PAGE_LIMIT: usize = 100;
const UNKNOWN_CHANNEL: &str = "Unknown";

/// Describes the server and its conversation for the batch of `messages`, which are the queued
/// messages to decide about, oldest first.
pub async fn build_batch(
    app: &App,
    ctx: &Context,
    guild: GuildId,
    messages: &[ChatMessage],
) -> Result<Batch> {
    let limit = app.config.moderation.discord_request_timeout;
    let now = Utc::now();
    // Not the cache: serenity does not apply guild updates to it.
    let server = timed(limit, ctx.http.get_guild(guild))
        .await
        .with_context(|| format!("could not load server {guild}"))?;

    let new_ids: HashSet<MessageId> = messages.iter().map(|message| message.id).collect();
    let new_authors = distinct(messages.iter().map(|message| message.author_id));
    let new_channels = distinct(messages.iter().map(|message| message.channel_id));

    let mut history = match history_page_size(app.config.moderation.history_context_messages) {
        Some(page) => read_history(ctx, limit, guild, &new_channels, page).await,
        None => Vec::new(),
    };
    let queue_duration = app.config.moderation.queue_duration;
    let max_age = app.config.moderation.history_context_max_age;
    // Before the queued messages are dropped from the history.
    let mut messages = messages.to_vec();
    add_late_media(&mut messages, &history);
    history.retain(|message| {
        is_conversation(message)
            && !new_ids.contains(&message.id)
            && within_history_window(*message.timestamp, now, queue_duration, max_age)
    });
    history.sort_by_key(|message| message.id);

    let authors = distinct(
        new_authors
            .iter()
            .copied()
            .chain(history.iter().map(|message| message.author.id)),
    );
    let members = fetch_members(ctx, limit, guild, &authors).await;
    let history = convert_history(ctx, guild, &history, &members);

    let created = *guild.created_at();
    let since = ago(now, app.config.moderation.past_actions_lookback);
    let mut users = Vec::with_capacity(new_authors.len());
    for author in new_authors {
        let Some(member) = members.get(&author) else {
            continue;
        };
        users.push(BatchUser {
            id: author,
            name: member.display_name().to_owned(),
            joined_at: member.joined_at.map_or(created, |joined| *joined),
            is_staff: ai::is_staff(server.member_permissions(member)),
            roles: role_names(
                server.roles.values(),
                &member.roles,
                RoleId::new(guild.get()),
            ),
            past_actions: app
                .db
                .recent_actions_for_member(guild, author, since)
                .await?,
        });
    }

    let mut channels = Vec::with_capacity(new_channels.len());
    for channel in new_channels {
        let name = channel_name(ctx, limit, guild, channel).await;
        let stored = app.db.channel_guidelines(guild, channel).await?;
        let guidelines = text_or(
            stored.as_ref().and_then(|stored| stored.text.as_deref()),
            &app.config.generic_channel_guidelines,
        );
        channels.push(BatchChannel {
            id: channel,
            name,
            guidelines: guidelines.to_owned(),
        });
    }

    Ok(Batch {
        guild_id: guild,
        guild_name: server.name,
        channels,
        users,
        messages,
        history,
    })
}

/// Discord often adds a link's embed just after the message arrives, so the fetched copy of a queued
/// message can show media that the queued one does not. Only messages within the fetched page can
/// gain media.
fn add_late_media(messages: &mut [ChatMessage], fetched: &[Message]) {
    for copy in fetched {
        if let Some(message) = messages.iter_mut().find(|message| message.id == copy.id) {
            add_missing_media(&mut message.media, copy);
        }
    }
}

async fn fetch_members(
    ctx: &Context,
    limit: Duration,
    guild: GuildId,
    users: &[UserId],
) -> HashMap<UserId, Member> {
    stream::iter(users.iter().copied())
        .map(|user| async move {
            timed(limit, guild.member(ctx, user))
                .await
                .inspect_err(|error| warn!(guild = %guild, user = %user, "could not load the member, so they are left out: {error}"))
                .ok()
                .map(|member| (user, member))
        })
        .buffer_unordered(LOOKUPS_IN_FLIGHT)
        .filter_map(future::ready)
        .collect()
        .await
}

/// The latest messages of each channel. A channel that cannot be read is logged and contributes
/// nothing.
async fn read_history(
    ctx: &Context,
    limit: Duration,
    guild: GuildId,
    channels: &[ChannelId],
    page: u8,
) -> Vec<Message> {
    stream::iter(channels.iter().copied())
        .map(|channel| async move {
            match timed(limit, ctx.http.get_messages(channel, None, Some(page))).await {
                Ok(messages) => messages,
                Err(error) => {
                    warn!(guild = %guild, channel = %channel, "could not read the channel's history, so it is left out: {error}");
                    Vec::new()
                }
            }
        })
        .buffer_unordered(LOOKUPS_IN_FLIGHT)
        .flat_map(stream::iter)
        .collect()
        .await
}

/// Turns fetched history into chat messages. Names come from the cache when it has the server, and
/// authors take the name they have in the server when their member is known.
fn convert_history(
    ctx: &Context,
    guild: GuildId,
    messages: &[Message],
    members: &HashMap<UserId, Member>,
) -> Vec<ChatMessage> {
    let cached = ctx.cache.guild(guild);
    let names = cached.as_deref();
    messages
        .iter()
        .map(|message| {
            let mut converted = chat_message(message, &names);
            if let Some(member) = members.get(&message.author.id) {
                converted.author_name = member.display_name().to_owned();
            }
            converted
        })
        .collect()
}

async fn channel_name(
    ctx: &Context,
    limit: Duration,
    guild: GuildId,
    channel: ChannelId,
) -> String {
    if let Some(name) = cached_channel_name(ctx, guild, channel) {
        return name;
    }
    match timed(limit, ctx.http.get_channel(channel)).await {
        Ok(Channel::Guild(found)) if found.guild_id == guild => found.name,
        Ok(_) => {
            warn!(guild = %guild, channel = %channel, "channel is not in this server");
            UNKNOWN_CHANNEL.to_owned()
        }
        Err(error) => {
            warn!(guild = %guild, channel = %channel, "could not load the channel name: {error}");
            UNKNOWN_CHANNEL.to_owned()
        }
    }
}

fn cached_channel_name(ctx: &Context, guild: GuildId, channel: ChannelId) -> Option<String> {
    let cached = ctx.cache.guild(guild)?;
    cached.channel(channel)
}

/// The number of history messages to read from each channel, or `None` when there are none to read.
fn history_page_size(configured: usize) -> Option<u8> {
    u8::try_from(configured.min(DISCORD_PAGE_LIMIT))
        .ok()
        .filter(|size| *size > 0)
}

/// Whether a message sent at `sent_at` belongs to the history: older than the queue window, but not
/// older than the history's maximum age.
fn within_history_window(
    sent_at: DateTime<Utc>,
    now: DateTime<Utc>,
    queue_duration: Duration,
    max_age: Duration,
) -> bool {
    sent_at >= ago(now, max_age) && sent_at < ago(now, queue_duration)
}

/// `span` before `now`. A span too large to represent reaches back to the beginning of time.
fn ago(now: DateTime<Utc>, span: Duration) -> DateTime<Utc> {
    TimeDelta::from_std(span)
        .ok()
        .and_then(|span| now.checked_sub_signed(span))
        .unwrap_or(DateTime::<Utc>::MIN_UTC)
}

/// The names of the roles a member holds, highest first. `@everyone` is left out, because every
/// member has it.
fn role_names<'a>(
    roles: impl Iterator<Item = &'a Role>,
    held: &[RoleId],
    everyone: RoleId,
) -> Vec<String> {
    let mut held_roles: Vec<&Role> = roles
        .filter(|role| role.id != everyone && held.contains(&role.id))
        .collect();
    held_roles.sort_by(|a, b| b.position.cmp(&a.position).then_with(|| a.id.cmp(&b.id)));
    held_roles
        .into_iter()
        .map(|role| role.name.clone())
        .collect()
}

/// The items in their first-seen order, without repeats.
fn distinct<T: Copy + Eq + Hash>(items: impl IntoIterator<Item = T>) -> Vec<T> {
    let mut seen = HashSet::new();
    items
        .into_iter()
        .filter(|item| seen.insert(*item))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::fixtures::{message, time};
    use crate::ai::{Media, MediaKind};

    const QUEUE: Duration = Duration::from_secs(30);
    const MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60);

    fn role(id: u64, name: &str, position: u16) -> Role {
        serde_json::from_value(serde_json::json!({
            "id": id.to_string(), "name": name, "position": position, "color": 0,
            "colors": {"primary_color": 0, "secondary_color": null, "tertiary_color": null},
            "hoist": false, "managed": false, "mentionable": false, "permissions": "0",
        }))
        .unwrap()
    }

    /// A message as Discord returns it, with one linked GIF.
    fn fetched_with_gif(id: u64) -> Message {
        serde_json::from_value(serde_json::json!({
            "id": id.to_string(), "channel_id": "30", "type": 0, "content": "edited since",
            "author": {"id": "10", "username": "alice", "discriminator": "0", "avatar": null},
            "timestamp": "2026-09-24T12:05:00Z", "edited_timestamp": null, "tts": false,
            "mention_everyone": false, "mentions": [], "mention_roles": [], "attachments": [],
            "pinned": false,
            "embeds": [{"type": "gifv", "video": {"url": format!("https://media.example/{id}.mp4")}}],
        }))
        .unwrap()
    }

    #[test]
    fn a_late_embed_adds_media_and_changes_nothing_else() {
        let mut queued = vec![message(101, 30, 10), message(102, 30, 10)];
        let fetched = [fetched_with_gif(101), fetched_with_gif(99)];

        add_late_media(&mut queued, &fetched);

        let mut expected = message(101, 30, 10);
        expected.media = vec![Media {
            id: "101-1".into(),
            url: "https://media.example/101.mp4".into(),
            kind: MediaKind::Video,
            size: None,
        }];
        assert_eq!(queued, [expected, message(102, 30, 10)]);

        let merged = queued.clone();
        add_late_media(&mut queued, &fetched);
        assert_eq!(queued, merged, "nothing is added twice");
    }

    #[test]
    fn history_is_read_in_pages_of_at_most_a_hundred_and_not_at_all_when_disabled() {
        assert_eq!(history_page_size(0), None);
        assert_eq!(history_page_size(5), Some(5));
        assert_eq!(history_page_size(100), Some(100));
        assert_eq!(history_page_size(250), Some(100));
    }

    #[test]
    fn history_is_the_span_between_the_queue_window_and_the_maximum_age() {
        let now = time(100_000);
        let within = |seconds_ago: i64| {
            within_history_window(time(100_000 - seconds_ago), now, QUEUE, MAX_AGE)
        };

        assert!(!within(0));
        assert!(!within(29));
        assert!(
            !within(30),
            "a message as old as the queue window is still new"
        );
        assert!(within(31));
        assert!(within(60));
        assert!(
            within(24 * 60 * 60),
            "the maximum age itself is still history"
        );
        assert!(!within(24 * 60 * 60 + 1));
    }

    #[test]
    fn a_maximum_age_too_large_to_represent_keeps_everything_old_enough() {
        let now = time(100_000);
        assert!(within_history_window(time(0), now, QUEUE, Duration::MAX));
    }

    #[test]
    fn roles_are_named_highest_first_without_everyone_or_roles_not_held() {
        let roles = [
            role(1, "Moderators", 5),
            role(2, "Everyone-not-really", 0),
            role(3, "Helpers", 2),
            role(4, "Not held", 9),
            role(10, "everyone", 0),
        ];
        let held = [
            RoleId::new(1),
            RoleId::new(3),
            RoleId::new(10),
            RoleId::new(2),
        ];
        assert_eq!(
            role_names(roles.iter(), &held, RoleId::new(10)),
            ["Moderators", "Helpers", "Everyone-not-really"]
        );
    }

    #[test]
    fn roles_at_the_same_position_are_ordered_by_id() {
        let roles = [role(8, "Eight", 3), role(5, "Five", 3)];
        let held = [RoleId::new(8), RoleId::new(5)];
        assert_eq!(
            role_names(roles.iter(), &held, RoleId::new(1)),
            ["Five", "Eight"]
        );
    }

    #[test]
    fn items_keep_their_first_order_and_drop_repeats() {
        assert_eq!(distinct([3, 1, 3, 2, 1]), [3, 1, 2]);
        assert!(distinct(std::iter::empty::<u64>()).is_empty());
    }
}
