//! Small, text-only adapters for OpenAI-compatible endpoints.
//!
//! These adapters are deliberately outside the Company OS ACP boundary. They
//! never receive Company OS credentials, policy context, business data, or
//! tools. They are useful for an explicitly selected coding session against
//! OpenRouter (free models only) or a user's local `/v1` server.

use std::time::Duration;

use async_trait::async_trait;
use futures::{StreamExt, stream::BoxStream};
use reqwest::{Client, RequestBuilder, Response};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use zeron_proto::{
    AgentEvent, DoneStatus, HarnessId, Model, ReasoningLevel, RunRequest, SteeringMode,
};

use crate::{Harness, HarnessError, RunControls};

const OPENROUTER_BASE: &str = "https://openrouter.ai/api/v1";
const MAX_PROMPT_CHARS: usize = 100_000;
const MAX_DELTA_CHARS: usize = 64 * 1024;
const MAX_OUTPUT_CHARS: usize = 2 * 1024 * 1024;

#[derive(Clone)]
pub struct OpenAiCompatibleHarness {
    id: HarnessId,
    display_name: &'static str,
    base_url: String,
    api_key: Option<String>,
    free_only: bool,
    http: Client,
}

#[derive(Debug, Clone, Deserialize)]
struct ModelsResponse {
    #[serde(default)]
    data: Vec<RemoteModel>,
}

#[derive(Debug, Clone, Deserialize)]
struct RemoteModel {
    id: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    pricing: Option<RemotePricing>,
}

#[derive(Debug, Clone, Deserialize)]
struct RemotePricing {
    #[serde(default)]
    prompt: Option<Value>,
    #[serde(default)]
    completion: Option<Value>,
}

impl OpenAiCompatibleHarness {
    pub fn openrouter_from_env() -> Result<Self, HarnessError> {
        let key = env_nonempty("ZERON_OPENROUTER_API_KEY")
            .or_else(|| env_nonempty("OPENROUTER_API_KEY"))
            .ok_or_else(|| HarnessError::NotInstalled("OPENROUTER_API_KEY is not set".into()))?;
        let base = env_nonempty("ZERON_OPENROUTER_BASE_URL")
            .or_else(|| env_nonempty("OPENROUTER_API_BASE"))
            .unwrap_or_else(|| OPENROUTER_BASE.into());
        Self::new(
            HarnessId::OpenRouter,
            "OpenRouter",
            normalize_base_url(&base, false),
            Some(key),
            true,
        )
    }

    pub fn local_from_env() -> Result<Self, HarnessError> {
        let raw = env_nonempty("ZERON_LOCAL_BASE_URL")
            .or_else(|| env_nonempty("LM_STUDIO_BASE_URL"))
            .or_else(|| env_nonempty("OPENAI_BASE_URL"))
            .or_else(|| env_nonempty("OLLAMA_HOST"))
            .ok_or_else(|| {
                HarnessError::NotInstalled("set ZERON_LOCAL_BASE_URL (or OLLAMA_HOST)".into())
            })?;
        let key = env_nonempty("ZERON_LOCAL_API_KEY").or_else(|| env_nonempty("OPENAI_API_KEY"));
        Self::new(
            HarnessId::Local,
            "Local models",
            normalize_base_url(&raw, true),
            key,
            false,
        )
    }

