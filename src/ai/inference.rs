//! The one call to the model, over the Chat Completions API, which most providers implement. It is
//! used rather than the Responses API because some providers take video only here.

use std::sync::{Mutex, MutexGuard, PoisonError};

use anyhow::{Context, Result, anyhow, bail, ensure};
use async_openai::Client;
use async_openai::config::OpenAIConfig;
use async_openai::error::OpenAIError;
use async_openai::middleware::HttpRequestFactory;
use chrono::{DateTime, Utc};
use reqwest::StatusCode;
use reqwest::header::HeaderValue;
use serde_json::{Value, json};

use super::input::{MediaCount, Part};
use crate::config::AiConfig;

const SCHEMA_NAME: &str = "dynamic_output_schema";
/// How much of a provider's own words goes into an error message.
const EXCERPT_CHARS: usize = 300;

/// The provider answered with a failure status.
#[derive(Debug, thiserror::Error)]
#[error("the provider answered {status}: {excerpt}")]
struct StatusError {
    status: StatusCode,
    excerpt: String,
}

/// What a failed request says about asking again with less media.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Failure {
    /// A bad key or a rate limit: less media cannot help.
    Final,
    /// Every further wait may be as long, so only one more attempt is worth it.
    TimedOut,
    /// Possibly one of the files. A 403 or 404 belongs here: a provider that cannot download a link
    /// may pass such a status on.
    MaybeMedia,
}

impl Failure {
    pub fn of(error: &anyhow::Error) -> Self {
        for cause in error.chain() {
            if let Some(StatusError { status, .. }) = cause.downcast_ref() {
                return match *status {
                    StatusCode::UNAUTHORIZED | StatusCode::TOO_MANY_REQUESTS => Self::Final,
                    StatusCode::REQUEST_TIMEOUT | StatusCode::GATEWAY_TIMEOUT => Self::TimedOut,
                    _ => Self::MaybeMedia,
                };
            }
            if cause
                .downcast_ref::<reqwest::Error>()
                .is_some_and(reqwest::Error::is_timeout)
            {
                return Self::TimedOut;
            }
        }
        Self::MaybeMedia
    }
}

pub struct Llm {
    client: Client<OpenAIConfig>,
    model: String,
    reasoning_effort: Option<String>,
    media_limits: MediaCount,
    outcomes: Mutex<Outcomes>,
}

#[derive(Default)]
struct Outcomes {
    last_success: Option<DateTime<Utc>>,
    last_failure: Option<DateTime<Utc>>,
}

impl Llm {
    pub fn new(config: &AiConfig, api_key: &str) -> Result<Self> {
        // The SDK panics on a key that cannot be put in a header.
        HeaderValue::from_str(api_key)
            .context("OPENAI_API_KEY contains characters that cannot be sent, such as a newline")?;
        let http = reqwest::Client::builder()
            .user_agent(concat!("modcord/", env!("CARGO_PKG_VERSION")))
            .timeout(config.request_timeout)
            .build()
            .context("could not set up the HTTP client for the model")?;
        let endpoint = OpenAIConfig::new()
            .with_api_base(&config.base_url)
            .with_api_key(api_key)
            // Left alone, the SDK takes these from the environment and sends them to whichever
            // provider is configured.
            .with_org_id("")
            .with_project_id("");
        // The SDK's default service retries; this one does not.
        let transport = tower::service_fn({
            let http = http.clone();
            move |request| send(http.clone(), request)
        });
        Ok(Self {
            client: Client::build(http, endpoint).with_http_service(transport),
            model: config.model_name.clone(),
            reasoning_effort: config.reasoning_effort.clone(),
            media_limits: MediaCount {
                images: config.max_images,
                videos: config.max_videos,
            },
            outcomes: Mutex::default(),
        })
    }

    /// The most media one request may carry.
    pub(super) fn media_limits(&self) -> MediaCount {
        self.media_limits
    }

    pub fn last_success(&self) -> Option<DateTime<Utc>> {
        self.outcomes().last_success
    }

    pub fn last_failure(&self) -> Option<DateTime<Utc>> {
        self.outcomes().last_failure
    }

    fn outcomes(&self) -> MutexGuard<'_, Outcomes> {
        self.outcomes.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The text of the model's reply to `content`, constrained to `schema`. One request, never
    /// repeated as it was, so nothing is paid for twice. [`super::decide`] only asks again with less
    /// media.
    pub(super) async fn generate(
        &self,
        instructions: &str,
        content: Vec<Part>,
        schema: Value,
    ) -> Result<String> {
        let reply = self.request(instructions, content, schema).await;
        let mut outcomes = self.outcomes();
        match reply {
            Ok(_) => outcomes.last_success = Some(Utc::now()),
            Err(_) => outcomes.last_failure = Some(Utc::now()),
        }
        reply
    }

