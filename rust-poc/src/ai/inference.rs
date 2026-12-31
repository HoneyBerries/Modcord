//! Port of `ai/InferenceEngine.java` on the `async-openai` crate, using the OpenAI **Responses API**
//! (not Chat Completions): stateless (`store: false`), strict JSON-schema output, one attempt per call.
//!
//! Two things the crate does differently from the Java SDK, both handled below:
//!  * it retries 429/5xx/connect errors 3 times by default -> we install its plain `ReqwestService`
//!    without the retry layer (Java: `maxRetries(0)`);
//!  * `ReasoningEffort` is a closed enum -> Java passes any provider-specific string through, so the
//!    typed request is turned into JSON, `reasoning.effort` is set, and it is sent with `create_byot`.
//!
//! The reply is parsed into the crate's typed `Response`, which requires `id`, `object`, `model`,
//! `created_at`, `status` and `output`. An "OpenAI-compatible" provider that omits one will fail here.
use async_openai::{
    Client,
    config::OpenAIConfig,
    error::OpenAIError,
    middleware::ReqwestService,
    types::responses::{
        CreateResponse, CreateResponseArgs, InputItem, InputParam, OutputItem, OutputMessageContent,
        Response, ResponseFormatJsonSchema, ResponseTextParam, TextResponseFormatConfiguration,
    },
};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use std::{sync::Mutex, time::Duration};