    fn new(
        id: HarnessId,
        display_name: &'static str,
        base_url: String,
        api_key: Option<String>,
        free_only: bool,
    ) -> Result<Self, HarnessError> {
        let http = Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(10 * 60))
            .user_agent("zeron-company-os-desktop/compatible")
            .build()
            .map_err(|err| HarnessError::Protocol(format!("HTTP client setup failed: {err}")))?;
        Ok(Self {
            id,
            display_name,
            base_url,
            api_key,
            free_only,
            http,
        })
    }

    pub fn configured(id: HarnessId) -> bool {
        match id {
            HarnessId::OpenRouter => env_nonempty("ZERON_OPENROUTER_API_KEY")
                .or_else(|| env_nonempty("OPENROUTER_API_KEY"))
                .is_some(),
            HarnessId::Local => [
                "ZERON_LOCAL_BASE_URL",
                "LM_STUDIO_BASE_URL",
                "OPENAI_BASE_URL",
                "OLLAMA_HOST",
            ]
            .iter()
            .any(|name| env_nonempty(name).is_some()),
            _ => false,
        }
    }

    fn endpoint(&self, suffix: &str) -> String {
        format!("{}/{}", self.base_url.trim_end_matches('/'), suffix)
    }

    fn authed(&self, request: RequestBuilder) -> RequestBuilder {
        let request = match &self.api_key {
            Some(key) => request.bearer_auth(key),
            None => request,
        };
        if self.id == HarnessId::OpenRouter {
            request
                .header("HTTP-Referer", "https://company-os.local")
                .header("X-Title", "Zeron Company OS Desktop")
        } else {
            request
        }
    }

    async fn list_remote_models(&self) -> Result<Vec<RemoteModel>, HarnessError> {
        let response = self
            .authed(self.http.get(self.endpoint("models")))
            .send()
            .await
            .map_err(|err| {
                HarnessError::Protocol(format!(
                    "{} model discovery failed: {err}",
                    self.display_name
                ))
            })?;
        if !response.status().is_success() {
            return Err(http_error(response, self.api_key.as_deref(), "model discovery").await);
        }
        let payload = response.json::<ModelsResponse>().await.map_err(|err| {
            HarnessError::Protocol(format!(
                "{} model catalog was invalid: {err}",
                self.display_name
            ))
        })?;
        Ok(payload.data)
    }

    async fn select_model(&self, requested: Option<String>) -> Result<String, HarnessError> {
        let candidate = requested
            .filter(|model| !model.trim().is_empty())
            .or_else(|| {
                let env_name = match self.id {
                    HarnessId::OpenRouter => "ZERON_OPENROUTER_MODEL",
                    HarnessId::Local => "ZERON_LOCAL_MODEL",
                    _ => unreachable!(),
                };
                env_nonempty(env_name)
            });
        if let Some(model) = candidate {
            if self.free_only {
                let available = self.models().await?;
                if !available.iter().any(|available| available.id == model) {
                    return Err(HarnessError::Protocol(format!(
                        "OpenRouter model `{model}` is not advertised as free"
                    )));
                }
            }
            return Ok(model);
        }
        self.models()
            .await?
            .into_iter()
            .next()
            .map(|model| model.id)
            .ok_or_else(|| {
                HarnessError::Protocol(format!("{} returned no usable models", self.display_name))
            })
    }

    async fn stream_completion(
        &self,
        request: RunRequest,
        model: String,
        interrupt: tokio_util::sync::CancellationToken,
        event_tx: mpsc::Sender<Result<AgentEvent, HarnessError>>,
    ) {
        let session_id = uuid::Uuid::new_v4().to_string();
        if !send_event(
            &event_tx,
            AgentEvent::SessionStarted {
                harness: self.id,
                model: model.clone(),
                tools: Vec::new(),
                cwd: request.cwd.clone(),
                session_id: session_id.clone(),
                assistant_message_id: uuid::Uuid::new_v4().to_string(),
            },
        )
        .await
        {
            return;
        }

        let prompt = truncate(&request.prompt, MAX_PROMPT_CHARS);
        let max_tokens = std::env::var("ZERON_COMPATIBLE_MAX_TOKENS")
            .ok()
            .and_then(|value| value.parse::<u32>().ok())
            .map(|value| value.clamp(128, 32_768))
            .unwrap_or(8_192);
        let body = json!({
            "model": model,
            "messages": [{"role": "user", "content": prompt}],
            "stream": true,
            "max_tokens": max_tokens,
        });
        let response = match self
            .authed(
                self.http
                    .post(self.endpoint("chat/completions"))
                    .json(&body),
            )
            .send()
            .await
        {
            Ok(response) if response.status().is_success() => response,
            Ok(response) => {
                let error = http_error(response, self.api_key.as_deref(), "chat completion").await;
                finish_error(&event_tx, error).await;
                return;
            }
            Err(err) => {
                finish_error(
                    &event_tx,
                    HarnessError::Protocol(format!("{} request failed: {err}", self.display_name)),
                )
                .await;
                return;
            }
        };

        let mut bytes = response.bytes_stream();
        let mut buffer = String::new();
        let mut output_chars = 0usize;
        loop {
            tokio::select! {
                _ = interrupt.cancelled() => {
                    let _ = send_event(&event_tx, AgentEvent::Done {
                        status: DoneStatus::Interrupted,
                        result: None,
                        error: None,
                        session_id: Some(session_id),
                        error_class: None,
                    }).await;
                    return;
                }
                chunk = bytes.next() => {
                    let Some(chunk) = chunk else { break; };
                    let chunk = match chunk {
                        Ok(chunk) => chunk,
                        Err(err) => {
                            finish_error(&event_tx, HarnessError::Protocol(format!("{} stream failed: {err}", self.display_name))).await;
                            return;
                        }
                    };
                    buffer.push_str(&String::from_utf8_lossy(&chunk));
                    while let Some(frame) = take_sse_frame(&mut buffer) {
                        match parse_delta(&frame) {
                            Ok(Some(delta)) => {
                                if delta.unsupported_tool_call {
                                    finish_error(
                                        &event_tx,
                                        HarnessError::Protocol(
                                            "direct provider requested tool use; this text-only adapter does not execute tools".into(),
                                        ),
                                    )
                                    .await;
                                    return;
                                }
                                if let Some(reasoning) = delta.reasoning {
                                    if let Some(text) = bounded_delta(&reasoning, &mut output_chars) {
                                        if !send_event(&event_tx, AgentEvent::ReasoningDelta { text }).await { return; }
                                    }
                                }
                                if let Some(content) = delta.content {
                                    if let Some(text) = bounded_delta(&content, &mut output_chars) {
                                        if !send_event(&event_tx, AgentEvent::TextDelta { text }).await { return; }
                                    }
                                }
                            }
                            Ok(None) => {
                                let _ = send_event(&event_tx, AgentEvent::Done {
                                    status: DoneStatus::Completed,
                                    result: None,
                                    error: None,
                                    session_id: Some(session_id),
                                    error_class: None,
                                }).await;
                                return;
                            }
                            Err(error) => {
                                finish_error(&event_tx, error).await;
                                return;
                            }
                        }
                    }
                }
            }
        }

        // Some local servers omit the final blank line. Parse one final frame,
        // but still report a missing `[DONE]` as an incomplete stream.
        if !buffer.trim().is_empty() {
            match parse_delta(buffer.trim()) {
                Ok(Some(delta)) => {
                    if delta.unsupported_tool_call {
                        finish_error(
                            &event_tx,
                            HarnessError::Protocol(
                                "direct provider requested tool use; this text-only adapter does not execute tools".into(),
                            ),
                        )
                        .await;
                        return;
                    }
                    if let Some(reasoning) = delta.reasoning {
                        if let Some(text) = bounded_delta(&reasoning, &mut output_chars) {
                            let _ =
                                send_event(&event_tx, AgentEvent::ReasoningDelta { text }).await;
                        }
                    }
                    if let Some(content) = delta.content {
                        if let Some(text) = bounded_delta(&content, &mut output_chars) {
                            let _ = send_event(&event_tx, AgentEvent::TextDelta { text }).await;
                        }
                    }
                }
                Ok(None) => {
                    let _ = send_event(
                        &event_tx,
                        AgentEvent::Done {
                            status: DoneStatus::Completed,
                            result: None,
                            error: None,
                            session_id: Some(session_id),
                            error_class: None,
                        },
                    )
                    .await;
                    return;
                }
                Err(error) => {
                    finish_error(&event_tx, error).await;
                    return;
                }
            }
        }
        finish_error(
            &event_tx,
            HarnessError::Protocol(format!("{} ended before [DONE]", self.display_name)),
        )
        .await;
    }
}

