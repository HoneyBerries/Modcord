//! Port of `ai/InferenceEngine.java`, targeting the OpenAI **Responses API** (`POST {base}/responses`)
//! — not Chat Completions — exactly like the Java version: stateless (`store: false`), strict
//! JSON-schema structured output via `text.format`, `reasoning.effort`, one attempt per call.
//!
//! Done with plain `reqwest` + `serde_json` so the wire format is explicit. The alternative is the
//! `async-openai` crate (has a Responses module); worth evaluating at port time, but a ~100-line
//! raw client avoids being coupled to a third-party SDK's coverage of OpenAI-compatible providers.
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use std::{sync::Mutex, time::Duration};

#[derive(Debug, thiserror::Error)]
pub enum InferenceError {
    #[error("HTTP error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("LLM returned HTTP {status}: {body}")]
    Status { status: u16, body: String },
    #[error("{0}")]
    Llm(String), // Java: OpenAIException
}

pub struct InferenceEngine {
    client: reqwest::Client,
    endpoint: String,
    api_key: String,
    model: String,
    reasoning_effort: Option<String>,
    last_success: Mutex<Option<DateTime<Utc>>>,
    last_failure: Mutex<Option<DateTime<Utc>>>,
}

impl InferenceEngine {
    pub fn new(endpoint: &str, api_key: &str, model: &str, reasoning_effort: Option<&str>, timeout: Duration) -> Self {
        Self {
            // no retry layer: matches `maxRetries(0)`
            client: reqwest::Client::builder().timeout(timeout).build().expect("client"),
            endpoint: endpoint.trim_end_matches('/').to_owned(),
            api_key: api_key.to_owned(),
            model: model.to_owned(),
            reasoning_effort: reasoning_effort.filter(|s| !s.trim().is_empty()).map(str::to_owned),
            last_success: Mutex::new(None),
            last_failure: Mutex::new(None),
        }
    }

    pub fn last_success(&self) -> Option<DateTime<Utc>> { *self.last_success.lock().unwrap() }
    pub fn last_failure(&self) -> Option<DateTime<Utc>> { *self.last_failure.lock().unwrap() }

    /// `schema` is the JSON schema from `schema::build_schema`; `input` are Responses API input items.
    pub async fn generate_response(
        &self, instructions: Option<&str>, input: Vec<Value>, schema: Option<&Value>,
    ) -> Result<String, InferenceError> {
        let mut body = json!({ "model": self.model, "input": input, "store": false });
        if let Some(i) = instructions { body["instructions"] = json!(i); }
        if let Some(s) = schema {
            body["text"] = json!({"format": {"type": "json_schema", "name": "dynamic_output_schema", "strict": true, "schema": s}});
        }
        if let Some(e) = &self.reasoning_effort { body["reasoning"] = json!({"effort": e}); }

        let result = self.call(body).await;
        let slot = if result.is_ok() { &self.last_success } else { &self.last_failure };
        *slot.lock().unwrap() = Some(Utc::now());
        result
    }

    async fn call(&self, body: Value) -> Result<String, InferenceError> {
        let resp = self.client.post(format!("{}/responses", self.endpoint))
            .bearer_auth(&self.api_key).json(&body).send().await?;
        let status = resp.status();
        if !status.is_success() {
            return Err(InferenceError::Status { status: status.as_u16(), body: resp.text().await.unwrap_or_default() });
        }
        extract_output_text(&resp.json::<Value>().await?)
    }
}

