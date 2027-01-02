#![recursion_limit = "256"]
//! End-to-end tests: the real bot, started with `client::run`, against a fake Discord, a fake gateway,
//! a fake model and a real PostgreSQL. Every assertion is on the REST calls the bot made and the rows
//! it wrote. Nothing here reaches a real service.
//!
//! Each test starts its own database container, so they need Docker: run them with
//! `cargo test --test e2e -- --include-ignored`.

mod support;

use std::time::{Duration, Instant};

use anyhow::Result;
use chrono::{DateTime, TimeDelta, Utc};
use modcord::model::{Action, ActionType, Exempt};
use serde_json::{Value, json};
use uuid::Uuid;
use wiremock::matchers::{body_string_contains, method, path_regex};
use wiremock::{Mock, ResponseTemplate};

use support::discord::{
    self, ALICE, AUDIT, BOB, BOT, CHARLIE, DM, GENERAL, GUILD, MANAGE_GUILD, MODERATOR,
};

const ADMINISTRATOR: u64 = 0x8;
use support::{Call, Harness, Stored, decision, eventually, model_reply, set_up_preferences};

fn alice() -> Value {
    discord::user(ALICE, "Alice", false)
}

fn bob() -> Value {
    discord::user(BOB, "Bob", false)
}

fn charlie() -> Value {
    discord::user(CHARLIE, "Charlie", false)
}

/// `METHOD /path` for each call, which is how the tests state the exact sequence.
fn lines(calls: &[Call]) -> Vec<String> {
    calls.iter().map(Call::line).collect()
}

/// The DM and audit-log calls every notice makes, with `middle` between them when the action has one.
fn notice(middle: &[String]) -> Vec<String> {
    let mut expected = vec![
        "POST /api/v10/users/@me/channels".to_owned(),
        format!("POST /api/v10/channels/{DM}/messages"),
    ];
    expected.extend(middle.iter().cloned());
    expected.push(format!("POST /api/v10/channels/{AUDIT}/messages"));
    expected
}