/// Credential-free OpenRouter catalog discovery for the governed picker.
/// This returns model metadata only; execution remains in the Company OS ACP
/// broker and never crosses into this text-only compatible harness.
pub(crate) async fn discover_openrouter_free_models() -> Result<Vec<Model>, HarnessError> {
    let harness = OpenAiCompatibleHarness::new(
        HarnessId::OpenRouter,
        "OpenRouter",
        OPENROUTER_BASE.into(),
        None,
        true,
    )?;
    harness.models().await
}

#[async_trait]
impl Harness for OpenAiCompatibleHarness {
    fn id(&self) -> HarnessId {
        self.id
    }

    fn display_name(&self) -> &str {
        self.display_name
    }

    fn supports_steering(&self) -> bool {
        false
    }

    fn steering_mode(&self) -> SteeringMode {
        SteeringMode::TurnBoundary
    }

    fn reasoning_levels(&self) -> &[ReasoningLevel] {
        &[]
    }

    fn installed(&self) -> bool {
        Self::configured(self.id)
    }

    async fn models(&self) -> Result<Vec<Model>, HarnessError> {
        let mut remote = self.list_remote_models().await?;
        if self.free_only {
            remote.retain(is_free_model);
        }
        Ok(remote
            .into_iter()
            .filter(|model| !model.id.trim().is_empty())
            .map(|model| {
                let label = model
                    .name
                    .filter(|name| !name.trim().is_empty())
                    .unwrap_or_else(|| model.id.clone());
                let description = if self.free_only {
                    Some("Free OpenRouter model".into())
                } else {
                    model
                        .description
                        .filter(|description| !description.trim().is_empty())
                };
                Model {
                    id: model.id,
                    label,
                    description,
                    reasoning_levels: Vec::new(),
                    options: Vec::new(),
                    readiness: Default::default(),
                }
            })
            .collect())
    }