    async fn request(
        &self,
        instructions: &str,
        content: Vec<Part>,
        schema: Value,
    ) -> Result<String> {
        let mut body = json!({
            "model": self.model,
            "store": false,
            "messages": [
                {"role": "system", "content": instructions},
                {"role": "user", "content": content},
            ],
            "response_format": {
                "type": "json_schema",
                "json_schema": {"name": SCHEMA_NAME, "strict": true, "schema": schema},
            },
        });
        // A free-form string: providers accept efforts the SDK's enum has no name for.
        if let Some(effort) = &self.reasoning_effort {
            body["reasoning_effort"] = json!(effort);
        }
        // Read as plain JSON: compatible providers leave out fields the SDK's type requires.
        let reply: Value = match self.client.chat().create_byot(body).await {
            Ok(reply) => reply,
            // The SDK's message quotes the whole body, which may be a long page of text.
            Err(OpenAIError::JSONDeserialize(error, body)) => {
                bail!(
                    "the model's reply is not JSON ({error}): {}",
                    excerpt(&body)
                )
            }
            Err(error) => {
                // The SDK's wrapper hides the status from `anyhow`, so it is taken out first.
                let error = match error {
                    OpenAIError::Boxed(inner) => match inner.downcast::<StatusError>() {
                        Ok(status) => anyhow::Error::new(*status),
                        Err(other) => anyhow!(other),
                    },
                    other => anyhow::Error::new(other),
                };
                return Err(error.context("the request to the model failed"));
            }
        };
        reply_text(&reply)
    }
}

/// Sends a request, once. Failure statuses become errors here because the SDK loses the status when
/// a provider's error body is not shaped like OpenAI's, and logs such a body in full.
async fn send(
    http: reqwest::Client,
    request: HttpRequestFactory,
) -> Result<reqwest::Response, OpenAIError> {
    let response = http.execute(request.build().await?).await?;
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    let body = response
        .text()
        .await
        .unwrap_or_else(|error| format!("(the body could not be read: {error})"));
    Err(OpenAIError::Boxed(Box::new(StatusError {
        status,
        excerpt: excerpt(&body).to_owned(),
    })))
}

fn excerpt(text: &str) -> &str {
    text.char_indices()
        .nth(EXCERPT_CHARS)
        .map_or(text, |(end, _)| &text[..end])
}