fn guild_action(kind: &str, user: u64, reason: &str, timeout_secs: i64, ban_secs: i64) -> Stored {
    Stored {
        kind: kind.to_owned(),
        user: user as i64,
        reason: reason.to_owned(),
        timeout_secs,
        ban_secs,
    }
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn a_message_that_breaks_the_rules_gets_a_warning() -> Result<()> {
    let harness = Harness::start().await?;
    harness.save_preferences(&set_up_preferences(true)).await?;
    harness
        .model_answers(model_reply(json!([decision(ALICE, "warn", "spam")])), None)
        .await;

    let mark = harness.mark().await;
    harness.say(3_001, GENERAL, &alice(), "buy my coins");
    let calls = harness.settled_mutations(mark, 3).await?;

    assert_eq!(lines(&calls), notice(&[]));
    assert_eq!(
        harness.stored_actions(GUILD).await?,
        [guild_action("WARN", ALICE, "spam", 0, 0)]
    );
    assert!(harness.stored_deletions(GUILD).await?.is_empty());
    harness.shutdown().await
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn delete_removes_exactly_the_message_the_model_names() -> Result<()> {
    let harness = Harness::start().await?;
    harness.save_preferences(&set_up_preferences(true)).await?;
    let reply = json!([{
        "user_id": ALICE.to_string(),
        "reason": "spam",
        "action": "delete",
        "channels": [{"channel_id": GENERAL.to_string(), "message_ids_to_delete": ["3001"]}],
        "timeout_duration": 0,
        "ban_duration": 0,
    }]);
    harness.model_answers(model_reply(reply), None).await;

    let mark = harness.mark().await;
    harness.say(3_001, GENERAL, &alice(), "spam one");
    harness.say(3_002, GENERAL, &alice(), "a message that stays");
    let calls = harness.settled_mutations(mark, 4).await?;

    let removal = format!("DELETE /api/v10/channels/{GENERAL}/messages/3001");
    assert_eq!(lines(&calls), notice(&[removal]));
    assert_eq!(
        harness.stored_deletions(GUILD).await?,
        [(GENERAL as i64, 3_001)]
    );
    assert_eq!(
        harness.stored_actions(GUILD).await?,
        [guild_action("DELETE", ALICE, "spam", 0, 0)]
    );
    harness.shutdown().await
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn gifs_reach_the_model_as_videos_even_when_the_embed_comes_late() -> Result<()> {
    const LINK: &str = "https://tenor.com/view/wave-1";
    const VIDEO: &str = "https://media.tenor.example/wave.mp4";
    const UPLOAD: &str = "https://cdn.example/attachments/party.gif";

    let harness = Harness::start_with_history(10).await?;
    harness.save_preferences(&set_up_preferences(true)).await?;
    harness
        .model_answers(model_reply(json!([decision(ALICE, "null", "")])), None)
        .await;

    let sent = Utc::now();
    let mut upload = discord::message(3_002, GENERAL, &alice(), "", sent);
    upload["attachments"] = json!([{
        "id": "7001", "filename": "party.gif", "size": 1, "width": 10, "height": 10,
        "url": UPLOAD, "proxy_url": UPLOAD,
    }]);
    // The history has the embed that the gateway's copy of the link did not have yet.
    let mut unfurled = discord::message(3_001, GENERAL, &alice(), LINK, sent);
    unfurled["embeds"] = json!([{"type": "gifv", "url": LINK, "video": {"url": VIDEO}}]);
    Mock::given(method("GET"))
        .and(path_regex(format!(
            "^/api/v10/channels/{GENERAL}/messages$"
        )))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([upload, unfurled])))
        .with_priority(1)
        .mount(&harness.discord)
        .await;

    harness.say(3_001, GENERAL, &alice(), LINK);
    harness.gateway.dispatch("MESSAGE_CREATE", upload.clone());
    eventually("the model is asked", || async {
        (harness.model_calls().await > 0).then_some(())
    })
    .await;

    let request: Value = serde_json::from_str(&harness.model_inputs().await[0])?;
    let parts = request["messages"][1]["content"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("the request has no content parts"))?;
    let video = |url: &str| json!({"type": "video_url", "video_url": {"url": url}});
    let label = |text: &str| json!({"type": "text", "text": text});
    // The two arrive as separate events, so either may be queued first.
    assert_eq!(parts.len(), 6, "{parts:?}");
    for pair in [
        [label("Video 3001-1:"), video(VIDEO)],
        [label("Video 7001:"), video(UPLOAD)],
    ] {
        assert!(parts[2..].chunks(2).any(|sent| sent == pair), "{parts:?}");
    }
    harness.shutdown().await
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn a_video_the_provider_refuses_does_not_cost_the_batch() -> Result<()> {
    const UPLOAD: &str = "https://cdn.example/attachments/clip.mp4";

    let harness = Harness::start().await?;
    harness.save_preferences(&set_up_preferences(true)).await?;
    // Mounted first, so it wins over the answer below.
    Mock::given(body_string_contains("video_url"))
        .respond_with(ResponseTemplate::new(415))
        .mount(&harness.llm)
        .await;
    harness
        .model_answers(model_reply(json!([decision(ALICE, "warn", "spam")])), None)
        .await;

    let mut upload = discord::message(3_001, GENERAL, &alice(), "buy my coins", Utc::now());
    upload["attachments"] = json!([{
        "id": "7001", "filename": "clip.mp4", "size": 1, "width": 10, "height": 10,
        "url": UPLOAD, "proxy_url": UPLOAD,
    }]);
    let mark = harness.mark().await;
    harness.gateway.dispatch("MESSAGE_CREATE", upload);
    let calls = harness.settled_mutations(mark, 3).await?;

    assert_eq!(lines(&calls), notice(&[]));
    assert_eq!(
        harness.stored_actions(GUILD).await?,
        [guild_action("WARN", ALICE, "spam", 0, 0)]
    );
    let inputs = harness.model_inputs().await;
    assert_eq!(inputs.len(), 2);
    assert!(inputs[0].contains("video_url") && !inputs[0].contains(r#"media_not_shown\":"#));
    assert!(!inputs[1].contains("video_url") && inputs[1].contains(r#"media_not_shown\":1"#));
    harness.shutdown().await
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn a_timeout_lasts_the_requested_time() -> Result<()> {
    let harness = Harness::start().await?;
    harness.save_preferences(&set_up_preferences(true)).await?;
    let reply = json!([{
        "user_id": ALICE.to_string(),
        "reason": "harassment",
        "action": "timeout",
        "channels": [],
        "timeout_duration": 600,
        "ban_duration": 0,
    }]);
    harness.model_answers(model_reply(reply), None).await;

    let before = Utc::now();
    let mark = harness.mark().await;
    harness.say(3_001, GENERAL, &alice(), "you are awful");
    let calls = harness.settled_mutations(mark, 4).await?;
    let after = Utc::now();

    let member = format!("PATCH /api/v10/guilds/{GUILD}/members/{ALICE}");
    assert_eq!(lines(&calls), notice(&[member]));
    let until = calls[2].body["communication_disabled_until"]
        .as_str()
        .and_then(|text| DateTime::parse_from_rfc3339(text).ok())
        .expect("the timeout carries an expiry time")
        .with_timezone(&Utc);
    let slack = TimeDelta::seconds(5);
    assert!(
        until >= before + TimeDelta::seconds(600) - slack,
        "expires too early: {until}"
    );
    assert!(
        until <= after + TimeDelta::seconds(600) + slack,
        "expires too late: {until}"
    );
    assert_eq!(
        harness.stored_actions(GUILD).await?,
        [guild_action("TIMEOUT", ALICE, "harassment", 600, 0)]
    );
    harness.shutdown().await
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn a_ban_is_recorded_and_then_applied() -> Result<()> {
    let harness = Harness::start().await?;
    harness.save_preferences(&set_up_preferences(true)).await?;
    harness
        .model_answers(model_reply(json!([decision(ALICE, "ban", "raid")])), None)
        .await;

    let mark = harness.mark().await;
    harness.say(3_001, GENERAL, &alice(), "join my raid");
    let calls = harness.settled_mutations(mark, 4).await?;

    let ban = format!("PUT /api/v10/guilds/{GUILD}/bans/{ALICE}");
    assert_eq!(lines(&calls), notice(&[ban]));
    assert_eq!(
        harness.stored_actions(GUILD).await?,
        [guild_action("BAN", ALICE, "raid", 0, 0)]
    );
    harness.shutdown().await
}

/// A ban is applied only after its record is written. The database is made to refuse the record, so
/// the ban must not be applied either.
#[tokio::test]
#[ignore = "needs Docker"]
async fn a_ban_that_cannot_be_recorded_is_not_applied() -> Result<()> {
    let harness = Harness::start().await?;
    harness.save_preferences(&set_up_preferences(true)).await?;
    harness.refuse_action_records().await?;
    harness
        .model_answers(model_reply(json!([decision(ALICE, "ban", "raid")])), None)
        .await;

    let mark = harness.mark().await;
    harness.say(3_001, GENERAL, &alice(), "join my raid");
    eventually("the model to be asked about the message", || async {
        (harness.model_calls().await >= 1).then_some(())
    })
    .await;
    tokio::time::sleep(Duration::from_millis(400)).await;

    assert!(
        harness.mutations_since(mark).await.is_empty(),
        "nothing may be done to Alice"
    );
    assert!(harness.stored_actions(GUILD).await?.is_empty());
    harness.shutdown().await
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn a_server_with_ai_disabled_makes_no_model_call() -> Result<()> {
    let harness = Harness::start().await?;
    harness.save_preferences(&set_up_preferences(false)).await?;
    harness
        .model_answers(model_reply(json!([decision(ALICE, "warn", "spam")])), None)
        .await;

    let mark = harness.mark().await;
    harness.say(3_001, GENERAL, &alice(), "buy my coins");
    // The queue window is half a second, so this is several windows of waiting.
    tokio::time::sleep(Duration::from_secs(3)).await;

    assert_eq!(harness.model_calls().await, 0);
    assert!(harness.mutations_since(mark).await.is_empty());
    assert!(harness.stored_actions(GUILD).await?.is_empty());
    harness.shutdown().await
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn an_excluded_user_is_never_shown_to_the_model() -> Result<()> {
    let harness = Harness::start().await?;
    harness.save_preferences(&set_up_preferences(true)).await?;
    harness
        .app
        .add_exemption(GUILD.into(), Exempt::User(CHARLIE.into()))
        .await?;
    harness
        .model_answers(
            model_reply(json!([decision(BOB, "warn", "rule breaking")])),
            None,
        )
        .await;

    harness.say(3_001, GENERAL, &charlie(), "excluded words");
    harness.say(3_002, GENERAL, &bob(), "rule breaking");
    eventually("the model to be asked", || async {
        (harness.model_calls().await >= 1).then_some(())
    })
    .await;

    let inputs = harness.model_inputs().await;
    assert_eq!(inputs.len(), 1);
    assert!(
        inputs[0].contains("rule breaking"),
        "Bob's message is shown to the model"
    );
    assert!(
        !inputs[0].contains("excluded words"),
        "an excluded user's message is not shown"
    );
    // The model is called before the action is stored, so the store is waited for.
    let expected = guild_action("WARN", BOB, "rule breaking", 0, 0);
    let stored = eventually("the warning to be stored", || async {
        let stored = harness.stored_actions(GUILD).await.ok()?;
        (stored.len() == 1).then_some(stored)
    })
    .await;
    assert_eq!(stored, [expected]);
    harness.shutdown().await
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn a_model_failure_takes_no_action_and_the_bot_keeps_working() -> Result<()> {
    let harness = Harness::start().await?;
    harness.save_preferences(&set_up_preferences(true)).await?;
    harness
        .model_answers(
            ResponseTemplate::new(500).set_body_string("upstream broke"),
            Some(1),
        )
        .await;
    harness
        .model_answers(model_reply(json!([decision(ALICE, "warn", "spam")])), None)
        .await;

    let mark = harness.mark().await;
    harness.say(3_001, GENERAL, &alice(), "first message");
    eventually("the failing model call", || async {
        (harness.model_calls().await >= 1).then_some(())
    })
    .await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(
        harness.mutations_since(mark).await.is_empty(),
        "a failed run takes no action"
    );
    assert!(harness.stored_actions(GUILD).await?.is_empty());

    let mark = harness.mark().await;
    harness.say(3_002, GENERAL, &alice(), "second message");
    let calls = harness.settled_mutations(mark, 3).await?;
    assert_eq!(lines(&calls), notice(&[]));
    assert_eq!(harness.model_calls().await, 2);
    assert_eq!(
        harness.stored_actions(GUILD).await?,
        [guild_action("WARN", ALICE, "spam", 0, 0)]
    );
    harness.shutdown().await
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn an_outage_keeps_the_data_of_a_server() -> Result<()> {
    let harness = Harness::start().await?;
    harness.save_preferences(&set_up_preferences(true)).await?;
    harness.app.database.record_action(&stored_action()).await?;

    harness.gateway.dispatch(
        "GUILD_DELETE",
        json!({"id": GUILD.to_string(), "unavailable": true}),
    );
    // A slash command after the event, so that the bot has had the chance to handle it.
    answer_ping(&harness, 5_002).await?;

    assert_eq!(harness.stored_ai_enabled(GUILD).await?, Some(true));
    assert_eq!(harness.stored_actions(GUILD).await?.len(), 1);
    harness.shutdown().await
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn a_server_the_bot_left_has_its_data_purged() -> Result<()> {
    let harness = Harness::start().await?;
    harness.save_preferences(&set_up_preferences(true)).await?;
    harness.app.database.record_action(&stored_action()).await?;

    harness
        .gateway
        .dispatch("GUILD_DELETE", json!({"id": GUILD.to_string()}));
    eventually("the server's settings to be purged", || async {
        harness
            .stored_ai_enabled(GUILD)
            .await
            .ok()?
            .is_none()
            .then_some(())
    })
    .await;
    assert!(harness.stored_actions(GUILD).await?.is_empty());
    harness.shutdown().await
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn the_status_ping_command_is_answered() -> Result<()> {
    let harness = Harness::start().await?;
    let calls = answer_ping(&harness, 5_001).await?;

    assert_eq!(
        lines(&calls),
        ["POST /api/v10/interactions/5001/token-5001/callback"]
    );
    assert_eq!(calls[0].body["type"], 4, "the reply is a channel message");
    let content = calls[0].body["data"]["content"]
        .as_str()
        .unwrap_or_default();
    assert!(
        content.contains("Pong! Gateway ping:"),
        "unexpected reply: {content}"
    );
    assert!(
        !content.contains("not measured"),
        "the latency was not measured: {content}"
    );
    harness.shutdown().await
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn the_preferences_ai_button_is_answered_and_toggles_the_setting() -> Result<()> {
    let harness = Harness::start().await?;
    harness.save_preferences(&set_up_preferences(true)).await?;
    let moderator = discord::member(MODERATOR, "Moderator", &[], MANAGE_GUILD);
    let panel = discord::message(
        7_001,
        GENERAL,
        &discord::user(BOT, "modcord-test", true),
        "panel",
        Utc::now(),
    );

    let mark = harness.mark().await;
    harness.interact(discord::button_press(
        6_001,
        &moderator,
        "pref_ai_toggle",
        &panel,
    ));
    let calls = harness.settled_mutations(mark, 2).await?;

    // The press is acknowledged first, then the panel is redrawn with the new state.
    let acknowledgement = "POST /api/v10/interactions/6001/token-6001/callback";
    let redraw = "PATCH /api/v10/webhooks/1011/token-6001/messages/@original";
    assert_eq!(lines(&calls), [acknowledgement, redraw]);
    assert_eq!(calls[0].body["type"], 6, "the press is a deferred update");
    assert_eq!(
        calls[1].body["components"][0]["components"][0]["label"],
        "AI Moderation: OFF"
    );
    assert_eq!(harness.stored_ai_enabled(GUILD).await?, Some(false));
    harness.shutdown().await
}

/// Sends `/status ping` and returns what the bot sent to Discord in response. It waits first for a
/// heartbeat to be acknowledged, so that the gateway latency in the reply is measured.
async fn answer_ping(harness: &Harness, interaction: u64) -> Result<Vec<Call>> {
    eventually("a heartbeat acknowledgement", || async {
        (harness.gateway.heartbeats_acknowledged() > 0).then_some(())
    })
    .await;
    let mark = harness.mark().await;
    harness.interact(discord::status_ping(
        interaction,
        &discord::member(ALICE, "Alice", &[], 0),
    ));
    harness.settled_mutations(mark, 1).await
}

fn stored_action() -> Action {
    Action {
        id: Uuid::new_v4(),
        created_at: Utc::now(),
        guild_id: GUILD.into(),
        user_id: ALICE.into(),
        moderator_id: BOB.into(),
        kind: ActionType::Warn,
        reason: "spam".to_owned(),
        timeout_secs: 0,
        ban_secs: 0,
        deletions: Vec::new(),
    }
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn shutdown_does_not_wait_for_a_model_call_to_answer() -> Result<()> {
    let harness = Harness::start().await?;
    harness.save_preferences(&set_up_preferences(true)).await?;
    harness
        .model_answers(
            model_reply(json!([decision(ALICE, "ban", "raid")])).set_delay(Duration::from_secs(60)),
            None,
        )
        .await;

    harness.say(3_001, GENERAL, &alice(), "join my raid");
    eventually("the model to be asked", || async {
        (harness.model_calls().await >= 1).then_some(())
    })
    .await;

    let stopping = Instant::now();
    harness.shutdown().await?;
    assert!(
        stopping.elapsed() < Duration::from_secs(5),
        "shutdown waited {:?} for the model",
        stopping.elapsed()
    );
    Ok(())
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn a_test_run_makes_no_changes_beyond_the_command_registration() -> Result<()> {
    let harness = Harness::start_with(true).await?;
    harness.save_preferences(&set_up_preferences(true)).await?;
    harness
        .model_answers(model_reply(json!([decision(ALICE, "ban", "raid")])), None)
        .await;

    let mark = harness.mark().await;
    harness.say(3_001, GENERAL, &alice(), "join my raid");
    // Well past the queue window, in which a normal run would have asked the model.
    tokio::time::sleep(Duration::from_millis(1_500)).await;

    assert_eq!(
        harness.model_calls().await,
        0,
        "a test run does not moderate"
    );
    assert!(harness.mutations_since(mark).await.is_empty());
    assert!(harness.stored_actions(GUILD).await?.is_empty());
    harness.shutdown().await
}

/// Waits until the bot has sent a message containing `text` since `mark`, and returns the calls so far.
async fn replied_with(harness: &Harness, mark: usize, text: &str) -> Vec<Call> {
    eventually(&format!("a reply containing {text:?}"), || async {
        let calls = harness.mutations_since(mark).await;
        calls
            .iter()
            .any(|call| {
                call.body["content"]
                    .as_str()
                    .is_some_and(|content| content.contains(text))
            })
            .then_some(calls)
    })
    .await
}

fn banned_alice() -> Action {
    Action {
        kind: ActionType::Ban,
        ban_secs: 0,
        ..stored_action()
    }
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn accepting_and_rejecting_at_once_leaves_one_outcome() -> Result<()> {
    let harness = Harness::start().await?;
    harness.save_preferences(&set_up_preferences(true)).await?;
    let action = banned_alice();
    harness.app.database.record_action(&action).await?;
    let appeal = harness
        .app
        .database
        .create_appeal(GUILD.into(), ALICE.into(), action.id, "it was a mistake")
        .await?
        .expect("the appeal is stored");

    let admin = discord::member(MODERATOR, "Moderator", &[], ADMINISTRATOR);
    let panel = discord::message(
        7_001,
        AUDIT,
        &discord::user(BOT, "modcord-test", true),
        "appeal",
        Utc::now(),
    );
    let mark = harness.mark().await;
    harness.interact(discord::button_press(
        6_001,
        &admin,
        &format!("appeal:accept:{appeal}"),
        &panel,
    ));
    harness.interact(discord::button_press(
        6_002,
        &admin,
        &format!("appeal:reject:{appeal}"),
        &panel,
    ));

    // Each press ends with a follow-up message, and the one that won sends its follow-up last.
    let calls = eventually("both presses to be answered", || async {
        let calls = harness.mutations_since(mark).await;
        (follow_ups(&calls).len() >= 2).then_some(calls)
    })
    .await;
    let replies = follow_ups(&calls);
    let accepted = harness.app.database.action_reversed(action.id).await?;

    assert_eq!(
        replies
            .iter()
            .filter(|text| text.contains("already been resolved"))
            .count(),
        1,
        "exactly one press loses: {replies:?}"
    );
    assert_eq!(
        accepted,
        replies.iter().any(|text| text.contains("Appeal accepted.")),
        "the reversal is recorded exactly when the appeal was accepted: {replies:?}"
    );
    let unbans = calls
        .iter()
        .filter(|call| {
            call.method == "DELETE" && call.path == format!("/api/v10/guilds/{GUILD}/bans/{ALICE}")
        })
        .count();
    assert_eq!(unbans, usize::from(accepted));
    assert!(
        harness
            .app
            .database
            .open_appeals(GUILD.into())
            .await?
            .is_empty()
    );
    harness.shutdown().await
}

/// The texts of the follow-up messages the bot posted, in order.
fn follow_ups(calls: &[Call]) -> Vec<String> {
    calls
        .iter()
        .filter(|call| call.method == "POST" && call.path.starts_with("/api/v10/webhooks/"))
        .filter_map(|call| call.body["content"].as_str().map(str::to_owned))
        .collect()
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn an_appeal_on_a_reversed_action_is_refused() -> Result<()> {
    let harness = Harness::start().await?;
    harness.save_preferences(&set_up_preferences(true)).await?;
    let action = banned_alice();
    harness.app.database.record_action(&action).await?;
    harness
        .app
        .database
        .record_reversal(action.id, "rolled back")
        .await?;

    let mark = harness.mark().await;
    harness.interact(discord::appeal_form(
        6_001,
        &discord::member(ALICE, "Alice", &[], 0),
        &format!("appeal:submit:{}", action.id),
        "please",
    ));
    replied_with(&harness, mark, "already reversed").await;

    assert!(
        harness
            .app
            .database
            .open_appeals(GUILD.into())
            .await?
            .is_empty()
    );
    harness.shutdown().await
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn an_admin_can_close_an_open_appeal_whose_action_was_reversed() -> Result<()> {
    let harness = Harness::start().await?;
    harness.save_preferences(&set_up_preferences(true)).await?;
    let action = banned_alice();
    harness.app.database.record_action(&action).await?;
    let appeal = harness
        .app
        .database
        .create_appeal(GUILD.into(), ALICE.into(), action.id, "please")
        .await?
        .expect("the appeal is stored");
    // An appeal left open by an earlier release, whose action was reversed without closing it.
    sqlx::query(
        "INSERT INTO guild_moderation_action_reversals (action_id, reason) VALUES ($1, 'old')",
    )
    .bind(action.id)
    .execute(&mut harness.connection().await?)
    .await?;

    let admin = discord::member(MODERATOR, "Moderator", &[], ADMINISTRATOR);
    let panel = discord::message(
        7_001,
        AUDIT,
        &discord::user(BOT, "modcord-test", true),
        "appeal",
        Utc::now(),
    );
    let mark = harness.mark().await;
    harness.interact(discord::button_press(
        6_001,
        &admin,
        &format!("appeal:reject:{appeal}"),
        &panel,
    ));
    replied_with(&harness, mark, "Appeal rejected.").await;

    assert!(
        harness
            .app
            .database
            .open_appeals(GUILD.into())
            .await?
            .is_empty()
    );
    harness.shutdown().await
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn a_purge_whose_replacement_cannot_be_created_deletes_nothing() -> Result<()> {
    // The fake Discord has no route for creating a channel, so the replacement is refused.
    let harness = Harness::start().await?;
    let admin = discord::member(MODERATOR, "Moderator", &[], MANAGE_GUILD);

    let mark = harness.mark().await;
    harness.interact(discord::debug_purge(6_001, &admin, GENERAL));
    let calls = replied_with(&harness, mark, "Nothing was deleted").await;

    let created = format!("POST /api/v10/guilds/{GUILD}/channels");
    assert!(
        lines(&calls).contains(&created),
        "the replacement was tried first: {:?}",
        lines(&calls)
    );
    assert!(
        calls
            .iter()
            .all(|call| !(call.method == "DELETE" && call.path.starts_with("/api/v10/channels/"))),
        "the channel must not be deleted: {:?}",
        lines(&calls)
    );
    harness.shutdown().await
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn a_test_run_refuses_a_mutating_command_without_any_discord_call() -> Result<()> {
    // `--runtest` only registers the commands. A purge that reached its handler would create a
    // replacement channel first, so any call made here is the bug.
    let harness = Harness::start_with(true).await?;
    let admin = discord::member(MODERATOR, "Moderator", &[], MANAGE_GUILD);

    let mark = harness.mark().await;
    harness.interact(discord::debug_purge(6_001, &admin, GENERAL));
    tokio::time::sleep(Duration::from_secs(1)).await;

    let calls = harness.mutations_since(mark).await;
    assert!(
        calls.is_empty(),
        "a test run made calls: {:?}",
        lines(&calls)
    );
    harness.shutdown().await
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn accepting_an_appeal_for_a_ban_already_lifted_by_hand_succeeds() -> Result<()> {
    let harness = Harness::start().await?;
    harness.save_preferences(&set_up_preferences(true)).await?;
    // Discord answers "Unknown Ban" when the ban is already gone, as it is after a manual unban.
    // This mock outranks the generic one from the harness.
    Mock::given(method("DELETE"))
        .and(path_regex(r"^/api/v10/guilds/\d+/bans/\d+$"))
        .respond_with(
            ResponseTemplate::new(404)
                .set_body_json(json!({"code": 10026, "message": "Unknown Ban"})),
        )
        .with_priority(1)
        .mount(&harness.discord)
        .await;

    let action = banned_alice();
    harness.app.database.record_action(&action).await?;
    let appeal = harness
        .app
        .database
        .create_appeal(GUILD.into(), ALICE.into(), action.id, "it was a mistake")
        .await?
        .expect("the appeal is stored");

    let admin = discord::member(MODERATOR, "Moderator", &[], ADMINISTRATOR);
    let panel = discord::message(
        7_001,
        AUDIT,
        &discord::user(BOT, "modcord-test", true),
        "appeal",
        Utc::now(),
    );
    let mark = harness.mark().await;
    harness.interact(discord::button_press(
        6_001,
        &admin,
        &format!("appeal:accept:{appeal}"),
        &panel,
    ));
    replied_with(&harness, mark, "Appeal accepted.").await;

    assert!(harness.app.database.action_reversed(action.id).await?);
    assert!(
        harness
            .app
            .database
            .open_appeals(GUILD.into())
            .await?
            .is_empty()
    );
    harness.shutdown().await
}