    async fn run(
        &self,
        mut request: RunRequest,
        controls: RunControls,
    ) -> Result<BoxStream<'static, Result<AgentEvent, HarnessError>>, HarnessError> {
        if request.resume.is_some() {
            // OpenAI-compatible APIs do not share ACP session ids. Starting a
            // fresh text-only turn is safer than pretending a resume worked.
            request.resume = None;
        }
        let model = self.select_model(request.model.clone()).await?;
        let (event_tx, event_rx) = mpsc::channel(128);
        let interrupt = controls.interrupt.clone();
        let _request_input = controls.request_input;
        let _steering = controls.steering;
        let this = self.clone();
        tokio::spawn(async move {
            this.stream_completion(request, model, interrupt, event_tx)
                .await;
        });
        Ok(futures::stream::unfold(event_rx, |mut rx| async move {
            rx.recv().await.map(|event| (event, rx))
        })
        .boxed())
    }
}

fn env_nonempty(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .filter(|value| !value.trim().is_empty())
}

fn normalize_base_url(raw: &str, append_v1: bool) -> String {
    let mut value = raw.trim().trim_end_matches('/').to_string();
    if !value.starts_with("http://") && !value.starts_with("https://") {
        value = format!("http://{value}");
    }
    if append_v1 && !value.ends_with("/v1") {
        value.push_str("/v1");
    }
    value
}

fn is_free_model(model: &RemoteModel) -> bool {
    model.id.ends_with(":free")
        || model.pricing.as_ref().is_some_and(|pricing| {
            pricing.prompt.as_ref().is_some_and(is_zero)
                && pricing.completion.as_ref().is_some_and(is_zero)
        })
}