#[derive(Debug, thiserror::Error)]
pub enum InferenceError {
    #[error(transparent)]
    Sdk(#[from] OpenAIError), // transport, HTTP status and decoding errors
    #[error("could not encode request: {0}")]
    Encode(#[from] serde_json::Error),
    #[error("{0}")]
    Llm(String),
}

pub struct InferenceEngine {
    client: Client<OpenAIConfig>,
    model: String,
    reasoning_effort: Option<String>,
    last_success: Mutex<Option<DateTime<Utc>>>,
    last_failure: Mutex<Option<DateTime<Utc>>>,
}

impl InferenceEngine {
    pub fn new(endpoint: &str, api_key: &str, model: &str, reasoning_effort: Option<&str>, timeout: Duration) -> Self {
        let http = reqwest::Client::builder().timeout(timeout).build().expect("http client");
        let config = OpenAIConfig::new()
            .with_api_base(endpoint.trim_end_matches('/'))
            .with_api_key(api_key);
        Self {
            client: Client::with_config(config).with_http_service(ReqwestService::new(http)),
            model: model.to_owned(),
            reasoning_effort: reasoning_effort.filter(|s| !s.trim().is_empty()).map(str::to_owned),
            last_success: Mutex::new(None),
            last_failure: Mutex::new(None),
        }
    }

    pub fn last_success(&self) -> Option<DateTime<Utc>> { *self.last_success.lock().unwrap() }
    pub fn last_failure(&self) -> Option<DateTime<Utc>> { *self.last_failure.lock().unwrap() }

    /// `schema` is the JSON schema from `schema::build_schema`.
    pub async fn generate_response(
        &self, instructions: Option<&str>, input: Vec<InputItem>, schema: Option<Value>,
    ) -> Result<String, InferenceError> {
        let result = self.call(instructions, input, schema).await;
        let slot = if result.is_ok() { &self.last_success } else { &self.last_failure };
        *slot.lock().unwrap() = Some(Utc::now());
        result
    }

    async fn call(
        &self, instructions: Option<&str>, input: Vec<InputItem>, schema: Option<Value>,
    ) -> Result<String, InferenceError> {
        let mut request: CreateResponse = CreateResponseArgs::default()
            .model(self.model.clone())
            .input(InputParam::Items(input))
            .store(false)
            .build()?;
        request.instructions = instructions.map(str::to_owned);
        request.text = schema.map(|schema| ResponseTextParam {
            format: TextResponseFormatConfiguration::JsonSchema(ResponseFormatJsonSchema {
                name: "dynamic_output_schema".into(),
                description: None,
                schema,
                strict: Some(true),
            }),
            verbosity: None,
        });

        let mut body = serde_json::to_value(&request)?;
        if let Some(effort) = &self.reasoning_effort { body["reasoning"] = json!({"effort": effort}); }

        let response: Response = self.client.responses().create_byot(body).await?;
        extract_output_text(&response)
    }
}

/// Java `extractOutputText`: error -> incomplete -> refusal -> concatenated output_text -> empty is an error.
pub fn extract_output_text(response: &Response) -> Result<String, InferenceError> {
    if let Some(e) = &response.error {
        return Err(InferenceError::Llm(format!("LLM returned an error: {}", e.message)));
    }
    if let Some(d) = &response.incomplete_details {
        return Err(InferenceError::Llm(format!("LLM response incomplete: {}", d.reason)));
    }
    let mut text = String::new();
    for item in &response.output {
        let OutputItem::Message(message) = item else { continue };
        for content in &message.content {
            match content {
                OutputMessageContent::Refusal(r) => {
                    return Err(InferenceError::Llm(format!("LLM refused the request: {}", r.refusal)));
                }
                OutputMessageContent::OutputText(t) => text.push_str(&t.text),
            }
        }
    }
    if text.is_empty() { return Err(InferenceError::Llm("No output text returned from LLM".into())); }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, extract::State, http::{HeaderMap, StatusCode}, routing::post, Json};
    use std::sync::Arc;

    type Seen = Arc<Mutex<Vec<(String, Value)>>>;

    async fn spawn(status: u16, reply: Value) -> (String, Seen) {
        let seen: Seen = Default::default();
        let app = Router::new()
            .route("/v1/responses", post(|State((s, code, r)): State<(Seen, u16, Value)>, h: HeaderMap, Json(b): Json<Value>| async move {
                s.lock().unwrap().push((h["authorization"].to_str().unwrap().to_owned(), b));
                (StatusCode::from_u16(code).unwrap(), Json(r))
            }))
            .with_state((seen.clone(), status, reply));
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1", l.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        (url, seen)
    }

    /// The smallest reply the crate's typed `Response` accepts, plus `extra` fields.
    fn reply(output: Value, extra: Value) -> Value {
        let mut r = json!({"id": "resp_1", "object": "response", "model": "gpt-test", "created_at": 1,
                           "status": "completed", "output": output});
        r.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        r
    }
    fn message(content: Value) -> Value {
        json!({"type": "message", "id": "msg_1", "role": "assistant", "status": "completed", "content": content})
    }
    fn text(t: &str) -> Value { json!({"type": "output_text", "text": t, "annotations": []}) }
    fn parsed(v: Value) -> Response { serde_json::from_value(v).unwrap() }
    fn user_input() -> Vec<InputItem> {
        vec![serde_json::from_value(json!({"type": "message", "role": "user",
            "content": [{"type": "input_text", "text": "hi"}]})).unwrap()]
    }
    fn engine(url: &str, effort: Option<&str>) -> InferenceEngine {
        InferenceEngine::new(url, "sk-test", "gpt-test", effort, Duration::from_secs(5))
    }

    #[tokio::test]
    async fn sends_a_responses_api_request_and_extracts_text() {
        let (url, seen) = spawn(200, reply(json!([message(json!([text("{\"users\":"), text("[]}")]))]), json!({}))).await;
        let e = engine(&url, Some("some-provider-value"));
        let out = e.generate_response(Some("be strict"), user_input(), Some(json!({"type": "object"}))).await.unwrap();
        assert_eq!(out, "{\"users\":[]}");

        let (auth, body) = seen.lock().unwrap()[0].clone();
        assert_eq!(auth, "Bearer sk-test");
        assert_eq!(body["store"], json!(false));
        assert_eq!(body["instructions"], json!("be strict"));
        assert_eq!(body["reasoning"], json!({"effort": "some-provider-value"}));
        assert_eq!(body["text"]["format"], json!({"type": "json_schema", "name": "dynamic_output_schema", "strict": true, "schema": {"type": "object"}}));
        assert!(body.get("input").is_some() && body.get("messages").is_none());
        assert!(e.last_success().is_some() && e.last_failure().is_none());
    }

    #[tokio::test]
    async fn schema_key_order_survives_the_sdk() {
        let (url, seen) = spawn(200, reply(json!([message(json!([text("x")]))]), json!({}))).await;
        let schema = json!({"type": "object", "properties": {"user_id": {}, "reason": {}, "action": {}}});
        engine(&url, None).generate_response(None, user_input(), Some(schema)).await.unwrap();
        let body = seen.lock().unwrap()[0].1.clone();
        let keys: Vec<_> = body["text"]["format"]["schema"]["properties"].as_object().unwrap().keys().cloned().collect();
        assert_eq!(keys, ["user_id", "reason", "action"]);
        assert!(body.get("reasoning").is_none() && body.get("instructions").is_none());
    }

    #[tokio::test]
    async fn rate_limits_and_server_errors_are_not_retried() {
        for status in [429, 500] {
            let (url, seen) = spawn(status, json!({"error": {"message": "nope", "type": "x", "param": null, "code": null}})).await;
            let e = engine(&url, None);
            assert!(e.generate_response(None, user_input(), None).await.is_err());
            assert_eq!(seen.lock().unwrap().len(), 1, "status {status} was retried");
            assert!(e.last_failure().is_some() && e.last_success().is_none());
        }
    }

    #[test]
    fn extraction_failure_modes() {
        let err = |v: Value| extract_output_text(&parsed(v)).unwrap_err().to_string();
        assert!(err(reply(json!([]), json!({"error": {"code": "server_error", "message": "boom"}}))).contains("boom"));
        assert!(err(reply(json!([]), json!({"incomplete_details": {"reason": "max_output_tokens"}}))).contains("max_output_tokens"));
        assert!(err(reply(json!([message(json!([{"type": "refusal", "refusal": "no"}]))]), json!({}))).contains("refused"));
        assert!(err(reply(json!([]), json!({}))).contains("No output text"));
    }
}
