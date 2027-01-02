//! Reading a Discord message the way a person in the channel sees it.

use std::num::NonZeroU64;
use std::sync::LazyLock;

use regex::{Captures, Regex};
use serenity::client::Context;
use serenity::model::channel::{
    Attachment, Embed, Message, MessageFlags, MessageReferenceKind, MessageType,
};
use serenity::model::guild::Guild;
use serenity::model::id::{ChannelId, GuildId, MessageId, RoleId, UserId};
use serenity::model::user::User;

use crate::ai::{ChatMessage, Media, MediaKind, RepliedTo, Reply};

const REPLY_PREVIEW_CHARS: usize = 200;
/// Not TIFF or SVG: providers refuse them, and with them the whole request.
const IMAGE_EXTENSIONS: [&str; 5] = ["jpg", "jpeg", "png", "webp", "apng"];
const VIDEO_EXTENSIONS: [&str; 7] = ["gif", "mp4", "mov", "webm", "m4v", "avi", "mkv"];
const UNPLAYED_EXTENSIONS: [&str; 2] = ["avi", "mkv"];

static MARKUP: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        "<(?:@!?(?<user>[0-9]+)",
        "|@&(?<role>[0-9]+)",
        "|#(?<channel>[0-9]+)",
        "|a?:(?<emoji>[A-Za-z0-9_]+):[0-9]+)>",
    ))
    .expect("the pattern is valid")
});

/// The most characters Discord accepts in one message's content.
pub const MESSAGE_CHARS: usize = 2000;

/// How many messages of a rules channel are read.
pub const RULES_MESSAGE_LIMIT: u8 = 100;