/// Java `extractOutputText`: error -> incomplete -> refusal -> concatenated output_text -> empty is an error.
pub fn extract_output_text(resp: &Value) -> Result<String, InferenceError> {
    if let Some(e) = resp.get("error").filter(|e| !e.is_null()) {
        return Err(InferenceError::Llm(format!("LLM returned an error: {}", e["message"].as_str().unwrap_or("unknown"))));
    }
    if let Some(d) = resp.get("incomplete_details").filter(|d| !d.is_null()) {
        return Err(InferenceError::Llm(format!("LLM response incomplete: {}", d["reason"].as_str().unwrap_or("unknown"))));
    }
    let mut text = String::new();
    for item in resp["output"].as_array().into_iter().flatten().filter(|i| i["type"] == "message") {
        for c in item["content"].as_array().into_iter().flatten() {
            match c["type"].as_str() {
                Some("refusal") => return Err(InferenceError::Llm(format!("LLM refused the request: {}", c["refusal"].as_str().unwrap_or("")))),
                Some("output_text") => text.push_str(c["text"].as_str().unwrap_or("")),
                _ => {}
            }
        }
    }
    if text.is_empty() { return Err(InferenceError::Llm("No output text returned from LLM".into())); }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, extract::State, http::HeaderMap, routing::post, Json};
    use std::sync::Arc;

    type Seen = Arc<Mutex<Vec<(String, Value)>>>;

    async fn spawn(reply: Value) -> (String, Seen) {
        let seen: Seen = Default::default();
        let app = Router::new()
            .route("/v1/responses", post(|State((s, r)): State<(Seen, Value)>, h: HeaderMap, Json(b): Json<Value>| async move {
                s.lock().unwrap().push((h["authorization"].to_str().unwrap().to_owned(), b));
                Json(r)
            }))
            // any other path (e.g. /v1/chat/completions) 404s, proving we never call it
            .with_state((seen.clone(), reply));
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1", l.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        (url, seen)
    }
    fn engine(url: &str, effort: Option<&str>) -> InferenceEngine {
        InferenceEngine::new(url, "sk-test", "gpt-test", effort, Duration::from_secs(5))
    }

    #[tokio::test]
    async fn sends_a_responses_api_request_and_extracts_text() {
        let (url, seen) = spawn(json!({"error": null, "incomplete_details": null, "output": [
            {"type": "reasoning", "summary": []},
            {"type": "message", "content": [{"type": "output_text", "text": "{\"users\":"}, {"type": "output_text", "text": "[]}"}]}
        ]})).await;
        let schema = json!({"type": "object"});
        let e = engine(&url, Some("high"));
        let out = e.generate_response(Some("be strict"), vec![json!({"role": "user", "content": [{"type": "input_text", "text": "hi"}]})], Some(&schema)).await.unwrap();
        assert_eq!(out, "{\"users\":[]}");

        let (auth, body) = seen.lock().unwrap()[0].clone();
        assert_eq!(auth, "Bearer sk-test");
        assert_eq!(body["store"], json!(false));
        assert_eq!(body["instructions"], json!("be strict"));
        assert_eq!(body["reasoning"], json!({"effort": "high"}));
        assert_eq!(body["text"]["format"], json!({"type": "json_schema", "name": "dynamic_output_schema", "strict": true, "schema": {"type": "object"}}));
        assert!(body.get("messages").is_none(), "must be Responses `input`, not Chat Completions `messages`");
        assert!(e.last_success().is_some() && e.last_failure().is_none());
    }

    #[tokio::test]
    async fn blank_effort_is_omitted() {
        let (url, seen) = spawn(json!({"output": [{"type": "message", "content": [{"type": "output_text", "text": "x"}]}]})).await;
        engine(&url, Some("  ")).generate_response(None, vec![], None).await.unwrap();
        let body = seen.lock().unwrap()[0].1.clone();
        assert!(body.get("reasoning").is_none() && body.get("text").is_none() && body.get("instructions").is_none());
    }

    #[test]
    fn extraction_failure_modes() {
        let err = |v: Value| extract_output_text(&v).unwrap_err().to_string();
        assert!(err(json!({"error": {"message": "boom"}})).contains("boom"));
        assert!(err(json!({"incomplete_details": {"reason": "max_output_tokens"}})).contains("max_output_tokens"));
        assert!(err(json!({"output": [{"type": "message", "content": [{"type": "refusal", "refusal": "no"}]}]})).contains("refused"));
        assert!(err(json!({"output": []})).contains("No output text"));
    }

    #[tokio::test]
    async fn http_failure_is_recorded_and_not_retried() {
        let (url, seen) = spawn(json!({})).await; // 200 but empty -> "No output text"
        let e = engine(&url, None);
        assert!(e.generate_response(None, vec![], None).await.is_err());
        assert_eq!(seen.lock().unwrap().len(), 1);
        assert!(e.last_failure().is_some());
        // wrong base path -> 404 -> Status error
        let bad = engine(&url.replace("/v1", "/nope"), None);
        assert!(matches!(bad.generate_response(None, vec![], None).await, Err(InferenceError::Status { status: 404, .. })));
    }
}
