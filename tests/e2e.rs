#![recursion_limit = "256"]
//! End-to-end tests: the real bot, started with `client::run`, against a fake Discord, a fake gateway,
//! a fake model and a real PostgreSQL. Every assertion is on the REST calls the bot made and the rows
//! it wrote. Nothing here reaches a real service.
//!
//! Each test starts its own database container, so they need Docker: run them with
//! `cargo test --test e2e -- --include-ignored`.

mod support;

use std::time::Duration;

use anyhow::Result;
use chrono::{DateTime, TimeDelta, Utc};
use modcord::model::{Action, ActionType, Exempt};
use serde_json::{Value, json};
use uuid::Uuid;
use wiremock::ResponseTemplate;

use support::discord::{
    self, ALICE, AUDIT, BOB, BOT, CHARLIE, DM, GENERAL, GUILD, MANAGE_GUILD, MODERATOR,
};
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
    let stored = harness.stored_actions(GUILD).await?;
    assert_eq!(stored, [guild_action("WARN", BOB, "rule breaking", 0, 0)]);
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
    harness.app.db.record_action(&stored_action()).await?;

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
    harness.app.db.record_action(&stored_action()).await?;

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