/// The rules as the model reads them: each message's text and embeds, oldest first, with blank messages
/// left out.
pub fn rules_text(ctx: &Context, guild: GuildId, newest_first: &[Message]) -> String {
    let server = ctx.cache.guild(guild);
    newest_first
        .iter()
        .rev()
        .map(|message| chat_message(message, &server.as_deref()).content)
        .filter(|text| !text.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// The names behind the ids in a message. An id that is not known is left as written.
pub trait Names {
    /// The name a member of the server is shown under.
    fn member(&self, id: UserId) -> Option<String>;
    fn role(&self, id: RoleId) -> Option<String>;
    fn channel(&self, id: ChannelId) -> Option<String>;
}

impl Names for Guild {
    fn member(&self, id: UserId) -> Option<String> {
        self.members
            .get(&id)
            .map(|member| member.display_name().to_owned())
    }

    fn role(&self, id: RoleId) -> Option<String> {
        self.roles.get(&id).map(|role| role.name.clone())
    }

    fn channel(&self, id: ChannelId) -> Option<String> {
        self.channels
            .get(&id)
            .or_else(|| self.threads.iter().find(|thread| thread.id == id))
            .map(|channel| channel.name.clone())
    }
}

/// A server that may not be cached.
impl<N: Names> Names for Option<&N> {
    fn member(&self, id: UserId) -> Option<String> {
        self.and_then(|names| names.member(id))
    }

    fn role(&self, id: RoleId) -> Option<String> {
        self.and_then(|names| names.role(id))
    }

    fn channel(&self, id: ChannelId) -> Option<String> {
        self.and_then(|names| names.channel(id))
    }
}

/// Whether a message is part of the conversation, and so may be shown to the model as context.
pub fn is_conversation(message: &Message) -> bool {
    let empty = message.content.trim().is_empty()
        && message.attachments.is_empty()
        && message.embeds.is_empty();
    !(empty
        || message.author.system
        || message.webhook_id.is_some()
        || has_flag(message, MessageFlags::IS_VOICE_MESSAGE))
}

/// Whether a message is to be moderated. The caller has to know it is from a server: Discord only
/// says so on messages that arrive over the gateway, not on fetched ones.
pub fn is_moderatable(message: &Message) -> bool {
    is_conversation(message)
        && !message.author.bot
        && !has_flag(message, MessageFlags::EPHEMERAL)
        && matches!(
            message.kind,
            MessageType::Regular | MessageType::InlineReply
        )
}

fn has_flag(message: &Message, flag: MessageFlags) -> bool {
    message.flags.is_some_and(|flags| flags.contains(flag))
}

pub fn chat_message(message: &Message, names: &impl Names) -> ChatMessage {
    ChatMessage {
        id: message.id,
        channel_id: message.channel_id,
        author_id: message.author.id,
        author_name: author_name(message, names),
        sent_at: *message.timestamp,
        content: content(message, names),
        media: media(message),
        reply_to: reply(message, names),
    }
}

/// The message's uploads, then its linked GIFs.
fn media(message: &Message) -> Vec<Media> {
    let mut media = uploads(message).collect();
    for url in gif_urls(message) {
        add_gif(&mut media, message.id, url);
    }
    media
}

/// Adds to `media` what `message` shows and the list lacks. Uploads are told apart by id, because the
/// links to them are signed anew on every fetch, and GIFs by link, because their ids only count them.
pub fn add_missing_media(media: &mut Vec<Media>, message: &Message) {
    for upload in uploads(message) {
        if !media.iter().any(|known| known.id == upload.id) {
            media.push(upload);
        }
    }
    for url in gif_urls(message) {
        if !media.iter().any(|known| known.url == url) {
            add_gif(media, message.id, url);
        }
    }
}

fn uploads(message: &Message) -> impl Iterator<Item = Media> {
    message.attachments.iter().filter_map(|attachment| {
        Some(Media {
            id: attachment.id.to_string(),
            url: attachment.url.clone(),
            kind: upload_kind(attachment)?,
        })
    })
}

/// The video files behind linked GIFs (Tenor, Giphy). Other embeds' videos are left out: many are
/// player pages, as YouTube's are, and although some are files, such as a pasted .mp4 link, the
/// embed does not say which.
fn gif_urls(message: &Message) -> impl Iterator<Item = &str> {
    message
        .embeds
        .iter()
        .filter(|embed| embed.kind.as_deref() == Some("gifv"))
        .filter_map(|embed| Some(embed.video.as_ref()?.url.as_str()))
        .filter(|url| url.starts_with("https://"))
}

/// Gives the GIF the first number that no other item of the message has.
fn add_gif(media: &mut Vec<Media>, message: MessageId, url: &str) {
    let mut number = 1;
    let mut id = format!("{message}-{number}");
    while media.iter().any(|known| known.id == id) {
        number += 1;
        id = format!("{message}-{number}");
    }
    media.push(Media {
        id,
        url: url.to_owned(),
        kind: MediaKind::Video,
    });
}

/// The message's own text comes first. Embeds follow it rather than replacing it, so that a link
/// preview cannot hide what the person wrote from the model.
fn content(message: &Message, names: &impl Names) -> String {
    let text = display_text(&message.content, &message.mentions, names);
    if message.embeds.is_empty() {
        return text;
    }
    let embeds = flatten(&message.embeds);
    if text.trim().is_empty() {
        embeds
    } else {
        format!("{text}\n{embeds}")
    }
}

fn author_name(message: &Message, names: &impl Names) -> String {
    match &message.member {
        // What arrived with the message is at least as new as anything cached.
        Some(member) => member
            .nick
            .clone()
            .unwrap_or_else(|| message.author.display_name().to_owned()),
        None => member_or_user_name(&message.author, names),
    }
}

fn member_or_user_name(user: &User, names: &impl Names) -> String {
    names
        .member(user.id)
        .unwrap_or_else(|| user.display_name().to_owned())
}

/// `text` with mentions and custom emoji written as Discord's client shows them.
fn display_text(text: &str, mentioned: &[User], names: &impl Names) -> String {
    let user_name = |id: UserId| {
        names.member(id).or_else(|| {
            let user = mentioned.iter().find(|user| user.id == id)?;
            let nick = user
                .member
                .as_ref()
                .and_then(|member| member.nick.as_deref());
            Some(nick.unwrap_or_else(|| user.display_name()).to_owned())
        })
    };
    MARKUP
        .replace_all(text, |markup: &Captures| {
            let id = |group| markup.name(group)?.as_str().parse::<NonZeroU64>().ok();
            let shown = if let Some(emoji) = markup.name("emoji") {
                Some(format!(":{}:", emoji.as_str()))
            } else if let Some(user) = id("user") {
                user_name(user.into()).map(|name| format!("@{name}"))
            } else if let Some(role) = id("role") {
                names.role(role.into()).map(|name| format!("@{name}"))
            } else {
                id("channel")
                    .and_then(|channel| names.channel(channel.into()))
                    .map(|name| format!("#{name}"))
            };
            shown.unwrap_or_else(|| markup[0].to_owned())
        })
        .into_owned()
}

fn flatten(embeds: &[Embed]) -> String {
    let mut text = String::new();
    let mut line = |parts: &[&str]| {
        text.extend(parts.iter().copied());
        text.push('\n');
    };
    for embed in embeds {
        if let Some(title) = &embed.title {
            line(&["**", title, "**"]);
        }
        if let Some(description) = &embed.description {
            line(&[description]);
        }
        if let Some(author) = &embed.author {
            line(&["Author: ", &author.name]);
        }
        if let Some(footer) = &embed.footer {
            line(&["Footer: ", &footer.text]);
        }
        for field in &embed.fields {
            line(&[&field.name, ": ", &field.value]);
        }
        if let Some(url) = &embed.url {
            line(&["URL: ", url]);
        }
        line(&["\n-----------\n"]);
    }
    text.trim_matches(|c| c <= ' ').to_owned()
}

fn upload_kind(attachment: &Attachment) -> Option<MediaKind> {
    let (_, extension) = attachment.filename.rsplit_once('.')?;
    let is_one_of = |known: &[&str]| {
        known
            .iter()
            .any(|known| known.eq_ignore_ascii_case(extension))
    };
    // Discord only reports dimensions for files it could read as media, and it does not play these.
    if attachment.width.is_none() && !is_one_of(&UNPLAYED_EXTENSIONS) {
        return None;
    }
    if is_one_of(&VIDEO_EXTENSIONS) {
        Some(MediaKind::Video)
    } else {
        is_one_of(&IMAGE_EXTENSIONS).then_some(MediaKind::Image)
    }
}

fn reply(message: &Message, names: &impl Names) -> Option<Reply> {
    let reference = message.message_reference.as_ref()?;
    // Forwards and system notices carry a reference too.
    if message.kind != MessageType::InlineReply || reference.kind != MessageReferenceKind::Default {
        return None;
    }
    Some(Reply {
        message_id: reference.message_id?,
        original: message
            .referenced_message
            .as_deref()
            .map(|original| RepliedTo {
                author_id: original.author.id,
                author_name: member_or_user_name(&original.author, names),
                preview: preview(display_text(&original.content, &original.mentions, names)),
            }),
    })
}

fn preview(mut text: String) -> String {
    if let Some((end, _)) = text.char_indices().nth(REPLY_PREVIEW_CHARS) {
        text.truncate(end);
        text.push('…');
    }
    text
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use serde_json::{Value, json};
    use serenity::model::channel::GuildChannel;
    use serenity::model::guild::{Member, Role};
    use serenity::model::id::MessageId;

    use super::*;

    #[derive(Default)]
    struct Server {
        members: HashMap<u64, &'static str>,
        roles: HashMap<u64, &'static str>,
        channels: HashMap<u64, &'static str>,
    }

    impl Names for Server {
        fn member(&self, id: UserId) -> Option<String> {
            self.members.get(&id.get()).map(|&name| name.to_owned())
        }

        fn role(&self, id: RoleId) -> Option<String> {
            self.roles.get(&id.get()).map(|&name| name.to_owned())
        }

        fn channel(&self, id: ChannelId) -> Option<String> {
            self.channels.get(&id.get()).map(|&name| name.to_owned())
        }
    }

    fn server() -> Server {
        Server {
            members: HashMap::from([(10, "Cached Nick")]),
            roles: HashMap::from([(20, "Helpers")]),
            channels: HashMap::from([(30, "general")]),
        }
    }

    fn user(id: u64, username: &str, global_name: Option<&str>) -> Value {
        json!({
            "id": id.to_string(), "username": username, "global_name": global_name,
            "discriminator": "0", "avatar": null,
        })
    }

    /// A gateway message as Discord sends it, with the given fields replaced.
    fn payload(changes: Value) -> Value {
        let mut message = json!({
            "id": "100", "channel_id": "30", "guild_id": "1", "type": 0,
            "author": user(5, "alice_01", Some("Alice")),
            "content": "hello", "timestamp": "2026-09-24T12:05:00.250Z",
            "edited_timestamp": null, "tts": false, "mention_everyone": false,
            "mentions": [], "mention_roles": [], "attachments": [], "embeds": [], "pinned": false,
        });
        let fields = message.as_object_mut().unwrap();
        fields.extend(changes.as_object().unwrap().clone());
        message
    }

    fn message(changes: Value) -> Message {
        serde_json::from_value(payload(changes)).unwrap()
    }

    fn read(changes: Value) -> ChatMessage {
        chat_message(&message(changes), &server())
    }

    fn content(text: &str) -> String {
        read(json!({"content": text})).content
    }

    #[test]
    fn a_plain_message_keeps_its_identity() {
        let read = read(json!({}));
        assert_eq!(read.id, MessageId::new(100));
        assert_eq!(read.channel_id, ChannelId::new(30));
        assert_eq!(read.author_id, UserId::new(5));
        assert_eq!(read.sent_at.to_rfc3339(), "2026-09-24T12:05:00.250+00:00");
        assert_eq!(read.content, "hello");
        assert!(read.media.is_empty() && read.reply_to.is_none());
    }

    #[test]
    fn mentions_and_emoji_are_written_as_the_client_shows_them() {
        assert_eq!(
            content("<@10> and <@!10>: <@&20> see <#30> <:blob_1:40> <a:party:41>"),
            "@Cached Nick and @Cached Nick: @Helpers see #general :blob_1: :party:"
        );
    }

    #[test]
    fn mentioned_users_who_are_not_cached_are_named_from_the_message() {
        let mut with_nick = user(11, "bob_02", Some("Bob"));
        with_nick["member"] = json!({"nick": "Bobby", "roles": [], "deaf": false, "mute": false});
        let read = read(json!({
            "content": "<@11> <@12> <@13>",
            "mentions": [with_nick, user(12, "carol", Some("Carol C")), user(13, "dave", None)],
        }));
        assert_eq!(read.content, "@Bobby @Carol C @dave");
    }

    #[test]
    fn unknown_ids_and_other_markup_stay_as_written() {
        let text = "<@99> <@&99> <#99> @everyone <t:1700000000:R> </help:50> <@abc> <#0> \
                    <@99999999999999999999> <:no emoji:1> a < b > c";
        assert_eq!(content(text), text);
    }

    #[test]
    fn replaced_names_are_not_interpreted_again() {
        let mut server = server();
        server.roles.insert(21, "<#30>");
        let read = chat_message(&message(json!({"content": "<@&21>"})), &server);
        assert_eq!(read.content, "@<#30>");
    }

    #[test]
    fn the_author_is_named_as_the_server_shows_them() {
        let member = |nick: Option<&str>| json!({"member": {"nick": nick, "roles": [], "deaf": false, "mute": false}});
        assert_eq!(read(member(Some("Ally"))).author_name, "Ally");
        assert_eq!(read(member(None)).author_name, "Alice");
        assert_eq!(read(json!({})).author_name, "Alice");
        // Messages from the history carry no member data.
        let cached = read(json!({"author": user(10, "erin", None)}));
        assert_eq!(cached.author_name, "Cached Nick");
    }

    #[test]
    fn nothing_is_replaced_without_a_cached_server() {
        let missing: Option<&Server> = None;
        let read = chat_message(&message(json!({"content": "<@&20>"})), &missing);
        assert_eq!(read.content, "<@&20>");
        assert_eq!(Some(&server()).role(RoleId::new(20)).unwrap(), "Helpers");
    }

    #[test]
    fn a_cached_server_knows_members_roles_channels_and_threads() {
        let mut member = Member::default();
        member.nick = Some("Nick".into());
        let mut role = Role::default();
        role.name = "Helpers".into();
        let mut channel = GuildChannel::default();
        channel.name = "general".into();
        let mut thread = GuildChannel::default();
        thread.id = ChannelId::new(31);
        thread.name = "a thread".into();
        let mut guild = Guild::default();
        guild.members.insert(UserId::new(10), member);
        guild.roles.insert(RoleId::new(20), role);
        guild.channels.insert(ChannelId::new(30), channel);
        guild.threads.push(thread);

        let message = message(json!({"content": "<@10> <@&20> <#30> <#31> <#32>"}));
        assert_eq!(
            chat_message(&message, &guild).content,
            "@Nick @Helpers #general #a thread <#32>"
        );
    }

    #[test]
    fn embeds_are_added_after_the_text() {
        let read = read(json!({
            "content": "look <@10>",
            "embeds": [
                {
                    "title": "Title", "description": "Body <@10>",
                    "author": {"name": "Writer"}, "footer": {"text": "Small print"},
                    "fields": [
                        {"name": "One", "value": "1", "inline": false},
                        {"name": "Two", "value": "2", "inline": true},
                    ],
                    "url": "https://example.com/a",
                },
                {"description": "Second"},
            ],
        }));
        assert_eq!(
            read.content,
            "look @Cached Nick\n**Title**\nBody <@10>\nAuthor: Writer\nFooter: Small print\nOne: 1\n\
             Two: 2\nURL: https://example.com/a\n\n-----------\n\nSecond\n\n-----------"
        );
    }

    #[test]
    fn an_embed_alone_has_no_leading_line() {
        let read = read(json!({"content": " ", "embeds": [{"description": "Preview"}]}));
        assert_eq!(read.content, "Preview\n\n-----------");
    }

    fn attachment(id: u64, filename: &str, width: Option<u32>) -> Value {
        json!({
            "id": id.to_string(), "filename": filename, "size": 1, "width": width,
            "height": width, "url": format!("https://cdn.example/{id}/{filename}"),
            "proxy_url": "https://proxy.example/x",
        })
    }

    /// Each item as its id, kind and link.
    fn listed(media: &[Media]) -> Vec<(&str, MediaKind, &str)> {
        media
            .iter()
            .map(|item| (item.id.as_str(), item.kind, item.url.as_str()))
            .collect()
    }

    fn kind_of(filename: &str, width: Option<u32>) -> Option<MediaKind> {
        let read = read(json!({"attachments": [attachment(1, filename, width)]}));
        read.media.first().map(|item| item.kind)
    }

    #[test]
    fn image_types_that_providers_refuse_are_left_out() {
        for filename in ["scan.tiff", "logo.svg"] {
            assert_eq!(kind_of(filename, Some(10)), None, "{filename}");
        }
    }

    #[test]
    fn uploads_are_sorted_into_images_and_videos_by_extension_in_any_case() {
        for (extensions, kind) in [
            (&IMAGE_EXTENSIONS[..], MediaKind::Image),
            (&VIDEO_EXTENSIONS[..], MediaKind::Video),
        ] {
            for extension in extensions {
                for extension in [(*extension).to_owned(), extension.to_uppercase()] {
                    let filename = format!("a.b.{extension}");
                    assert_eq!(kind_of(&filename, Some(10)), Some(kind), "{filename}");
                }
            }
        }
        for filename in ["setup.exe", "sound.mp3", "png", "gif", "clip.mp4.zip"] {
            assert_eq!(kind_of(filename, Some(10)), None, "{filename}");
        }
    }

    #[test]
    fn gifs_mov_webm_and_m4v_are_videos() {
        for filename in ["a.gif", "a.mp4", "a.mov", "a.webm", "a.m4v"] {
            assert_eq!(kind_of(filename, Some(10)), Some(MediaKind::Video));
        }
    }

    #[test]
    fn avi_and_mkv_are_videos_even_without_dimensions() {
        for filename in ["a.avi", "a.MKV"] {
            assert_eq!(
                kind_of(filename, None),
                Some(MediaKind::Video),
                "{filename}"
            );
        }
    }

    #[test]
    fn an_upload_without_dimensions_is_left_out() {
        for filename in ["unreadable.png", "unreadable.mp4", "unreadable.gif"] {
            assert_eq!(kind_of(filename, None), None, "{filename}");
        }
    }

    #[test]
    fn uploads_keep_their_id_and_link() {
        let read = read(json!({"attachments": [
            attachment(1, "photo.JPG", Some(10)),
            attachment(2, "clip.mp4", Some(10)),
        ]}));
        assert_eq!(
            listed(&read.media),
            [
                ("1", MediaKind::Image, "https://cdn.example/1/photo.JPG"),
                ("2", MediaKind::Video, "https://cdn.example/2/clip.mp4"),
            ]
        );
    }

    fn embed(kind: &str, video: Option<&str>) -> Value {
        let mut embed = json!({"type": kind, "url": "https://tenor.com/view/1"});
        if let Some(url) = video {
            embed["video"] = json!({"url": url, "width": 10, "height": 10});
        }
        embed
    }

    #[test]
    fn linked_gifs_are_videos_numbered_within_the_message() {
        let read = read(json!({
            "attachments": [attachment(1, "photo.png", Some(10))],
            "embeds": [
                embed("gifv", Some("https://media.example/a.mp4")),
                embed("video", Some("https://www.youtube.com/embed/x")),
                embed("gifv", None),
                embed("gifv", Some("https://media.example/b.mp4")),
            ],
        }));
        assert_eq!(
            listed(&read.media),
            [
                ("1", MediaKind::Image, "https://cdn.example/1/photo.png"),
                ("100-1", MediaKind::Video, "https://media.example/a.mp4"),
                ("100-2", MediaKind::Video, "https://media.example/b.mp4"),
            ]
        );
    }

    #[test]
    fn only_a_gif_embed_with_a_video_link_is_media() {
        for embed in [
            embed("gifv", None),
            embed("gifv", Some("http://media.example/a.mp4")),
            embed("video", Some("https://www.youtube.com/embed/x")),
            embed("rich", Some("https://media.example/a.mp4")),
            json!({"video": {"url": "https://media.example/a.mp4"}}),
        ] {
            assert!(read(json!({"embeds": [embed]})).media.is_empty(), "{embed}");
        }
    }

    #[test]
    fn missing_media_is_added_once_and_without_clashing_ids() {
        let late = embed("gifv", Some("https://media.example/a.mp4"));
        let known = embed("gifv", Some("https://media.example/b.mp4"));
        let mut media = read(json!({
            "attachments": [attachment(1, "photo.png", Some(10))],
            "embeds": [known],
        }))
        .media;
        let mut upload = attachment(1, "photo.png", Some(10));
        upload["url"] = json!("https://cdn.example/1/photo.png?signed=again");
        let fetched = message(json!({
            "attachments": [upload, attachment(2, "clip.mp4", Some(10))],
            "embeds": [late, known],
        }));

        add_missing_media(&mut media, &fetched);
        add_missing_media(&mut media, &fetched);

        assert_eq!(
            listed(&media),
            [
                ("1", MediaKind::Image, "https://cdn.example/1/photo.png"),
                ("100-1", MediaKind::Video, "https://media.example/b.mp4"),
                ("2", MediaKind::Video, "https://cdn.example/2/clip.mp4"),
                ("100-2", MediaKind::Video, "https://media.example/a.mp4"),
            ]
        );
    }

    fn reply_to(referenced: Value) -> Value {
        json!({
            "type": 19,
            "message_reference": {"message_id": "90", "channel_id": "30"},
            "referenced_message": referenced,
        })
    }

    #[test]
    fn replies_carry_a_preview_of_the_original() {
        let original = payload(json!({
            "id": "90", "author": user(10, "erin", None), "content": "ping <@&20>",
            "embeds": [{"description": "not part of the preview"}],
        }));
        let reply = read(reply_to(original)).reply_to.unwrap();
        assert_eq!(reply.message_id, MessageId::new(90));
        assert_eq!(
            reply.original,
            Some(RepliedTo {
                author_id: UserId::new(10),
                author_name: "Cached Nick".into(),
                preview: "ping @Helpers".into(),
            })
        );
    }

    #[test]
    fn long_previews_are_cut_between_characters() {
        let preview_of = |text: String| {
            let original = payload(json!({"content": text}));
            read(reply_to(original))
                .reply_to
                .unwrap()
                .original
                .unwrap()
                .preview
        };
        assert_eq!(preview_of("é".repeat(200)), "é".repeat(200));
        assert_eq!(preview_of("😀".repeat(201)), "😀".repeat(200) + "…");
    }

    #[test]
    fn a_reply_to_a_deleted_message_keeps_only_its_id() {
        let reply = read(reply_to(Value::Null)).reply_to.unwrap();
        assert_eq!(reply.message_id, MessageId::new(90));
        assert_eq!(reply.original, None);
    }

    #[test]
    fn forwards_and_other_references_are_not_replies() {
        let reference = json!({"message_id": "90", "channel_id": "30"});
        let forward = json!({"type": 1, "message_id": "90", "channel_id": "30"});
        for changes in [
            json!({"type": 6, "message_reference": reference}),
            json!({"type": 19, "message_reference": forward}),
            json!({"type": 19}),
        ] {
            assert!(read(changes.clone()).reply_to.is_none(), "{changes}");
        }
    }

    #[test]
    fn people_talking_are_moderated() {
        for changes in [
            json!({}),
            json!({"type": 19}),
            // A message fetched over REST names no server.
            json!({"guild_id": null}),
            json!({"content": "", "attachments": [attachment(1, "setup.exe", None)]}),
            json!({"content": "", "embeds": [{"title": "t"}]}),
        ] {
            let message = message(changes.clone());
            assert!(is_conversation(&message), "{changes}");
            assert!(is_moderatable(&message), "{changes}");
        }
    }

    #[test]
    fn bots_are_context_but_are_not_moderated() {
        let mut bot = user(7, "helper", None);
        bot["bot"] = json!(true);
        for changes in [
            json!({"author": bot}),
            json!({"type": 7}),
            json!({"flags": 64}),
        ] {
            let message = message(changes.clone());
            assert!(is_conversation(&message), "{changes}");
            assert!(!is_moderatable(&message), "{changes}");
        }
    }

    #[test]
    fn system_webhook_voice_and_empty_messages_are_ignored() {
        let mut system = user(7, "discord", None);
        system["system"] = json!(true);
        for changes in [
            json!({"author": system}),
            json!({"webhook_id": "8"}),
            json!({"flags": 8192}),
            json!({"content": " \n "}),
        ] {
            let message = message(changes.clone());
            assert!(!is_conversation(&message), "{changes}");
            assert!(!is_moderatable(&message), "{changes}");
        }
    }
}
