//! The one call to the model, over the OpenAI Responses API, which many providers implement.

use std::sync::{Mutex, MutexGuard, PoisonError};

use anyhow::{Context, Result, bail, ensure};
use async_openai::Client;
use async_openai::config::OpenAIConfig;
use async_openai::error::OpenAIError;
use async_openai::middleware::HttpRequestFactory;
use async_openai::types::responses::{
    CreateResponse, InputItem, InputParam, ResponseFormatJsonSchema, ResponseTextParam,
    TextResponseFormatConfiguration,
};
use chrono::{DateTime, Utc};
use reqwest::header::HeaderValue;
use serde_json::{Value, json};

use crate::config::AiConfig;

const SCHEMA_NAME: &str = "dynamic_output_schema";
/// How much of a provider's own words goes into an error message.
const EXCERPT_CHARS: usize = 300;

pub struct Llm {
    client: Client<OpenAIConfig>,
    model: String,
    reasoning_effort: Option<String>,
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
            outcomes: Mutex::default(),
        })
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

    /// The text of the model's reply to `input`, constrained to `schema`. One attempt: a batch that
    /// fails is dropped rather than paid for again.
    pub(super) async fn generate(
        &self,
        instructions: &str,
        input: InputItem,
        schema: Value,
    ) -> Result<String> {
        let reply = self.request(instructions, input, schema).await;
        let mut outcomes = self.outcomes();
        match reply {
            Ok(_) => outcomes.last_success = Some(Utc::now()),
            Err(_) => outcomes.last_failure = Some(Utc::now()),
        }
        reply
    }

    async fn request(&self, instructions: &str, input: InputItem, schema: Value) -> Result<String> {
        let request = CreateResponse {
            model: Some(self.model.clone()),
            instructions: Some(instructions.to_owned()),
            input: InputParam::Items(vec![input]),
            store: Some(false),
            text: Some(ResponseTextParam {
                format: TextResponseFormatConfiguration::JsonSchema(ResponseFormatJsonSchema {
                    name: SCHEMA_NAME.to_owned(),
                    description: None,
                    schema,
                    strict: Some(true),
                }),
                verbosity: None,
            }),
            ..Default::default()
        };
        let mut body = serde_json::to_value(request).context("could not encode the request")?;
        // Providers accept efforts the SDK's enum has no name for.
        if let Some(effort) = &self.reasoning_effort {
            body["reasoning"] = json!({"effort": effort});
        }
        // Read as plain JSON: compatible providers leave out fields the SDK's type requires.
        let reply: Value = match self.client.responses().create_byot(body).await {
            Ok(reply) => reply,
            // The SDK's message quotes the whole body, which may be a long page of text.
            Err(OpenAIError::JSONDeserialize(error, body)) => {
                bail!(
                    "the model's reply is not JSON ({error}): {}",
                    excerpt(&body)
                )
            }
            Err(error) => return Err(error).context("the request to the model failed"),
        };
        output_text(&reply)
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
    let message = format!("the provider answered {status}: {}", excerpt(&body));
    Err(OpenAIError::Boxed(message.into()))
}

fn excerpt(text: &str) -> &str {
    text.char_indices()
        .nth(EXCERPT_CHARS)
        .map_or(text, |(end, _)| &text[..end])
}

