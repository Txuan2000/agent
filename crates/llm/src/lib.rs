//! Client for llama-server: OpenAI-compatible chat API plus llama.cpp extensions
//! (`cache_prompt`, `chat_template_kwargs`, `timings`, `/tokenize`, `/health`).
//! [`Client::openai`] talks to any other OpenAI-compatible server (a gateway, a cloud API):
//! standard fields only, bearer auth, token counts from `usage` instead of `timings`.

use anyhow::{Context, Result, bail};
use eventsource_stream::Eventsource;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    System,
    User,
    Assistant,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Message {
    pub role: Role,
    pub content: String,
}

impl Message {
    pub fn system(s: impl Into<String>) -> Self {
        Self { role: Role::System, content: s.into() }
    }
    pub fn user(s: impl Into<String>) -> Self {
        Self { role: Role::User, content: s.into() }
    }
    pub fn assistant(s: impl Into<String>) -> Self {
        Self { role: Role::Assistant, content: s.into() }
    }
}

/// Sampling profile; values follow Qwen3.5's recommendations for each mode.
#[derive(Clone, Copy, Debug)]
pub struct Sampling {
    pub thinking: bool,
    pub temperature: f32,
    pub top_p: f32,
    pub top_k: u32,
    pub max_tokens: u32,
}

impl Sampling {
    /// Tool selection: no thinking (the grammar would constrain it anyway), output capped.
    pub const ACT: Self = Self { thinking: false, temperature: 0.7, top_p: 0.8, top_k: 20, max_tokens: 1536 };
    /// Planning: thinking on.
    pub const PLAN: Self = Self { thinking: true, temperature: 0.6, top_p: 0.95, top_k: 20, max_tokens: 2048 };
}

/// llama.cpp `timings`. `prompt_n` excludes the tokens reused from cache (`cache_n`).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Timings {
    pub prompt_n: u32,
    pub cache_n: u32,
    pub prompt_ms: f64,
    pub predicted_n: u32,
    pub predicted_ms: f64,
}

impl Timings {
    /// Tokens occupying the context after this turn.
    pub fn context_tokens(&self) -> u32 {
        self.cache_n + self.prompt_n + self.predicted_n
    }
}