fn is_zero(value: &Value) -> bool {
    match value {
        Value::Number(number) => number.as_f64().is_some_and(|number| number == 0.0),
        Value::String(value) => value
            .trim()
            .parse::<f64>()
            .is_ok_and(|number| number == 0.0),
        _ => false,
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Delta {
    content: Option<String>,
    reasoning: Option<String>,
    unsupported_tool_call: bool,
}

/// Return one complete SSE frame and leave partial bytes in `buffer`.
fn take_sse_frame(buffer: &mut String) -> Option<String> {
    let lf = buffer.find("\n\n").map(|at| (at, 2));
    let crlf = buffer.find("\r\n\r\n").map(|at| (at, 4));
    let (at, width) = match (lf, crlf) {
        (Some(lf), Some(crlf)) => lf.min(crlf),
        (Some(lf), None) => lf,
        (None, Some(crlf)) => crlf,
        (None, None) => return None,
    };
    Some(buffer.drain(..at + width).collect())
}

fn parse_delta(frame: &str) -> Result<Option<Delta>, HarnessError> {
    let data = frame
        .lines()
        .filter_map(|line| line.strip_prefix("data:"))
        .map(str::trim)
        .collect::<Vec<_>>()
        .join("\n");
    if data.trim() == "[DONE]" {
        return Ok(None);
    }
    if data.trim().is_empty() {
        return Ok(Some(Delta {
            content: None,
            reasoning: None,
            unsupported_tool_call: false,
        }));
    }
    let value: Value = serde_json::from_str(&data)
        .map_err(|err| HarnessError::Protocol(format!("invalid completion event: {err}")))?;
    let delta = value
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|choices| choices.first())
        .and_then(|choice| choice.get("delta"))
        .cloned()
        .unwrap_or_else(|| json!({}));
    let content = delta
        .get("content")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let reasoning = delta
        .get("reasoning_content")
        .or_else(|| delta.get("reasoning"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let unsupported_tool_call =
        delta.get("tool_calls").is_some() || delta.get("function_call").is_some();
    Ok(Some(Delta {
        content,
        reasoning,
        unsupported_tool_call,
    }))
}

async fn send_event(
    tx: &mpsc::Sender<Result<AgentEvent, HarnessError>>,
    event: AgentEvent,
) -> bool {
    tx.send(Ok(event)).await.is_ok()
}

async fn finish_error(tx: &mpsc::Sender<Result<AgentEvent, HarnessError>>, error: HarnessError) {
    let message = error.to_string();
    let _ = tx.send(Err(error)).await;
    let _ = tx
        .send(Ok(AgentEvent::Done {
            status: DoneStatus::Errored,
            result: None,
            error: Some(message),
            session_id: None,
            error_class: None,
        }))
        .await;
}

async fn http_error(response: Response, secret: Option<&str>, operation: &str) -> HarnessError {
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    let body = redact_preview(&body, secret);
    let detail = if body.is_empty() {
        format!("HTTP {}", status.as_u16())
    } else {
        format!("HTTP {}: {body}", status.as_u16())
    };
    HarnessError::Protocol(format!("{operation} failed ({detail})"))
}

fn redact_preview(body: &str, secret: Option<&str>) -> String {
    let mut body = body.chars().take(700).collect::<String>();
    if let Some(secret) = secret.filter(|secret| !secret.is_empty()) {
        body = body.replace(secret, "[redacted]");
    }
    body.replace('\n', " ").replace('\r', " ")
}

fn truncate(value: &str, max_chars: usize) -> String {
    value.chars().take(max_chars).collect()
}

fn bounded_delta(value: &str, emitted: &mut usize) -> Option<String> {
    let remaining = MAX_OUTPUT_CHARS.saturating_sub(*emitted);
    if remaining == 0 {
        return None;
    }
    let text = truncate(value, remaining.min(MAX_DELTA_CHARS));
    *emitted = (*emitted).saturating_add(text.chars().count());
    (!text.is_empty()).then_some(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::StreamExt;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::sync::mpsc;

    #[test]
    fn free_filter_accepts_suffix_and_zero_pricing_only() {
        let parse = |value: &str| serde_json::from_str::<RemoteModel>(value).unwrap();
        assert!(is_free_model(&parse(r#"{"id":"a:free"}"#)));
        assert!(is_free_model(&parse(
            r#"{"id":"b","pricing":{"prompt":"0","completion":"0"}}"#
        )));
        assert!(!is_free_model(&parse(
            r#"{"id":"c","pricing":{"prompt":"0.1","completion":"0"}}"#
        )));
        assert!(!is_free_model(&parse(r#"{"id":"d"}"#)));
    }

    #[test]
    fn sse_parser_handles_content_reasoning_and_done() {
        let mut buffer =
            String::from("data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"think\"}}]}\n\n");
        let frame = take_sse_frame(&mut buffer).unwrap();
        assert_eq!(
            parse_delta(&frame).unwrap(),
            Some(Delta {
                content: None,
                reasoning: Some("think".into()),
                unsupported_tool_call: false,
            })
        );
        buffer.push_str("data: {\"choices\":[{\"delta\":{\"content\":\"hello\"}}]}\n\n");
        let frame = take_sse_frame(&mut buffer).unwrap();
        assert_eq!(
            parse_delta(&frame).unwrap(),
            Some(Delta {
                content: Some("hello".into()),
                reasoning: None,
                unsupported_tool_call: false,
            })
        );
        buffer.push_str("data: [DONE]\n\n");
        assert_eq!(
            parse_delta(&take_sse_frame(&mut buffer).unwrap()).unwrap(),
            None
        );

        let mut crlf = String::from("data: [DONE]\r\n\r\n");
        assert_eq!(
            parse_delta(&take_sse_frame(&mut crlf).unwrap()).unwrap(),
            None
        );
    }

    #[test]
    fn local_base_url_gets_v1_without_double_suffix() {
        assert_eq!(
            normalize_base_url("127.0.0.1:11434", true),
            "http://127.0.0.1:11434/v1"
        );
        assert_eq!(
            normalize_base_url("http://localhost:1234/v1/", true),
            "http://localhost:1234/v1"
        );
        assert_eq!(
            normalize_base_url("https://openrouter.ai/api/v1", false),
            "https://openrouter.ai/api/v1"
        );
    }

    #[tokio::test]
    async fn local_adapter_discovers_and_streams_text() {
        let listener = match TcpListener::bind("127.0.0.1:0").await {
            Ok(listener) => listener,
            Err(error) => {
                // Some restricted CI/sandbox runners deny loopback binds;
                // parser/filter tests still cover the provider-independent
                // behavior in that environment.
                eprintln!("skipping loopback adapter test: {error}");
                return;
            }
        };
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for _ in 0..2 {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = vec![0_u8; 4096];
                let length = socket.read(&mut request).await.unwrap();
                let request = String::from_utf8_lossy(&request[..length]);
                let body = if request.starts_with("GET /v1/models") {
                    r#"{"data":[{"id":"local-model","name":"Local Model"}]}"#.to_string()
                } else {
                    concat!(
                        "data: {\"choices\":[{\"delta\":{\"content\":\"hello\"}}]}\n\n",
                        "data: [DONE]\n\n"
                    )
                    .to_string()
                };
                let content_type = if request.starts_with("GET /v1/models") {
                    "application/json"
                } else {
                    "text/event-stream"
                };
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(response.as_bytes()).await.unwrap();
            }
        });

        let harness = OpenAiCompatibleHarness::new(
            HarnessId::Local,
            "Local models",
            format!("http://{address}/v1"),
            None,
            false,
        )
        .unwrap();
        let models = harness.models().await.unwrap();
        assert_eq!(models[0].id, "local-model");

        let controls = RunControls {
            realtime: None,
            execution_lease: None,
            request_input: Box::new(|_| {
                let (_answer_tx, answer_rx) = tokio::sync::oneshot::channel();
                answer_rx
            }),
            steering: mpsc::channel(1).1,
            interrupt: tokio_util::sync::CancellationToken::new(),
            turn: Default::default(),
        };
        let request = RunRequest {
            prompt: "say hello".into(),
            harness: Some(HarnessId::Local),
            model: Some("local-model".into()),
            reasoning: None,
            model_options: serde_json::Map::new(),
            cwd: "/tmp".into(),
            sandbox: zeron_proto::SandboxLevel::ReadOnly,
            auto_approve: false,
            resume: None,
            attachments: Vec::new(),
            worktree: None,
            execution_ceiling: None,
            mcp: None,
        };
        let mut stream = harness.run(request, controls).await.unwrap();
        let mut events = Vec::new();
        while let Some(event) = stream.next().await {
            events.push(event.unwrap());
            if events
                .iter()
                .any(|event| matches!(event, AgentEvent::Done { .. }))
            {
                break;
            }
        }
        assert!(events.iter().any(|event| matches!(
            event,
            AgentEvent::SessionStarted { model, .. } if model == "local-model"
        )));
        assert!(events.iter().any(|event| matches!(
            event,
            AgentEvent::TextDelta { text } if text == "hello"
        )));
        assert!(events.iter().any(|event| matches!(
            event,
            AgentEvent::Done {
                status: DoneStatus::Completed,
                ..
            }
        )));
        server.await.unwrap();
    }
}