/// The text of a Responses API reply. Only the fields that carry meaning are looked at.
fn output_text(reply: &Value) -> Result<String> {
    let field = |name| reply.get(name).filter(|value| !value.is_null());
    if let Some(error) = field("error") {
        let message = error
            .get("message")
            .and_then(Value::as_str)
            .map_or_else(|| error.to_string(), str::to_owned);
        bail!("the model returned an error: {}", excerpt(&message));
    }
    if let Some(details) = field("incomplete_details") {
        let reason = details.get("reason").and_then(Value::as_str);
        bail!(
            "the model's reply is incomplete: {}",
            excerpt(reason.unwrap_or("no reason given"))
        );
    }
    if let Some(status @ ("failed" | "incomplete" | "cancelled")) =
        field("status").and_then(Value::as_str)
    {
        bail!("the model's reply has status '{status}'");
    }

    let mut text = String::new();
    let items = field("output").and_then(Value::as_array);
    let parts = items
        .into_iter()
        .flatten()
        // Reasoning items have content too, which is not the answer.
        .filter(|item| item["type"] == "message")
        .filter_map(|item| item["content"].as_array())
        .flatten();
    for part in parts {
        if part["type"] == "refusal" {
            let refusal = part["refusal"].as_str().unwrap_or_default();
            bail!("the model refused the request: {}", excerpt(refusal));
        }
        if part["type"] == "output_text" {
            text.push_str(part["text"].as_str().unwrap_or_default());
        }
    }
    ensure!(!text.trim().is_empty(), "the model returned no text");
    Ok(text)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use async_openai::types::responses::{EasyInputContent, EasyInputMessage};
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;

    async fn provider(response: ResponseTemplate) -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/responses"))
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
        }
    }

    fn input() -> InputItem {
        InputItem::EasyMessage(EasyInputMessage {
            content: EasyInputContent::Text("hi".into()),
            ..Default::default()
        })
    }

    fn schema() -> Value {
        json!({"type": "object", "properties": {"user_id": {}, "reason": {}, "action": {}}})
    }

    async fn generate(llm: &Llm) -> Result<String> {
        llm.generate("be fair", input(), schema()).await
    }

    fn text(text: &str) -> Value {
        json!({"type": "output_text", "text": text, "annotations": []})
    }

    fn message(content: Value) -> Value {
        json!({
            "type": "message", "id": "msg_1", "role": "assistant", "status": "completed",
            "content": content,
        })
    }

    fn completed(output: Value) -> Value {
        json!({
            "id": "resp_1", "object": "response", "created_at": 1, "model": "some/model",
            "status": "completed", "error": null, "incomplete_details": null, "output": output,
        })
    }

    async fn sent(server: &MockServer) -> Vec<wiremock::Request> {
        server.received_requests().await.unwrap()
    }

    #[tokio::test]
    async fn sends_exactly_one_responses_api_request() {
        let server = replying(completed(json!([message(json!([text("{}")]))]))).await;
        let llm = Llm::new(&config(&server), "sk-test").unwrap();
        assert_eq!(generate(&llm).await.unwrap(), "{}");

        let requests = sent(&server).await;
        assert_eq!(requests.len(), 1);
        let request = &requests[0];
        assert_eq!(request.url.path(), "/v1/responses");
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
                "instructions": "be fair",
                "input": [{"type": "message", "role": "user", "content": "hi"}],
                "store": false,
                "text": {"format": {
                    "type": "json_schema",
                    "name": "dynamic_output_schema",
                    "strict": true,
                    "schema": schema(),
                }},
                "reasoning": {"effort": "xhigh-provider-only"},
            })
        );
        // The model writes its answer in the schema's order, so that order has to survive.
        assert_eq!(
            body["text"]["format"]["schema"].to_string(),
            r#"{"type":"object","properties":{"user_id":{},"reason":{},"action":{}}}"#
        );
        assert!(llm.last_success().is_some() && llm.last_failure().is_none());
    }

    #[tokio::test]
    async fn reasoning_is_left_out_when_not_configured() {
        let server = replying(completed(json!([message(json!([text("{}")]))]))).await;
        let mut config = config(&server);
        config.reasoning_effort = None;
        generate(&Llm::new(&config, "sk-test").unwrap())
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&sent(&server).await[0].body).unwrap();
        assert!(body.get("reasoning").is_none());
    }

    #[tokio::test]
    async fn only_message_text_is_read_even_from_a_sparse_reply() {
        // No id, model, status or annotations, and reasoning before the answer.
        let server = replying(json!({"output": [
            {"type": "reasoning", "content": [{"type": "reasoning_text", "text": "hmm"}]},
            {"type": "message", "content": [
                {"type": "output_text", "text": "{\"users\""},
                {"type": "output_text", "text": ":[]}"},
            ]},
        ]}))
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
        let answer = message(json!([text("{}")]));
        for (reply, expected) in [
            (
                json!({"error": {"code": "server_error", "message": "boom"}, "output": [answer]}),
                "boom",
            ),
            (
                json!({"error": "quota used up", "output": [answer]}),
                "quota used up",
            ),
            (
                json!({
                    "status": "incomplete", "output": [answer],
                    "incomplete_details": {"reason": "max_output_tokens"},
                }),
                "max_output_tokens",
            ),
            (
                json!({"status": "incomplete", "output": [answer]}),
                "incomplete",
            ),
            (json!({"status": "failed", "output": []}), "failed"),
            (
                completed(json!([message(json!([
                    text("{}"),
                    {"type": "refusal", "refusal": "I will not"},
                ]))])),
                "refused the request: I will not",
            ),
            (completed(json!([])), "no text"),
            (completed(json!([message(json!([text("")]))])), "no text"),
            (completed(json!([message(json!([text(" \n")]))])), "no text"),
            (json!({}), "no text"),
            (json!([]), "no text"),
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
        assert!(llm.last_failure().is_some());
    }

    #[test]
    fn a_key_that_cannot_be_sent_is_refused_without_echoing_it() {
        let config = AiConfig {
            base_url: "https://llm.example/v1".into(),
            model_name: "m".into(),
            request_timeout: Duration::from_secs(1),
            reasoning_effort: None,
        };
        let error = Llm::new(&config, "sk-secret\n").err().unwrap();
        assert!(!format!("{error:#}").contains("sk-secret"));
        Llm::new(&config, "sk-secret").unwrap();
    }
}