#[derive(Debug, Clone, Copy)]
pub enum Delta<'a> {
    Reasoning(&'a str),
    Content(&'a str),
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct Reply {
    pub content: String,
    pub reasoning: String,
    pub finish_reason: Option<String>,
    pub timings: Timings,
}

impl Reply {
    /// Fold one streamed chunk (OpenAI delta format + llama.cpp `timings`) into the reply.
    pub fn apply_chunk(&mut self, v: &Value, on_delta: &mut dyn FnMut(Delta<'_>)) {
        if let Some(c) = v.pointer("/choices/0") {
            // llama.cpp/DeepSeek use `reasoning_content`, OpenRouter-style gateways `reasoning`.
            if let Some(s) = c.pointer("/delta/reasoning_content").or_else(|| c.pointer("/delta/reasoning")).and_then(Value::as_str) {
                self.reasoning.push_str(s);
                on_delta(Delta::Reasoning(s));
            }
            if let Some(s) = c.pointer("/delta/content").and_then(Value::as_str) {
                self.content.push_str(s);
                on_delta(Delta::Content(s));
            }
            if let Some(s) = c.get("finish_reason").and_then(Value::as_str) {
                self.finish_reason = Some(s.to_string());
            }
        }
        if let Some(t) = v.get("timings").and_then(|t| serde_json::from_value(t.clone()).ok()) {
            self.timings = t;
        } else if let Some(u) = v.get("usage").filter(|u| u.is_object()) {
            // OpenAI usage (sent last with stream_options.include_usage): no cache split, no times.
            let n = |k: &str| u.get(k).and_then(Value::as_u64).unwrap_or(0) as u32;
            self.timings.prompt_n = n("prompt_tokens");
            self.timings.predicted_n = n("completion_tokens");
        }
    }
}

#[derive(Clone)]
pub struct Client {
    http: reqwest::Client,
    base: String,
    /// `None`: llama-server with its extensions. `Some`: a plain OpenAI-compatible server.
    openai: Option<OpenAi>,
}

#[derive(Clone)]
struct OpenAi {
    model: String,
    api_key: Option<String>,
}

impl Client {
    pub fn new(base: &str) -> Self {
        Self { http: reqwest::Client::new(), base: base.trim_end_matches('/').to_string(), openai: None }
    }

    /// An OpenAI-compatible server (gateway or cloud API) serving `model`.
    pub fn openai(base: &str, model: &str, api_key: Option<String>) -> Self {
        Self { openai: Some(OpenAi { model: model.to_string(), api_key }), ..Self::new(base) }
    }

    pub fn is_openai(&self) -> bool {
        self.openai.is_some()
    }

    fn get(&self, path: &str) -> reqwest::RequestBuilder {
        self.auth(self.http.get(format!("{}{path}", self.base)))
    }

    fn auth(&self, r: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match self.openai.as_ref().and_then(|o| o.api_key.as_deref()) {
            Some(k) => r.bearer_auth(k),
            None => r,
        }
    }

    pub async fn health(&self) -> bool {
        if matches!(self.get("/health").send().await, Ok(r) if r.status().is_success()) {
            return true;
        }
        // Gateways and cloud APIs may have no /health; a listed model set means it answers.
        self.openai.is_some() && matches!(self.get("/v1/models").send().await, Ok(r) if r.status().is_success())
    }

    /// Poll `/health` (503 while the model loads) until ready.
    pub async fn wait_ready(&self, timeout: Duration) -> Result<()> {
        let t = Instant::now();
        while !self.health().await {
            if t.elapsed() > timeout {
                bail!("llama-server at {} is not ready after {}s; is it running?", self.base, timeout.as_secs());
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        Ok(())
    }

    pub async fn props(&self) -> Result<Value> {
        if self.openai.is_some() {
            bail!("an OpenAI-compatible server has no /props: set context_limit in the config");
        }
        Ok(self.http.get(format!("{}/props", self.base)).send().await?.error_for_status()?.json().await?)
    }

    pub async fn count_tokens(&self, text: &str) -> Result<usize> {
        if self.openai.is_some() {
            // shortcut: no tokenizer endpoint; ~4 characters per token is close enough for budgets.
            return Ok(text.len().div_ceil(4));
        }
        let v: Value = self.http.post(format!("{}/tokenize", self.base)).json(&json!({ "content": text })).send().await?.error_for_status()?.json().await?;
        v["tokens"].as_array().map(Vec::len).context("unexpected /tokenize response")
    }

    /// Streamed chat completion. `schema` constrains the output to JSON matching it (grammar).
    /// Cancelling drops the HTTP connection, which makes llama-server stop generating.
    pub async fn chat(
        &self,
        messages: &[Message],
        s: Sampling,
        schema: Option<&Value>,
        cancel: &CancellationToken,
        on_delta: &mut dyn FnMut(Delta<'_>),
    ) -> Result<Reply> {
        let mut body = json!({
            "messages": messages,
            "stream": true,
            "max_tokens": s.max_tokens,
            "temperature": s.temperature,
            "top_p": s.top_p,
        });
        match &self.openai {
            // Standard fields only: gateways may reject llama.cpp extensions (one answered 502).
            Some(o) => {
                body["model"] = json!(o.model);
                body["stream_options"] = json!({ "include_usage": true });
            }
            None => {
                body["cache_prompt"] = json!(true);
                body["top_k"] = json!(s.top_k);
                body["chat_template_kwargs"] = json!({ "enable_thinking": s.thinking });
            }
        }
        if let Some(schema) = schema {
            body["response_format"] = json!({ "type": "json_schema", "json_schema": { "name": "tool_call", "schema": schema } });
        }
        let send = self.auth(self.http.post(format!("{}/v1/chat/completions", self.base))).json(&body).send();
        let resp = tokio::select! {
            _ = cancel.cancelled() => bail!("cancelled"),
            r = send => r.with_context(|| format!("cannot reach the model server {}", self.base))?,
        };
        if !resp.status().is_success() {
            let status = resp.status();
            bail!("model server returned {status}: {}", resp.text().await.unwrap_or_default());
        }
        let mut events = resp.bytes_stream().eventsource();
        let mut reply = Reply::default();
        loop {
            let ev = tokio::select! {
                _ = cancel.cancelled() => bail!("cancelled"),
                ev = events.next() => ev,
            };
            let Some(ev) = ev else { break };
            let ev = ev.context("SSE stream broken")?;
            if ev.data == "[DONE]" {
                break;
            }
            let v: Value = serde_json::from_str(&ev.data).with_context(|| format!("bad SSE chunk: {}", ev.data))?;
            if let Some(err) = v.get("error") {
                bail!("model server error: {err}");
            }
            reply.apply_chunk(&v, on_delta);
        }
        Ok(reply)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folds_stream_chunks_and_timings() {
        let chunks = [
            json!({"choices":[{"delta":{"reasoning_content":"think "}}]}),
            json!({"choices":[{"delta":{"content":"{\"tool\":"}}]}),
            json!({"choices":[{"delta":{"content":"\"done\"}"},"finish_reason":"stop"}],
                   "timings":{"prompt_n":10,"cache_n":90,"prompt_ms":5.0,"predicted_n":7,"predicted_ms":2.0}}),
        ];
        let mut r = Reply::default();
        let mut seen = String::new();
        for c in &chunks {
            r.apply_chunk(c, &mut |d| {
                if let Delta::Content(s) = d {
                    seen.push_str(s)
                }
            });
        }
        assert_eq!(r.content, "{\"tool\":\"done\"}");
        assert_eq!(seen, r.content);
        assert_eq!(r.reasoning, "think ");
        assert_eq!(r.finish_reason.as_deref(), Some("stop"));
        assert_eq!(r.timings.context_tokens(), 107);
    }

    #[test]
    fn openai_usage_fills_timings() {
        let mut r = Reply::default();
        r.apply_chunk(&json!({"choices":[{"delta":{"reasoning":"hm"}}]}), &mut |_| {});
        r.apply_chunk(&json!({"choices":[],"usage":{"prompt_tokens":120,"completion_tokens":30}}), &mut |_| {});
        assert_eq!(r.reasoning, "hm");
        assert_eq!(r.timings.context_tokens(), 150);
        assert!(Client::openai("http://h/", "coding", None).is_openai() && !Client::new("http://h").is_openai());
    }

    #[test]
    fn messages_serialize_as_openai() {
        let v = serde_json::to_value(Message::user("hi")).unwrap();
        assert_eq!(v, json!({"role":"user","content":"hi"}));
    }
}