/// The text of a Chat Completions reply. Only the fields that carry meaning are looked at, so any
/// reasoning the provider adds is ignored.
fn reply_text(reply: &Value) -> Result<String> {
    if let Some(error) = reply.get("error").filter(|error| !error.is_null()) {
        let message = error
            .get("message")
            .and_then(Value::as_str)
            .map_or_else(|| error.to_string(), str::to_owned);
        bail!("the model returned an error: {}", excerpt(&message));
    }
    let choice = reply
        .get("choices")
        .and_then(|choices| choices.get(0))
        .context("the model returned no choices")?;
    let message = &choice["message"];
    if let Some(refusal) = message["refusal"].as_str().filter(|text| !text.is_empty()) {
        bail!("the model refused the request: {}", excerpt(refusal));
    }
    match choice["finish_reason"].as_str() {
        Some("length") => bail!("the model's reply is incomplete: it hit the length limit"),
        Some("content_filter") => {
            bail!("the model's reply was stopped by the provider's content filter")
        }
        _ => {}
    }

    let text = match &message["content"] {
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter(|part| part["type"] == "text")
            .filter_map(|part| part["text"].as_str())
            .collect(),
        _ => String::new(),
    };
    ensure!(!text.trim().is_empty(), "the model returned no text");
    Ok(text)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;

    async fn provider(response: ResponseTemplate) -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(response)
            .mount(&server)
            .await;
        server
    }

    async fn replying(reply: Value) -> MockServer {
        provider(ResponseTemplate::new(200).set_body_json(reply)).await
    }

    fn config(server: &MockServer) -> AiConfig {
        AiConfig {
            base_url: format!("{}/v1", server.uri()),
            model_name: "some/model".into(),
            request_timeout: Duration::from_secs(5),
            reasoning_effort: Some("xhigh-provider-only".into()),
            max_images: 16,
            max_videos: 4,
        }
    }

    fn content() -> Vec<Part> {
        vec![Part::Text { text: "hi".into() }]
    }

    fn schema() -> Value {
        json!({"type": "object", "properties": {"user_id": {}, "reason": {}, "action": {}}})
    }

    async fn generate(llm: &Llm) -> Result<String> {
        llm.generate("be fair", content(), schema()).await
    }

    fn choice(message: Value, finish_reason: &str) -> Value {
        json!({"index": 0, "message": message, "finish_reason": finish_reason})
    }

    fn answer(content: Value) -> Value {
        json!({"role": "assistant", "content": content, "refusal": null})
    }

    fn completed(content: Value) -> Value {
        json!({
            "id": "chatcmpl_1", "object": "chat.completion", "created": 1, "model": "some/model",
            "choices": [choice(answer(content), "stop")],
        })
    }

    async fn sent(server: &MockServer) -> Vec<wiremock::Request> {
        server.received_requests().await.unwrap()
    }

    #[tokio::test]
    async fn sends_exactly_one_chat_completions_request() {
        let server = replying(completed(json!("{}"))).await;
        let llm = Llm::new(&config(&server), "sk-test").unwrap();
        assert_eq!(generate(&llm).await.unwrap(), "{}");

        let requests = sent(&server).await;
        assert_eq!(requests.len(), 1);
        let request = &requests[0];
        assert_eq!(request.url.path(), "/v1/chat/completions");
        assert_eq!(request.headers["authorization"], "Bearer sk-test");
        assert_eq!(request.headers["content-type"], "application/json");
        assert_eq!(
            request.headers["user-agent"],
            concat!("modcord/", env!("CARGO_PKG_VERSION"))
        );
        for absent in ["openai-organization", "openai-project"] {
            assert!(!request.headers.contains_key(absent), "{absent}");
        }

        let body: Value = serde_json::from_slice(&request.body).unwrap();
        assert_eq!(
            body,
            json!({
                "model": "some/model",
                "store": false,
                "messages": [
                    {"role": "system", "content": "be fair"},
                    {"role": "user", "content": [{"type": "text", "text": "hi"}]},
                ],
                "response_format": {"type": "json_schema", "json_schema": {
                    "name": "dynamic_output_schema",
                    "strict": true,
                    "schema": schema(),
                }},
                "reasoning_effort": "xhigh-provider-only",
            })
        );
        // The model writes its answer in the schema's order, so that order has to survive.
        assert_eq!(
            body["response_format"]["json_schema"]["schema"].to_string(),
            r#"{"type":"object","properties":{"user_id":{},"reason":{},"action":{}}}"#
        );
        assert!(llm.last_success().is_some() && llm.last_failure().is_none());
    }

    #[tokio::test]
    async fn reasoning_is_left_out_when_not_configured() {
        let server = replying(completed(json!("{}"))).await;
        let mut config = config(&server);
        config.reasoning_effort = None;
        generate(&Llm::new(&config, "sk-test").unwrap())
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&sent(&server).await[0].body).unwrap();
        assert!(body.get("reasoning_effort").is_none());
    }

    #[tokio::test]
    async fn only_the_answer_is_read_even_from_a_sparse_reply() {
        // No id, model, role or finish reason, and reasoning beside the answer.
        let server = replying(json!({"choices": [{"message": {
            "reasoning_content": "hmm",
            "reasoning": "hmm",
            "content": "{\"users\":[]}",
        }}]}))
        .await;
        let llm = Llm::new(&config(&server), "sk-test").unwrap();
        assert_eq!(generate(&llm).await.unwrap(), "{\"users\":[]}");
    }

    #[tokio::test]
    async fn content_in_text_parts_is_joined() {
        let server = replying(completed(json!([
            {"type": "thinking", "thinking": "hmm", "text": "hmm"},
            {"type": "text", "text": "{\"users\""},
            {"type": "text", "text": ":[]}"},
        ])))
        .await;
        let llm = Llm::new(&config(&server), "sk-test").unwrap();
        assert_eq!(generate(&llm).await.unwrap(), "{\"users\":[]}");
    }

    /// The error from a reply that must not be acted on, after checking that it was sent only once.
    async fn failure(response: ResponseTemplate) -> String {
        let server = provider(response).await;
        let llm = Llm::new(&config(&server), "sk-test").unwrap();
        let error = generate(&llm).await.unwrap_err();
        assert_eq!(sent(&server).await.len(), 1, "retried after {error:#}");
        assert!(llm.last_failure().is_some() && llm.last_success().is_none());
        format!("{error:#}")
    }

    #[tokio::test]
    async fn unusable_replies_are_errors() {
        let choices = json!([choice(answer(json!("{}")), "stop")]);
        let refusing = json!({"content": "{}", "refusal": "I will not"});
        for (reply, expected) in [
            (
                json!({"error": {"code": "server_error", "message": "boom"}, "choices": choices}),
                "boom",
            ),
            (
                json!({"error": "quota used up", "choices": choices}),
                "quota used up",
            ),
            (
                json!({"choices": [choice(answer(json!("{}")), "length")]}),
                "incomplete",
            ),
            (
                json!({"choices": [choice(answer(json!("{}")), "content_filter")]}),
                "content filter",
            ),
            (
                json!({"choices": [choice(refusing, "stop")]}),
                "refused the request: I will not",
            ),
            (json!({"choices": []}), "no choices"),
            (json!({"choices": null}), "no choices"),
            (json!({}), "no choices"),
            (json!([]), "no choices"),
            (completed(json!(null)), "no text"),
            (completed(json!("")), "no text"),
            (completed(json!(" \n")), "no text"),
            (completed(json!([])), "no text"),
            (json!({"choices": [{}]}), "no text"),
        ] {
            let error = failure(ResponseTemplate::new(200).set_body_json(reply.clone())).await;
            assert!(error.contains(expected), "{reply}: {error}");
        }
    }

    #[tokio::test]
    async fn a_reply_that_is_not_json_is_an_error() {
        let error = failure(ResponseTemplate::new(200).set_body_string("<html>")).await;
        assert!(error.contains("not JSON"), "{error}");
    }

    #[tokio::test]
    async fn a_reply_that_is_not_json_does_not_quote_it_in_full() {
        let body = format!("<html>{}", "a person's words ".repeat(100));
        let error = failure(ResponseTemplate::new(200).set_body_string(body)).await;
        assert!(error.contains("<html>"), "{error}");
        assert!(!error.contains(&"a person's words ".repeat(100)), "{error}");
    }

    #[tokio::test]
    async fn failure_statuses_are_reported_and_not_retried() {
        let openai_shaped = json!({"error": {"message": "slow down", "type": "rate_limit"}});
        for (status, body) in [
            (401, json!({"detail": "bad key"}).to_string()),
            (429, openai_shaped.to_string()),
            (500, "upstream exploded".to_owned()),
            (503, String::new()),
        ] {
            let response = ResponseTemplate::new(status).set_body_string(body.clone());
            let error = failure(response).await;
            assert!(error.contains(&status.to_string()), "{error}");
            assert!(error.contains(&body), "{error}");
        }
    }

    #[tokio::test]
    async fn statuses_say_whether_less_media_can_help() {
        for (status, expected) in [
            (401, Failure::Final),
            (404, Failure::MaybeMedia),
            (408, Failure::TimedOut),
            (504, Failure::TimedOut),
            (429, Failure::Final),
            (400, Failure::MaybeMedia),
            (403, Failure::MaybeMedia),
            (413, Failure::MaybeMedia),
            (415, Failure::MaybeMedia),
            (422, Failure::MaybeMedia),
            (500, Failure::MaybeMedia),
        ] {
            let server = provider(ResponseTemplate::new(status)).await;
            let llm = Llm::new(&config(&server), "sk-test").unwrap();
            let error = generate(&llm).await.unwrap_err();
            assert_eq!(Failure::of(&error), expected, "{status}: {error:#}");
        }
    }

    #[tokio::test]
    async fn long_error_bodies_are_cut_short() {
        let response = ResponseTemplate::new(422).set_body_string("é".repeat(5000));
        let error = failure(response).await;
        assert!(error.contains(&"é".repeat(EXCERPT_CHARS)));
        assert!(!error.contains(&"é".repeat(EXCERPT_CHARS + 1)));
    }

    #[tokio::test]
    async fn a_provider_that_does_not_answer_times_out() {
        let server = provider(ResponseTemplate::new(200).set_delay(Duration::from_secs(30))).await;
        let mut config = config(&server);
        config.request_timeout = Duration::from_millis(200);
        let llm = Llm::new(&config, "sk-test").unwrap();
        let error = generate(&llm).await.unwrap_err();
        let timed_out = error.chain().any(|cause| {
            cause
                .downcast_ref::<reqwest::Error>()
                .is_some_and(reqwest::Error::is_timeout)
        });
        assert!(timed_out, "{error:#}");
        assert_eq!(Failure::of(&error), Failure::TimedOut);
        assert!(llm.last_failure().is_some());
    }

    #[test]
    fn a_key_that_cannot_be_sent_is_refused_without_echoing_it() {
        let config = AiConfig {
            base_url: "https://llm.example/v1".into(),
            model_name: "m".into(),
            request_timeout: Duration::from_secs(1),
            reasoning_effort: None,
            max_images: 16,
            max_videos: 4,
        };
        let error = Llm::new(&config, "sk-secret\n").err().unwrap();
        assert!(!format!("{error:#}").contains("sk-secret"));
        Llm::new(&config, "sk-secret").unwrap();
    }
}
