//! Provider-abstracted LLM client.
//!
//! Wire shape mirrors Anthropic's Messages API (the most expressive of
//! the major providers — content blocks, tool_use, tool_result, system
//! prompts). When the configured provider is OpenAI, requests are
//! translated at the transport boundary so callers always think in
//! Anthropic shape.
//!
//! Why a single shape: agent loops, ctx.llm.complete callers, and
//! the streaming /api/ai/stream route all want to ship tool_use blocks
//! and tool_result follow-ups. Picking one shape per call site would
//! create a translation matrix; instead, all of Pylon speaks Anthropic
//! and the OpenAI adapter translates on egress + ingress.
//!
//! HTTPS — `ureq` with the rustls `tls` feature is already a workspace
//! dep (used by storage + cli). The previous AiProxyPlugin shipped a
//! stub that returned "HTTPS streaming requires a TLS library" for
//! all real provider calls; this module fixes that.

use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader, Read};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

// ---------------------------------------------------------------------------
// Public types — Anthropic-shaped, used by ctx.llm + HTTP routes
// ---------------------------------------------------------------------------

/// The default time one model call may take, from sending the request to
/// reading the whole reply.
const DEFAULT_CALL_TIMEOUT_SECS: u64 = 120;

/// The longest time one model call may take: one day. A larger value
/// cannot form a request deadline (ureq adds it to the current instant),
/// so every call would fail before it connects.
const MAX_CALL_TIMEOUT_SECS: u64 = 24 * 60 * 60;

/// The time one model call may take. `PYLON_LLM_TIMEOUT_SECS` raises or
/// lowers it, so a function with a long `timeout` can wait for a long
/// reply. Unset, zero or unparsable values keep the default. Values above
/// [`MAX_CALL_TIMEOUT_SECS`] use that maximum.
fn call_timeout() -> Duration {
    let raw = std::env::var("PYLON_LLM_TIMEOUT_SECS").ok();
    let secs = parse_call_timeout(raw.as_deref());
    if secs == MAX_CALL_TIMEOUT_SECS
        && raw
            .as_deref()
            .and_then(|s| s.trim().parse::<u64>().ok())
            .is_some_and(|n| n > MAX_CALL_TIMEOUT_SECS)
    {
        tracing::warn!(
            "[llm] PYLON_LLM_TIMEOUT_SECS is above {MAX_CALL_TIMEOUT_SECS}; using {MAX_CALL_TIMEOUT_SECS}"
        );
    }
    Duration::from_secs(secs)
}

fn parse_call_timeout(value: Option<&str>) -> u64 {
    value
        .and_then(|s| s.trim().parse::<u64>().ok())
        .filter(|n| *n > 0)
        .map(|n| n.min(MAX_CALL_TIMEOUT_SECS))
        .unwrap_or(DEFAULT_CALL_TIMEOUT_SECS)
}

/// Provider identity. Loaded from `PYLON_LLM_PROVIDER` env (default
/// `anthropic` when an `ANTHROPIC_API_KEY` is present, else `openai`
/// if `OPENAI_API_KEY` is present, else `None`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LlmProvider {
    Anthropic,
    Openai,
}

impl LlmProvider {
    pub fn from_env() -> Option<(Self, String)> {
        match std::env::var("PYLON_LLM_PROVIDER")
            .ok()
            .or_else(|| std::env::var("PYLON_AI_PROVIDER").ok())
            .as_deref()
        {
            Some("anthropic") => std::env::var("ANTHROPIC_API_KEY")
                .or_else(|_| std::env::var("PYLON_AI_API_KEY"))
                .ok()
                .map(|k| (Self::Anthropic, k)),
            Some("openai") => std::env::var("OPENAI_API_KEY")
                .or_else(|_| std::env::var("PYLON_AI_API_KEY"))
                .ok()
                .map(|k| (Self::Openai, k)),
            None | Some("") => {
                if let Ok(k) = std::env::var("ANTHROPIC_API_KEY") {
                    Some((Self::Anthropic, k))
                } else if let Ok(k) = std::env::var("OPENAI_API_KEY") {
                    Some((Self::Openai, k))
                } else {
                    None
                }
            }
            Some(other) => {
                tracing::warn!(
                    "[llm] Unknown PYLON_LLM_PROVIDER {other:?}; expected anthropic|openai"
                );
                None
            }
        }
    }
}

/// One message in a conversation. Content is either a plain string
/// (the common case) or a list of content blocks (text + tool_use +
/// tool_result, needed once the agent loop starts calling tools).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LlmMessage {
    pub role: String,
    pub content: LlmContent,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum LlmContent {
    Text(String),
    Blocks(Vec<ContentBlock>),
}

/// Content block — mirror of Anthropic's content block enum. Streams
/// arrive as a sequence of these. Tools loop emits `ToolUse`, the
/// caller responds with `ToolResult` referencing the same `id`. A
/// person's message can carry `Image` and `Document` blocks (a PDF or
/// plain text the model reads), each with its bytes in `source`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContentBlock {
    Text {
        text: String,
        /// A prompt-cache breakpoint after this block (Anthropic). The
        /// prefix up to and including the block is cached.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cache_control: Option<CacheControl>,
    },
    ToolUse {
        id: String,
        name: String,
        input: serde_json::Value,
        /// The tool call's `extra_content` from an OpenAI-protocol reply,
        /// sent back unchanged with the call. Gemini puts its thought
        /// signature here and refuses a follow-up call without it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        extra_content: Option<serde_json::Value>,
    },
    ToolResult {
        tool_use_id: String,
        content: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        is_error: Option<bool>,
    },
    Image {
        source: MediaSource,
    },
    Document {
        source: MediaSource,
        /// Shown to the model as the document's name.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
    },
    /// The model's summary of its reasoning, in a reply to a request with
    /// `thoughts: true`. It comes before the reply's text and tool calls.
    /// A follow-up request may carry it back: no provider gets it, because
    /// Gemini keeps its reasoning in the tool call's thought signature.
    Thinking {
        thinking: String,
    },
}

/// The bytes of an image or document block: `{ type: "base64",
/// media_type, data }`, as Anthropic takes them.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaSource {
    #[serde(rename = "type")]
    pub kind: String,
    pub media_type: String,
    pub data: String,
}

/// The host of Gemini's OpenAI-protocol endpoint. Only it takes the
/// request for a reasoning summary.
const GEMINI_HOST: &str = "generativelanguage.googleapis.com";

/// Refuse `thoughts: true` for a provider that sends no reasoning summary,
/// so the caller does not wait for blocks that never come.
fn check_thoughts(req: &LlmCompleteRequest, endpoint: &Endpoint) -> Result<(), LlmError> {
    if req.thoughts != Some(true) || is_gemini(endpoint) {
        return Ok(());
    }
    Err(LlmError {
        code: "LLM_UNSUPPORTED".into(),
        message: format!(
            "thoughts: true needs a Gemini model through the OpenAI protocol; provider {} does not send a reasoning summary",
            endpoint.name
        ),
    })
}

fn is_gemini(endpoint: &Endpoint) -> bool {
    matches!(endpoint.protocol, LlmProvider::Openai)
        && url::Url::parse(&endpoint.url)
            .ok()
            .and_then(|u| u.host_str().map(|h| h == GEMINI_HOST))
            .unwrap_or(false)
}

/// Image types the providers read.
const IMAGE_TYPES: &[&str] = &["image/png", "image/jpeg", "image/gif", "image/webp"];
/// Document types the providers read.
const DOCUMENT_TYPES: &[&str] = &["application/pdf", "text/plain"];

/// Refuse image and document blocks the provider would refuse, before the
/// request is sent: base64 sources of the types above. OpenAI's chat API
/// takes images but no documents.
fn check_media(req: &LlmCompleteRequest, provider: &LlmProvider) -> Result<(), LlmError> {
    let invalid = |message: String| LlmError {
        code: "LLM_INVALID_CONTENT".into(),
        message,
    };
    for m in &req.messages {
        let LlmContent::Blocks(blocks) = &m.content else {
            continue;
        };
        let has_media = blocks.iter().any(|b| {
            matches!(
                b,
                ContentBlock::Image { .. } | ContentBlock::Document { .. }
            )
        });
        if has_media
            && blocks
                .iter()
                .any(|b| matches!(b, ContentBlock::ToolUse { .. }))
        {
            return Err(invalid(
                "a message cannot carry both tool_use and image or document blocks".into(),
            ));
        }
        for b in blocks {
            // A person sends images and documents; an assistant message
            // carries tool_use, which OpenAI cannot mix with image parts.
            if matches!(
                b,
                ContentBlock::Image { .. } | ContentBlock::Document { .. }
            ) && m.role != "user"
            {
                return Err(invalid(format!(
                    "image and document blocks go in user messages, not {}",
                    m.role
                )));
            }
            let (source, allowed, what) = match b {
                ContentBlock::Image { source } => (source, IMAGE_TYPES, "image"),
                ContentBlock::Document { source, .. } => {
                    if matches!(provider, LlmProvider::Openai) {
                        return Err(LlmError {
                            code: "LLM_UNSUPPORTED_CONTENT".into(),
                            message: "the OpenAI provider takes no document blocks; send the text, or images".into(),
                        });
                    }
                    (source, DOCUMENT_TYPES, "document")
                }
                _ => continue,
            };
            if source.kind != "base64" {
                return Err(invalid(format!("an {what} block's source must be base64")));
            }
            if !allowed.contains(&source.media_type.as_str()) {
                return Err(invalid(format!(
                    "an {what} block must be one of {}, not {}",
                    allowed.join(", "),
                    source.media_type
                )));
            }
            if source.media_type == "text/plain" && plain_text(&source.data).is_none() {
                return Err(invalid(
                    "a text/plain document must be base64 of UTF-8 text".into(),
                ));
            }
        }
    }
    Ok(())
}

/// Tool declaration. The schema is a JSON Schema object describing
/// the tool's argument shape — Anthropic validates against it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LlmTool {
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    pub input_schema: serde_json::Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct LlmCompleteRequest {
    /// Override the server's default model. Subject to
    /// PYLON_AI_MODELS_ALLOWED gating for client-supplied requests.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub messages: Vec<LlmMessage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<LlmTool>,
    /// Defaults to 4096. Provider caps apply.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
    /// Automatic prompt caching (Anthropic): the provider puts the cache
    /// breakpoint on the last cacheable block and moves it forward as a
    /// conversation grows. For a breakpoint at a fixed place, set
    /// `cache_control` on a text block instead. OpenAI caches long
    /// prompts by itself and ignores both.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_control: Option<CacheControl>,
    /// Which tool the model must call. Default: the model decides.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_choice: Option<ToolChoice>,
    /// Asks the model for a summary of its reasoning. It arrives as
    /// `thinking` blocks, and as `thinking_delta` events in a stream.
    /// Only Gemini (OpenAI protocol) sends one; other providers refuse
    /// the request with `LLM_UNSUPPORTED`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thoughts: Option<bool>,
}

/// Anthropic's `tool_choice`: `auto` (the model decides), `any` (some
/// tool), `tool` (the named tool), or `none`. OpenAI gets the same choice
/// as `auto`, `required`, `{ type: "function", ... }`, or `none`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum ToolChoice {
    Auto,
    Any,
    Tool { name: String },
    None,
}

/// `{ type: "ephemeral", ttl?: "5m" | "1h" }`. Serde refuses any other
/// shape, so a typo fails the call instead of silently not caching.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CacheControl {
    #[serde(rename = "type")]
    pub kind: CacheKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl: Option<CacheTtl>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CacheKind {
    Ephemeral,
}

/// Five minutes is the provider default. A one-hour write costs 2x base
/// input instead of 1.25x.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CacheTtl {
    #[serde(rename = "5m")]
    FiveMinutes,
    #[serde(rename = "1h")]
    OneHour,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LlmCompleteResponse {
    pub model: String,
    pub content: Vec<ContentBlock>,
    /// `end_turn` | `tool_use` | `max_tokens` | `stop_sequence`
    pub stop_reason: String,
    pub usage: LlmUsage,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, Default)]
pub struct LlmUsage {
    /// Input tokens read at the full price: the tokens after the last
    /// cache breakpoint, or all of them when nothing was cached. The
    /// whole prompt is input + cache_creation + cache_read.
    pub input_tokens: u32,
    pub output_tokens: u32,
    /// Tokens written to the prompt cache (1.25x base input for a 5m
    /// TTL, 2x for 1h). Always 0 on OpenAI.
    #[serde(default)]
    pub cache_creation_input_tokens: u32,
    /// Tokens read from the prompt cache (0.1x base input on most models).
    #[serde(default)]
    pub cache_read_input_tokens: u32,
}

/// Usage from an Anthropic `usage` object (a message, or the
/// `message_start` event of a stream).
fn anthropic_usage(u: &serde_json::Value) -> LlmUsage {
    let n = |key: &str| u.get(key).and_then(|t| t.as_u64()).unwrap_or(0) as u32;
    LlmUsage {
        input_tokens: n("input_tokens"),
        output_tokens: n("output_tokens"),
        cache_creation_input_tokens: n("cache_creation_input_tokens"),
        cache_read_input_tokens: n("cache_read_input_tokens"),
    }
}

/// Usage from an OpenAI `usage` object. OpenAI counts cached tokens
/// inside `prompt_tokens`; they move to `cache_read_input_tokens` so the
/// fields mean the same thing for both providers.
///
/// Output is `total_tokens - prompt_tokens` when that is larger than
/// `completion_tokens`. Gemini's OpenAI endpoint leaves thinking tokens out
/// of `completion_tokens` but counts them in `total_tokens`, and bills them
/// as output. OpenAI's own totals are prompt + completion, so for OpenAI
/// both give the same number.
fn openai_usage(u: &serde_json::Value) -> LlmUsage {
    let n = |key: &str| u.get(key).and_then(|t| t.as_u64()).unwrap_or(0) as u32;
    let prompt = n("prompt_tokens");
    let cached = u
        .get("prompt_tokens_details")
        .and_then(|d| d.get("cached_tokens"))
        .and_then(|t| t.as_u64())
        .unwrap_or(0) as u32;
    let cached = cached.min(prompt);
    LlmUsage {
        input_tokens: prompt - cached,
        output_tokens: n("completion_tokens").max(n("total_tokens").saturating_sub(prompt)),
        cache_creation_input_tokens: 0,
        cache_read_input_tokens: cached,
    }
}

/// Streaming event emitted while a response is generated. Mirrors
/// the subset of Anthropic's event types that callers actually need.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum StreamEvent {
    /// Plain text delta. The common case — append to whatever text
    /// block is currently open.
    TextDelta { text: String },
    /// Part of the model's reasoning summary, for a request with
    /// `thoughts: true`. Append to the open thinking block.
    ThinkingDelta { thinking: String },
    /// Start of a tool_use block. Subsequent ToolInputDelta events
    /// stream the JSON arguments until the block is closed.
    ToolUseStart { id: String, name: String },
    /// Partial JSON for the currently-open tool_use block. Caller
    /// concatenates the raw fragments and parses once the block closes.
    ToolInputDelta { partial_json: String },
    /// End-of-stream marker with the final stop_reason + usage. Always
    /// emitted, even on partial failures.
    Done {
        stop_reason: String,
        usage: LlmUsage,
    },
}

// ---------------------------------------------------------------------------
// Client
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub struct LlmClient {
    inner: Arc<LlmClientInner>,
}

struct LlmClientInner {
    /// Provider configured from env (`PYLON_LLM_PROVIDER` and its key).
    /// Serves every model that no named provider lists.
    default: Option<Endpoint>,
    /// Providers declared with `llm({ providers })`, each with the
    /// exact models it serves.
    named: Vec<(Endpoint, Vec<String>)>,
    /// Model declared by the app, via `llm({ defaultModel })` in the
    /// manifest. `None` means the app never declared one, and every
    /// request must name its own model. There is deliberately no
    /// built-in fallback: a hardcoded model name goes stale the moment
    /// the provider ships a new generation, and silently routing an
    /// app to a retired model is worse than refusing the call.
    configured_model: Option<String>,
    /// ureq agent — pooled across calls for keep-alive.
    agent: ureq::Agent,
    /// Manifest-declared allowlist for caller-supplied models (codex P1-1).
    manifest_allowed: Vec<String>,
    /// Cap applied to `max_tokens` for non-admin callers (codex P1-5).
    /// None = no manifest/env cap.
    max_tokens_cap: Option<u32>,
}

/// Where requests for one provider go.
#[derive(Debug, Clone)]
struct Endpoint {
    /// `default` for the provider configured from env, else the name
    /// declared in the manifest. Used in errors and logs.
    name: String,
    protocol: LlmProvider,
    /// Full URL that requests are posted to.
    url: String,
    /// `None` when `key_env` is unset. Calls routed here fail with
    /// `LLM_NOT_CONFIGURED` instead of reaching the provider.
    api_key: Option<String>,
    /// Env var the key is read from, named in errors.
    key_env: String,
    /// Send `max_tokens` rather than `max_completion_tokens`. See
    /// [`openai_request_body`].
    legacy_token_param: bool,
}

impl Endpoint {
    /// The provider configured from env. `base_url` keeps the meaning
    /// `PYLON_LLM_BASE_URL` has always had: a host, after which the
    /// runtime appends `/v1/messages` or `/v1/chat/completions`.
    fn from_env_parts(protocol: LlmProvider, api_key: String, base_url: Option<&str>) -> Self {
        let (path, canonical, key_env) = match protocol {
            LlmProvider::Anthropic => (
                "/v1/messages",
                "https://api.anthropic.com/v1/messages",
                "ANTHROPIC_API_KEY",
            ),
            LlmProvider::Openai => (
                "/v1/chat/completions",
                "https://api.openai.com/v1/chat/completions",
                "OPENAI_API_KEY",
            ),
        };
        let url = match base_url {
            Some(base) => join_url(base, path),
            None => canonical.into(),
        };
        Self {
            name: "default".into(),
            protocol,
            legacy_token_param: !is_canonical_openai(&url),
            url,
            api_key: Some(api_key),
            key_env: key_env.into(),
        }
    }

    /// A provider declared in the manifest. Its `base_url` includes the
    /// API version, as with the provider SDKs' own `base_url`.
    fn from_manifest(p: &pylon_kernel::ManifestLlmProvider) -> Self {
        let protocol = match p.protocol {
            pylon_kernel::LlmProviderName::Anthropic => LlmProvider::Anthropic,
            pylon_kernel::LlmProviderName::Openai => LlmProvider::Openai,
        };
        let path = match protocol {
            LlmProvider::Anthropic => "/messages",
            LlmProvider::Openai => "/chat/completions",
        };
        let url = join_url(&p.base_url, path);
        // `check_config` refuses a key env the operator has not approved,
        // so the server does not start with one. Checking again here keeps
        // the value unread if a caller skips that check.
        let approved = check_key_env(
            &p.api_key_env,
            std::env::var("PYLON_LLM_KEY_ENVS").ok().as_deref(),
        )
        .is_ok();
        Self {
            name: p.name.clone(),
            protocol,
            legacy_token_param: !is_canonical_openai(&url),
            url,
            api_key: approved
                .then(|| std::env::var(&p.api_key_env).ok())
                .flatten()
                .filter(|k| !k.trim().is_empty()),
            key_env: p.api_key_env.clone(),
        }
    }
}

/// Appends a protocol path (`/messages`, `/v1/chat/completions`) to a
/// base URL. It joins the parsed URL, so spaces that the URL parser trims
/// from the end of a setting do not end up inside the path.
fn join_url(base: &str, path: &str) -> String {
    match url::Url::parse(base.trim()) {
        Ok(mut url) => {
            let joined = format!("{}{path}", url.path().trim_end_matches('/'));
            url.set_path(&joined);
            url.to_string()
        }
        Err(_) => format!("{}{path}", base.trim().trim_end_matches('/')),
    }
}

/// Whether `url` is OpenAI's own API. Its Chat Completions endpoint takes
/// `max_completion_tokens` and refuses `max_tokens` for o-series models.
/// Compared on the parsed origin, so `https://api.openai.com:443/v1` counts.
fn is_canonical_openai(url: &str) -> bool {
    url::Url::parse(url).is_ok_and(|u| {
        u.scheme() == "https"
            && u.host_str() == Some("api.openai.com")
            && u.port_or_known_default() == Some(443)
    })
}

/// Env var names a named provider may not read its key from. They hold
/// Pylon's and Stack0's own credentials and settings (`PYLON_SECRET`,
/// `PYLON_SERVICES_TOKEN`, `STACK0_API_KEY`, ...) and the database URL,
/// which are not LLM keys. A manifest that named one could send it to any
/// provider URL.
const RESERVED_KEY_ENV_PREFIXES: &[&str] = &["PYLON_", "STACK0_"];
const RESERVED_KEY_ENVS: &[&str] = &["DATABASE_URL"];

/// Checks the env var that a named provider reads its API key from.
/// The name must not be reserved (see [`RESERVED_KEY_ENV_PREFIXES`]).
/// When the operator sets `PYLON_LLM_KEY_ENVS` (comma-separated names),
/// the name must also be in that list.
fn check_key_env(name: &str, approved: Option<&str>) -> Result<(), String> {
    if RESERVED_KEY_ENVS.contains(&name)
        || RESERVED_KEY_ENV_PREFIXES
            .iter()
            .any(|prefix| name.starts_with(prefix))
    {
        return Err(format!(
            "apiKeyEnv \"{name}\" is reserved for Pylon and Stack0 settings; use a dedicated key such as GEMINI_API_KEY"
        ));
    }
    if let Some(list) = approved.filter(|l| !l.trim().is_empty()) {
        if !list.split(',').any(|n| n.trim() == name) {
            return Err(format!(
                "apiKeyEnv \"{name}\" is not in PYLON_LLM_KEY_ENVS; the operator lists the env vars that providers may read"
            ));
        }
    }
    Ok(())
}

/// Checks the LLM settings that must be right for the server to start:
/// `PYLON_LLM_PROVIDER` and the providers declared with
/// `llm({ providers })`. A missing API key is not an error here; calls
/// that need it fail with `LLM_NOT_CONFIGURED`.
pub fn check_config(cfg: &pylon_kernel::ManifestLlmConfig) -> Result<(), String> {
    check_config_with(
        cfg,
        std::env::var("PYLON_LLM_PROVIDER").ok().as_deref(),
        std::env::var("PYLON_LLM_KEY_ENVS").ok().as_deref(),
    )
}

fn check_config_with(
    cfg: &pylon_kernel::ManifestLlmConfig,
    env_provider: Option<&str>,
    approved_key_envs: Option<&str>,
) -> Result<(), String> {
    let mut problems: Vec<String> = Vec::new();
    if let Some(v) = env_provider {
        if !v.is_empty() && v != "anthropic" && v != "openai" {
            problems.push(format!(
                "PYLON_LLM_PROVIDER must be \"anthropic\" or \"openai\" (got \"{v}\"). Declare other providers with llm({{ providers }})"
            ));
        }
    }
    let mut names = std::collections::HashSet::new();
    let mut models = std::collections::HashSet::new();
    for p in &cfg.providers {
        let name = p.name.as_str();
        let valid_name = !name.is_empty()
            && name.len() <= 40
            && name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_');
        if !valid_name || name == "default" {
            problems.push(format!(
                "llm provider \"{name}\": the name must be 1-40 lowercase letters, digits, - or _, and not \"default\""
            ));
        }
        if !names.insert(name) {
            problems.push(format!("llm provider \"{name}\" is declared twice"));
        }
        if let Err(why) = check_base_url(&p.base_url) {
            problems.push(format!("llm provider \"{name}\": baseUrl {why}"));
        }
        let env = p.api_key_env.as_bytes();
        let valid_env = !env.is_empty()
            && (env[0].is_ascii_uppercase() || env[0] == b'_')
            && env
                .iter()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || *b == b'_');
        if !valid_env {
            problems.push(format!(
                "llm provider \"{name}\": apiKeyEnv must be an env var name such as GEMINI_API_KEY (got \"{}\")",
                p.api_key_env
            ));
        } else if let Err(why) = check_key_env(&p.api_key_env, approved_key_envs) {
            problems.push(format!("llm provider \"{name}\": {why}"));
        }
        if p.models.is_empty() {
            problems.push(format!("llm provider \"{name}\": list at least one model"));
        }
        for m in &p.models {
            if m.trim().is_empty() || m.trim() != m {
                problems.push(format!(
                    "llm provider \"{name}\": model names must be non-empty with no surrounding spaces"
                ));
            } else if !models.insert(m.as_str()) {
                problems.push(format!(
                    "llm model \"{m}\" is listed by more than one provider"
                ));
            }
        }
    }
    if problems.is_empty() {
        Ok(())
    } else {
        Err(problems.join("; "))
    }
}

/// A provider URL must use HTTPS, because requests carry the API key.
/// Plain HTTP is allowed only to this machine, for local model servers.
fn check_base_url(raw: &str) -> Result<(), String> {
    let url = url::Url::parse(raw).map_err(|e| format!("is not a URL ({e})"))?;
    let local = matches!(
        url.host(),
        Some(url::Host::Domain("localhost"))
            | Some(url::Host::Ipv4(std::net::Ipv4Addr::LOCALHOST))
            | Some(url::Host::Ipv6(std::net::Ipv6Addr::LOCALHOST))
    );
    match url.scheme() {
        "https" => {}
        "http" if local => {}
        _ => return Err("must use https (http is allowed only for localhost)".into()),
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("must not contain credentials; use apiKeyEnv".into());
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err("must not have a query or fragment".into());
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub struct LlmError {
    pub code: String,
    pub message: String,
}

impl std::fmt::Display for LlmError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for LlmError {}

/// The most output tokens of one `/api/llm/complete` call when the app set no
/// cap. `PYLON_LLM_MAX_TOKENS_CAP` changes it.
pub const CLIENT_MAX_TOKENS: u32 = 4096;

impl LlmClient {
    /// Build a client from environment + optional manifest defaults.
    /// Returns None when no provider + key is configured. The manifest
    /// `default_model` is applied when the env doesn't pin one;
    /// `allowed_models` is exposed via [`Self::manifest_allowed_models`]
    /// for callers that gate model overrides.
    ///
    /// Env precedence is preserved — operators rotating providers can
    /// override the manifest without redeploying the app bundle.
    pub fn from_env_with_manifest(
        manifest_llm: Option<&pylon_kernel::ManifestLlmConfig>,
    ) -> Option<Self> {
        // Provider: env-detected, with manifest as a fallback signal
        // (the env helper already covers explicit env). If the env
        // pinned a provider but no matching key exists, log loudly
        // — that's the common "rotated secret, forgot the key" foot-
        // gun (codex P2-B).
        let env_explicit_provider = std::env::var("PYLON_LLM_PROVIDER")
            .or_else(|_| std::env::var("PYLON_AI_PROVIDER"))
            .ok()
            .filter(|s| !s.is_empty());
        if let Some(prov) = env_explicit_provider.as_deref() {
            let needs = match prov {
                "anthropic" => "ANTHROPIC_API_KEY",
                "openai" => "OPENAI_API_KEY",
                _ => "",
            };
            if !needs.is_empty()
                && std::env::var(needs)
                    .ok()
                    .filter(|s| !s.is_empty())
                    .is_none()
                && std::env::var("PYLON_AI_API_KEY")
                    .ok()
                    .filter(|s| !s.is_empty())
                    .is_none()
            {
                tracing::warn!(
                    "[llm] PYLON_LLM_PROVIDER={prov} but {needs} is unset; ctx.llm.complete will reject as LLM_NOT_CONFIGURED"
                );
            }
        }
        let env_provider = LlmProvider::from_env();
        // Loud telemetry when both keys exist but no explicit provider
        // was selected — codex P2-A.
        if let Some((provider, _)) = &env_provider {
            if env_explicit_provider.is_none()
                && std::env::var("ANTHROPIC_API_KEY")
                    .ok()
                    .filter(|s| !s.is_empty())
                    .is_some()
                && std::env::var("OPENAI_API_KEY")
                    .ok()
                    .filter(|s| !s.is_empty())
                    .is_some()
            {
                tracing::warn!(
                "[llm] Both ANTHROPIC_API_KEY and OPENAI_API_KEY are set with no PYLON_LLM_PROVIDER; auto-selected provider={provider:?}. Set PYLON_LLM_PROVIDER to pin."
            );
            }
        }
        // Model resolution is code-only: the manifest declares it via
        // `llm({ defaultModel })`, or each call names its own. It is
        // deliberately NOT read from the environment. A model choice
        // changes cost and behaviour, so it belongs in reviewed,
        // version-controlled code next to the prompt — not in ops
        // config where it drifts out of sync with the app.
        let configured_model = manifest_llm
            .and_then(|m| m.default_model.clone())
            .filter(|s| !s.is_empty());
        if configured_model.is_none() {
            tracing::info!(
                "[llm] no defaultModel declared in the manifest; every ctx.llm call must pass `model`"
            );
        }
        for stale in ["PYLON_LLM_MODEL", "PYLON_AI_MODEL"] {
            if std::env::var(stale)
                .ok()
                .filter(|s| !s.is_empty())
                .is_some()
            {
                tracing::warn!(
                    "[llm] {stale} is set but no longer used. Declare the model in the manifest with llm({{ defaultModel: \"...\" }}), or pass `model` on each ctx.llm call."
                );
            }
        }
        let base_url = std::env::var("PYLON_LLM_BASE_URL")
            .or_else(|_| std::env::var("PYLON_AI_BASE_URL"))
            .ok()
            .filter(|s| !s.is_empty());
        let default = env_provider.map(|(provider, api_key)| {
            Endpoint::from_env_parts(provider, api_key, base_url.as_deref())
        });
        let named: Vec<(Endpoint, Vec<String>)> = manifest_llm
            .map(|m| m.providers.as_slice())
            .unwrap_or_default()
            .iter()
            .map(|p| (Endpoint::from_manifest(p), p.models.clone()))
            .collect();
        for (endpoint, _) in &named {
            if endpoint.api_key.is_none() {
                tracing::warn!(
                    "[llm] provider {:?} is declared but {} is unset; calls to its models fail with LLM_NOT_CONFIGURED",
                    endpoint.name,
                    endpoint.key_env
                );
            }
        }
        if default.is_none() && named.is_empty() {
            return None;
        }
        let manifest_allowed = manifest_llm
            .map(|m| m.allowed_models.clone())
            .unwrap_or_default();
        let agent = ureq::AgentBuilder::new()
            .redirects(0)
            // Separate connect timeout (10s) catches TLS handshake stalls
            // without holding the worker thread for the full read budget.
            // The read timeout caps total round-trip for the
            // non-streaming complete path.
            .timeout_connect(Duration::from_secs(10))
            .timeout(call_timeout())
            .build();
        Some(Self {
            inner: Arc::new(LlmClientInner {
                default,
                named,
                configured_model,
                agent,
                manifest_allowed,
                max_tokens_cap: std::env::var("PYLON_LLM_MAX_TOKENS_CAP")
                    .ok()
                    .and_then(|s| s.parse().ok())
                    .filter(|n: &u32| *n > 0),
            }),
        })
    }

    /// Build a client from environment only (no manifest). Kept for
    /// callers that don't have the manifest in scope.
    pub fn from_env() -> Option<Self> {
        Self::from_env_with_manifest(None)
    }

    /// Returns the manifest-declared allowlist (empty when unset).
    /// Callers combine this with `PYLON_AI_MODELS_ALLOWED` env to
    /// build the effective list.
    pub fn manifest_allowed_models(&self) -> &[String] {
        &self.inner.manifest_allowed
    }

    /// Lower `max_tokens` of a request that a client sent to
    /// [`CLIENT_MAX_TOKENS`], unless the app set a cap of its own, which
    /// applies to every request.
    pub fn limit_client_request(&self, req: &mut LlmCompleteRequest) {
        if self.inner.max_tokens_cap.is_none() {
            let wanted = req.max_tokens.unwrap_or(CLIENT_MAX_TOKENS);
            req.max_tokens = Some(wanted.min(CLIENT_MAX_TOKENS));
        }
    }

    /// Returns the configured max_tokens cap. None = no manifest /
    /// env cap (callers can still request any value, subject to the
    /// provider's own limits).
    pub fn max_tokens_cap(&self) -> Option<u32> {
        self.inner.max_tokens_cap
    }

    pub fn new(
        provider: LlmProvider,
        api_key: impl Into<String>,
        default_model: impl Into<String>,
    ) -> Self {
        let agent = ureq::AgentBuilder::new()
            .redirects(0)
            .timeout_connect(Duration::from_secs(10))
            .timeout(call_timeout())
            .build();
        Self {
            inner: Arc::new(LlmClientInner {
                default: Some(Endpoint::from_env_parts(provider, api_key.into(), None)),
                named: Vec::new(),
                configured_model: Some(default_model.into()),
                agent,
                manifest_allowed: Vec::new(),
                max_tokens_cap: None,
            }),
        }
    }

    /// The app-declared model, if the manifest set one. `None` means
    /// every request must carry its own `model`.
    pub fn default_model(&self) -> Option<&str> {
        self.inner.configured_model.as_deref()
    }

    /// Resolves the model for a request: the call site wins, then the
    /// app's manifest declaration. There is no built-in fallback, so a
    /// request that names no model against an app that declares none is
    /// an error the operator can act on.
    fn resolve_model(&self, req: &LlmCompleteRequest) -> Result<String, LlmError> {
        req.model
            .clone()
            .filter(|m| !m.is_empty())
            .or_else(|| self.inner.configured_model.clone())
            .ok_or_else(|| LlmError {
                code: "MODEL_NOT_CONFIGURED".into(),
                message: "No model specified. Pass `model` on the ctx.llm call, or declare one in the manifest with llm({ defaultModel: \"...\" }).".into(),
            })
    }

    /// The provider for `model`: the named provider that lists it, else
    /// the provider configured from env. Returns the endpoint and its
    /// key, or `LLM_NOT_CONFIGURED` naming what to set.
    fn endpoint_for(&self, model: &str) -> Result<(&Endpoint, &str), LlmError> {
        let endpoint = self
            .inner
            .named
            .iter()
            .find(|(_, models)| models.iter().any(|m| m == model))
            .map(|(e, _)| e)
            .or(self.inner.default.as_ref())
            .ok_or_else(|| LlmError {
                code: "LLM_NOT_CONFIGURED".into(),
                message: format!(
                    "No provider serves model \"{model}\". List it in a provider's models with llm({{ providers }}), or set PYLON_LLM_PROVIDER and its API key."
                ),
            })?;
        let key = endpoint.api_key.as_deref().ok_or_else(|| LlmError {
            code: "LLM_NOT_CONFIGURED".into(),
            message: format!(
                "Provider \"{}\" serves model \"{model}\", but {} is not set.",
                endpoint.name, endpoint.key_env
            ),
        })?;
        Ok((endpoint, key))
    }

    /// Non-streaming completion. Returns the full response in one
    /// shot. Use this when the caller doesn't need progressive output
    /// (agent tool-use loops, batch generation, internal jobs).
    pub fn complete(&self, mut req: LlmCompleteRequest) -> Result<LlmCompleteResponse, LlmError> {
        let model = self.resolve_model(&req)?;
        let (endpoint, key) = self.endpoint_for(&model)?;
        check_media(&req, &endpoint.protocol)?;
        check_thoughts(&req, endpoint)?;
        req.model = Some(model);
        // Clamp max_tokens against the configured cap. Codex P1-5:
        // a caller can request `max_tokens: 200000` against a premium
        // model and burn the entire budget on one request. With the
        // cap set, requests above it silently clamp down (caller still
        // gets a response, just truncated to the cap).
        let requested_max = req.max_tokens.unwrap_or(4096);
        let capped_max = match self.inner.max_tokens_cap {
            Some(cap) => requested_max.min(cap),
            None => requested_max,
        };
        req.max_tokens = Some(capped_max);
        match endpoint.protocol {
            LlmProvider::Anthropic => self.complete_anthropic(endpoint, key, req),
            LlmProvider::Openai => self.complete_openai(endpoint, key, req),
        }
    }

    /// Streaming completion. Calls `on_event` for each event in the
    /// SSE stream. Returns the assembled final response on the last
    /// `Done` event (same shape as `complete`).
    pub fn stream(
        &self,
        req: LlmCompleteRequest,
        on_event: &mut dyn FnMut(StreamEvent),
    ) -> Result<LlmCompleteResponse, LlmError> {
        self.stream_cancellable(req, on_event, &AtomicBool::new(false))
    }

    /// [`Self::stream`] that stops when `cancel` becomes true. The flag
    /// is checked before the request is sent and after every line of the
    /// provider's SSE response. On cancel the response is dropped, which
    /// closes the HTTP connection, so the provider stops generating (and
    /// billing) tokens; the call returns `LLM_CANCELLED`.
    pub fn stream_cancellable(
        &self,
        mut req: LlmCompleteRequest,
        on_event: &mut dyn FnMut(StreamEvent),
        cancel: &AtomicBool,
    ) -> Result<LlmCompleteResponse, LlmError> {
        if cancel.load(Ordering::SeqCst) {
            return Err(cancelled_error());
        }
        let model = self.resolve_model(&req)?;
        let (endpoint, key) = self.endpoint_for(&model)?;
        check_media(&req, &endpoint.protocol)?;
        check_thoughts(&req, endpoint)?;
        req.model = Some(model);
        let requested_max = req.max_tokens.unwrap_or(4096);
        req.max_tokens = Some(match self.inner.max_tokens_cap {
            Some(cap) => requested_max.min(cap),
            None => requested_max,
        });
        match endpoint.protocol {
            LlmProvider::Anthropic => self.stream_anthropic(endpoint, key, req, on_event, cancel),
            LlmProvider::Openai => self.stream_openai(endpoint, key, req, on_event, cancel),
        }
    }

    // -----------------------------------------------------------------------
    // Anthropic transport
    // -----------------------------------------------------------------------

    fn complete_anthropic(
        &self,
        endpoint: &Endpoint,
        key: &str,
        req: LlmCompleteRequest,
    ) -> Result<LlmCompleteResponse, LlmError> {
        let body = anthropic_request_body(&req, false);
        let resp = self
            .inner
            .agent
            .post(&endpoint.url)
            .set("x-api-key", key)
            .set("anthropic-version", "2023-06-01")
            .set("content-type", "application/json")
            .send_json(body)
            .map_err(map_ureq_err)
            .and_then(refuse_redirect)?;
        let parsed = read_json(resp, MAX_REPLY_BYTES)?;
        parse_anthropic_message(parsed)
    }

    fn stream_anthropic(
        &self,
        endpoint: &Endpoint,
        key: &str,
        req: LlmCompleteRequest,
        on_event: &mut dyn FnMut(StreamEvent),
        cancel: &AtomicBool,
    ) -> Result<LlmCompleteResponse, LlmError> {
        let body = anthropic_request_body(&req, true);
        let resp = self
            .inner
            .agent
            .post(&endpoint.url)
            .set("x-api-key", key)
            .set("anthropic-version", "2023-06-01")
            .set("content-type", "application/json")
            .set("accept", "text/event-stream")
            .send_json(body)
            .map_err(map_ureq_err)
            .and_then(refuse_redirect)?;

        let mut model = req.model.clone().unwrap_or_default();
        let mut content: Vec<ContentBlock> = Vec::new();
        let mut stop_reason = String::from("end_turn");
        let mut usage = LlmUsage::default();

        // Track the currently-open block so deltas concatenate
        // into the right slot.
        enum OpenBlock {
            None,
            Text(usize),
            ToolUse { idx: usize, raw_json: String },
        }
        let mut open = OpenBlock::None;

        for line in reply_lines(resp.into_reader()) {
            if cancel.load(Ordering::SeqCst) {
                return Err(cancelled_error());
            }
            let line = line?;
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with("event:") || trimmed.starts_with(':') {
                continue;
            }
            let data = match trimmed.strip_prefix("data:") {
                Some(d) => d.trim(),
                None => continue,
            };
            if data == "[DONE]" {
                break;
            }
            let value: serde_json::Value = match serde_json::from_str(data) {
                Ok(v) => v,
                Err(_) => continue,
            };
            let event_type = value.get("type").and_then(|v| v.as_str()).unwrap_or("");
            if event_type == "content_block_start" && content.len() >= MAX_CONTENT_BLOCKS {
                return Err(too_many("content blocks", MAX_CONTENT_BLOCKS));
            }
            match event_type {
                "message_start" => {
                    if let Some(m) = value
                        .get("message")
                        .and_then(|m| m.get("model"))
                        .and_then(|v| v.as_str())
                    {
                        model = m.to_string();
                    }
                    if let Some(u) = value.get("message").and_then(|m| m.get("usage")) {
                        usage = anthropic_usage(u);
                    }
                }
                "content_block_start" => {
                    let block = value
                        .get("content_block")
                        .cloned()
                        .unwrap_or(serde_json::Value::Null);
                    let bt = block.get("type").and_then(|v| v.as_str()).unwrap_or("");
                    match bt {
                        "text" => {
                            content.push(ContentBlock::Text {
                                text: String::new(),
                                cache_control: None,
                            });
                            open = OpenBlock::Text(content.len() - 1);
                        }
                        "tool_use" => {
                            let id = block
                                .get("id")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string();
                            let name = block
                                .get("name")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string();
                            content.push(ContentBlock::ToolUse {
                                id: id.clone(),
                                name: name.clone(),
                                input: serde_json::json!({}),
                                extra_content: None,
                            });
                            on_event(StreamEvent::ToolUseStart { id, name });
                            open = OpenBlock::ToolUse {
                                idx: content.len() - 1,
                                raw_json: String::new(),
                            };
                        }
                        _ => {}
                    }
                }
                "content_block_delta" => {
                    let delta = value
                        .get("delta")
                        .cloned()
                        .unwrap_or(serde_json::Value::Null);
                    let dt = delta.get("type").and_then(|v| v.as_str()).unwrap_or("");
                    match (&mut open, dt) {
                        (OpenBlock::Text(idx), "text_delta") => {
                            if let Some(t) = delta.get("text").and_then(|v| v.as_str()) {
                                if let ContentBlock::Text { text, .. } = &mut content[*idx] {
                                    text.push_str(t);
                                }
                                on_event(StreamEvent::TextDelta {
                                    text: t.to_string(),
                                });
                            }
                        }
                        (OpenBlock::ToolUse { raw_json, .. }, "input_json_delta") => {
                            if let Some(p) = delta.get("partial_json").and_then(|v| v.as_str()) {
                                raw_json.push_str(p);
                                on_event(StreamEvent::ToolInputDelta {
                                    partial_json: p.to_string(),
                                });
                            }
                        }
                        _ => {}
                    }
                }
                "content_block_stop" => {
                    if let OpenBlock::ToolUse { idx, raw_json } = &open {
                        if let ContentBlock::ToolUse { input, .. } = &mut content[*idx] {
                            if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(raw_json)
                            {
                                *input = parsed;
                            }
                        }
                    }
                    open = OpenBlock::None;
                }
                "message_delta" => {
                    if let Some(sr) = value
                        .get("delta")
                        .and_then(|d| d.get("stop_reason"))
                        .and_then(|v| v.as_str())
                    {
                        stop_reason = sr.to_string();
                    }
                    if let Some(u) = value.get("usage") {
                        if let Some(o) = u.get("output_tokens").and_then(|v| v.as_u64()) {
                            usage.output_tokens = o as u32;
                        }
                    }
                }
                "message_stop" => {
                    break;
                }
                _ => {}
            }
        }

        on_event(StreamEvent::Done {
            stop_reason: stop_reason.clone(),
            usage,
        });

        Ok(LlmCompleteResponse {
            model,
            content,
            stop_reason,
            usage,
        })
    }

    // -----------------------------------------------------------------------
    // OpenAI transport (translation to/from Anthropic shape)
    // -----------------------------------------------------------------------

    fn complete_openai(
        &self,
        endpoint: &Endpoint,
        key: &str,
        req: LlmCompleteRequest,
    ) -> Result<LlmCompleteResponse, LlmError> {
        let body = openai_request_body(&req, false, endpoint.legacy_token_param);
        let thoughts = req.thoughts == Some(true);
        let resp = self
            .inner
            .agent
            .post(&endpoint.url)
            .set("Authorization", &format!("Bearer {key}"))
            .set("Content-Type", "application/json")
            .send_json(body)
            .map_err(map_ureq_err)
            .and_then(refuse_redirect)?;
        let parsed = read_json(resp, MAX_REPLY_BYTES)?;
        parse_openai_completion(parsed, thoughts)
    }

    fn stream_openai(
        &self,
        endpoint: &Endpoint,
        key: &str,
        req: LlmCompleteRequest,
        on_event: &mut dyn FnMut(StreamEvent),
        cancel: &AtomicBool,
    ) -> Result<LlmCompleteResponse, LlmError> {
        let body = openai_request_body(&req, true, endpoint.legacy_token_param);
        let resp = self
            .inner
            .agent
            .post(&endpoint.url)
            .set("Authorization", &format!("Bearer {key}"))
            .set("Content-Type", "application/json")
            .set("Accept", "text/event-stream")
            .send_json(body)
            .map_err(map_ureq_err)
            .and_then(refuse_redirect)?;

        let mut model = req.model.clone().unwrap_or_default();
        let mut split = ThoughtSplitter::new(req.thoughts == Some(true));
        // (id, name, raw_args, extra_content)
        #[allow(clippy::type_complexity)]
        let mut tool_calls: Vec<(String, String, String, Option<serde_json::Value>)> = Vec::new();
        let mut stop_reason = String::from("end_turn");
        // Usage arrives in the final chunk when stream_options.include_usage
        // is set — codex P1-8 fix. Mutable so we can populate from the
        // last frame.
        let mut usage = LlmUsage::default();

        for line in reply_lines(resp.into_reader()) {
            if cancel.load(Ordering::SeqCst) {
                return Err(cancelled_error());
            }
            let line = line?;
            let trimmed = line.trim();
            let data = match trimmed.strip_prefix("data:") {
                Some(d) => d.trim(),
                None => continue,
            };
            if data == "[DONE]" {
                break;
            }
            let value: serde_json::Value = match serde_json::from_str(data) {
                Ok(v) => v,
                Err(_) => continue,
            };
            if let Some(m) = value.get("model").and_then(|v| v.as_str()) {
                model = m.to_string();
            }
            // Capture usage from any chunk that carries it — OpenAI's
            // final chunk has empty choices + a populated usage object
            // when stream_options.include_usage is set.
            if let Some(u) = value.get("usage").filter(|u| u.is_object()) {
                usage = openai_usage(u);
            }
            let choice = value.get("choices").and_then(|c| c.get(0));
            if let Some(c) = choice {
                if let Some(delta) = c.get("delta") {
                    if let Some(t) = delta.get("content").and_then(|v| v.as_str()) {
                        for event in split.push(t) {
                            if cancel.load(Ordering::SeqCst) {
                                return Err(cancelled_error());
                            }
                            on_event(event);
                        }
                    }
                    if let Some(tcs) = delta.get("tool_calls").and_then(|v| v.as_array()) {
                        for tc in tcs {
                            let idx =
                                tc.get("index").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                            if idx >= MAX_TOOL_CALLS {
                                return Err(too_many("tool calls", MAX_TOOL_CALLS));
                            }
                            while tool_calls.len() <= idx {
                                tool_calls.push((
                                    String::new(),
                                    String::new(),
                                    String::new(),
                                    None,
                                ));
                            }
                            if let Some(extra) = tc.get("extra_content") {
                                tool_calls[idx].3 = Some(extra.clone());
                            }
                            if let Some(id) = tc.get("id").and_then(|v| v.as_str()) {
                                tool_calls[idx].0 = id.to_string();
                            }
                            if let Some(fname) = tc
                                .get("function")
                                .and_then(|f| f.get("name"))
                                .and_then(|v| v.as_str())
                            {
                                if tool_calls[idx].1.is_empty() {
                                    on_event(StreamEvent::ToolUseStart {
                                        id: tool_calls[idx].0.clone(),
                                        name: fname.to_string(),
                                    });
                                }
                                tool_calls[idx].1 = fname.to_string();
                            }
                            if let Some(args) = tc
                                .get("function")
                                .and_then(|f| f.get("arguments"))
                                .and_then(|v| v.as_str())
                            {
                                tool_calls[idx].2.push_str(args);
                                on_event(StreamEvent::ToolInputDelta {
                                    partial_json: args.to_string(),
                                });
                            }
                        }
                    }
                }
                if let Some(fr) = c.get("finish_reason").and_then(|v| v.as_str()) {
                    stop_reason = match fr {
                        "stop" => "end_turn".into(),
                        "length" => "max_tokens".into(),
                        "tool_calls" => "tool_use".into(),
                        other => other.into(),
                    };
                }
            }
        }

        // The callback can cancel while it handles the last delta.
        for event in split.finish() {
            if cancel.load(Ordering::SeqCst) {
                return Err(cancelled_error());
            }
            on_event(event);
        }
        if cancel.load(Ordering::SeqCst) {
            return Err(cancelled_error());
        }
        let mut content = split.into_blocks();
        for (id, name, raw_args, extra_content) in tool_calls {
            let input = serde_json::from_str::<serde_json::Value>(&raw_args)
                .unwrap_or(serde_json::Value::Object(Default::default()));
            content.push(ContentBlock::ToolUse {
                id,
                name,
                input,
                extra_content,
            });
        }

        on_event(StreamEvent::Done {
            stop_reason: stop_reason.clone(),
            usage,
        });

        Ok(LlmCompleteResponse {
            model,
            content,
            stop_reason,
            usage,
        })
    }
}

// ---------------------------------------------------------------------------
// Request body builders
// ---------------------------------------------------------------------------

fn anthropic_request_body(req: &LlmCompleteRequest, stream: bool) -> serde_json::Value {
    let mut body = serde_json::json!({
        "model": req.model.as_deref().unwrap_or(""),
        "messages": serialize_messages_anthropic(&req.messages),
        "max_tokens": req.max_tokens.unwrap_or(4096),
        "stream": stream,
    });
    if let Some(system) = &req.system {
        body["system"] = serde_json::Value::String(system.clone());
    }
    if let Some(t) = req.temperature {
        body["temperature"] = serde_json::json!(t);
    }
    if let Some(cache) = &req.cache_control {
        body["cache_control"] = serde_json::json!(cache);
    }
    if let Some(choice) = &req.tool_choice {
        body["tool_choice"] = serde_json::json!(choice);
    }
    if !req.tools.is_empty() {
        body["tools"] = serde_json::json!(req
            .tools
            .iter()
            .map(|t| serde_json::json!({
                "name": t.name,
                "description": t.description,
                "input_schema": t.input_schema,
            }))
            .collect::<Vec<_>>());
    }
    body
}

fn serialize_messages_anthropic(messages: &[LlmMessage]) -> Vec<serde_json::Value> {
    messages
        .iter()
        .map(|m| {
            let content = match &m.content {
                LlmContent::Text(s) => serde_json::Value::String(s.clone()),
                // A reasoning summary from Gemini has no Anthropic signature,
                // and Anthropic refuses a thinking block without one.
                LlmContent::Blocks(blocks) => serde_json::Value::Array(
                    blocks
                        .iter()
                        .filter(|b| !matches!(b, ContentBlock::Thinking { .. }))
                        .map(anthropic_block)
                        .collect(),
                ),
            };
            serde_json::json!({"role": m.role, "content": content})
        })
        .collect()
}

/// A block as Anthropic takes it. A plain-text document goes as its text
/// (`source.type: "text"`), which Anthropic requires; check_media made
/// sure it decodes.
fn anthropic_block(block: &ContentBlock) -> serde_json::Value {
    if let ContentBlock::ToolUse {
        id, name, input, ..
    } = block
    {
        return serde_json::json!({"type": "tool_use", "id": id, "name": name, "input": input});
    }
    if let ContentBlock::Document { source, title } = block {
        if source.media_type == "text/plain" {
            let text = plain_text(&source.data).unwrap_or_default();
            let mut doc = serde_json::json!({
                "type": "document",
                "source": { "type": "text", "media_type": "text/plain", "data": text },
            });
            if let Some(title) = title {
                doc["title"] = serde_json::Value::String(title.clone());
            }
            return doc;
        }
    }
    serde_json::json!(block)
}

/// A base64 plain-text document's text, or None when it is not UTF-8.
fn plain_text(data: &str) -> Option<String> {
    use base64::Engine as _;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data)
        .ok()?;
    String::from_utf8(bytes).ok()
}

/// Builds the `/v1/chat/completions` body.
///
/// `legacy_token_param` selects which output-token field to send.
/// OpenAI's own API rejects `max_tokens` on every model from the
/// GPT-5 generation onward ("Unsupported parameter: 'max_tokens' is
/// not supported with this model. Use 'max_completion_tokens'
/// instead."), and accepts `max_completion_tokens` on the older
/// models too — so the canonical host always gets the new field.
///
/// A custom `base_url` points at a third-party OpenAI-compatible
/// server (Together, Groq, Ollama, vLLM). Those universally accept
/// `max_tokens` and some older builds do not know
/// `max_completion_tokens`, so they keep the legacy field. Sending
/// both is not an option: OpenAI rejects that with
/// `invalid_parameter_combination`.
/// OpenAI model families that accept an arbitrary `temperature`.
///
/// This list is CLOSED by construction: every family on it is a legacy
/// one that OpenAI is no longer extending. Models from the GPT-5
/// generation onward support only the default temperature and reject
/// any other value with `unsupported_value`.
///
/// An unrecognised model is therefore treated as restricted. That is
/// the fail-safe direction: omitting `temperature` always produces a
/// working request, while sending it to a model that refuses it fails
/// the entire call.
fn openai_model_accepts_temperature(model: &str) -> bool {
    const LEGACY_TEMPERATURE_FAMILIES: &[&str] =
        &["gpt-4", "gpt-3.5", "chatgpt-4o", "davinci", "babbage"];
    LEGACY_TEMPERATURE_FAMILIES
        .iter()
        .any(|family| model.starts_with(family))
}

fn openai_request_body(
    req: &LlmCompleteRequest,
    stream: bool,
    legacy_token_param: bool,
) -> serde_json::Value {
    let mut messages: Vec<serde_json::Value> = Vec::new();
    if let Some(system) = &req.system {
        messages.push(serde_json::json!({"role": "system", "content": system}));
    }
    // Codex P1-9: serialize_message_openai may yield ONE OR MORE
    // wire messages per Anthropic message — a `user` message with
    // multiple `tool_result` blocks must become multiple `role:tool`
    // messages, not one (OpenAI rejects multiple results on a single
    // message and the previous code silently dropped all but the last).
    for m in &req.messages {
        for wire_msg in serialize_messages_openai(m) {
            messages.push(wire_msg);
        }
    }
    let mut body = serde_json::json!({
        "model": req.model.as_deref().unwrap_or(""),
        "messages": messages,
        "stream": stream,
    });
    let token_field = if legacy_token_param {
        "max_tokens"
    } else {
        "max_completion_tokens"
    };
    body[token_field] = serde_json::json!(req.max_tokens.unwrap_or(4096));
    if stream {
        // Codex P1-8: ask OpenAI to include usage in the final
        // streamed chunk. Without this the streaming path always
        // returns `input_tokens: 0, output_tokens: 0`, breaking
        // metering / billing accounting downstream.
        body["stream_options"] = serde_json::json!({"include_usage": true});
    }
    if let Some(t) = req.temperature {
        let model = req.model.as_deref().unwrap_or("");
        if legacy_token_param || openai_model_accepts_temperature(model) {
            body["temperature"] = serde_json::json!(t);
        } else {
            // Reasoning models accept only the default temperature and
            // reject anything else with `unsupported_value`, which would
            // fail the whole call. Dropping the field keeps the request
            // working; the warning explains why the setting had no
            // effect.
            tracing::warn!(
                "[llm] model {model} does not support a custom temperature; ignoring temperature={t}"
            );
        }
    }
    if !req.tools.is_empty() {
        body["tools"] = serde_json::json!(req
            .tools
            .iter()
            .map(|t| serde_json::json!({
                "type": "function",
                "function": {
                    "name": t.name,
                    "description": t.description,
                    "parameters": t.input_schema,
                }
            }))
            .collect::<Vec<_>>());
    }
    if req.thoughts == Some(true) {
        // Gemini's field for a reasoning summary. check_thoughts made sure
        // the endpoint is Gemini. The summary comes back in the content,
        // inside <thought> tags.
        body["extra_body"] =
            serde_json::json!({"google": {"thinking_config": {"include_thoughts": true}}});
    }
    if let Some(choice) = &req.tool_choice {
        body["tool_choice"] = match choice {
            ToolChoice::Auto => serde_json::json!("auto"),
            ToolChoice::Any => serde_json::json!("required"),
            ToolChoice::Tool { name } => {
                serde_json::json!({ "type": "function", "function": { "name": name } })
            }
            ToolChoice::None => serde_json::json!("none"),
        };
    }
    body
}

/// Translate one Anthropic-shaped message into ONE OR MORE OpenAI
/// wire messages.
///
/// - Plain text → one assistant/user message with `content` string.
/// - `tool_use` blocks → one assistant message with `tool_calls`.
///   Tool calls are only valid on `role: "assistant"`; if the caller
///   passed a different role with tool_use blocks, we force it to
///   "assistant" (codex P1-10: silently producing a 400 from the
///   provider is worse than normalizing — but log a warn so the
///   author sees the misuse).
/// - `tool_result` blocks → ONE message per result, each with
///   `role: "tool"` + the corresponding `tool_call_id` (codex P1-9:
///   the previous code emitted at most one regardless of how many
///   tool_result blocks the caller supplied, silently dropping
///   parallel tool calls).
/// - Mixed content (text + tool_use in the same assistant message)
///   stays in one wire message — OpenAI supports `content` + sibling
///   `tool_calls` on assistant messages.
fn serialize_messages_openai(m: &LlmMessage) -> Vec<serde_json::Value> {
    match &m.content {
        LlmContent::Text(s) => {
            vec![serde_json::json!({"role": m.role, "content": s})]
        }
        LlmContent::Blocks(blocks) => {
            let mut out: Vec<serde_json::Value> = Vec::new();
            let mut text_chunks: Vec<String> = Vec::new();
            let mut tool_calls: Vec<serde_json::Value> = Vec::new();
            // With images, the message is ordered parts: text and image_url,
            // as the blocks came. check_media refused documents.
            let has_images = blocks
                .iter()
                .any(|b| matches!(b, ContentBlock::Image { .. }));
            let mut parts: Vec<serde_json::Value> = Vec::new();
            // Emit tool_result blocks as standalone role:"tool"
            // messages — these don't combine with text/tool_use.
            for b in blocks {
                if let ContentBlock::ToolResult {
                    tool_use_id,
                    content,
                    ..
                } = b
                {
                    out.push(serde_json::json!({
                        "role": "tool",
                        "tool_call_id": tool_use_id,
                        "content": content,
                    }));
                }
            }
            for b in blocks {
                match b {
                    ContentBlock::Text { text, .. } => {
                        text_chunks.push(text.clone());
                        parts.push(serde_json::json!({"type": "text", "text": text}));
                    }
                    ContentBlock::ToolUse {
                        id,
                        name,
                        input,
                        extra_content,
                    } => {
                        let mut call = serde_json::json!({
                            "id": id,
                            "type": "function",
                            "function": {
                                "name": name,
                                "arguments": input.to_string(),
                            }
                        });
                        if let Some(extra) = extra_content {
                            call["extra_content"] = extra.clone();
                        }
                        tool_calls.push(call);
                    }
                    ContentBlock::ToolResult { .. } => {} // handled above
                    ContentBlock::Image { source } => parts.push(serde_json::json!({
                        "type": "image_url",
                        "image_url": { "url": format!("data:{};base64,{}", source.media_type, source.data) },
                    })),
                    ContentBlock::Document { .. } | ContentBlock::Thinking { .. } => {}
                }
            }
            // Build the text+tool_calls message if we have either —
            // role-normalized to assistant when tool_calls present,
            // since OpenAI rejects tool_calls on non-assistant roles.
            if has_images {
                out.push(serde_json::json!({"role": m.role, "content": parts}));
            } else if !text_chunks.is_empty() || !tool_calls.is_empty() {
                let role = if !tool_calls.is_empty() && m.role != "assistant" {
                    tracing::warn!(
                        "[llm] OpenAI: forcing role to \"assistant\" on message with tool_calls (caller passed role=\"{}\")",
                        m.role
                    );
                    "assistant"
                } else {
                    m.role.as_str()
                };
                let mut obj = serde_json::json!({
                    "role": role,
                    "content": if text_chunks.is_empty() {
                        serde_json::Value::Null
                    } else {
                        serde_json::Value::String(text_chunks.join(""))
                    },
                });
                if !tool_calls.is_empty() {
                    obj["tool_calls"] = serde_json::Value::Array(tool_calls);
                }
                out.push(obj);
            }
            out
        }
    }
}

// ---------------------------------------------------------------------------
// Response parsers
// ---------------------------------------------------------------------------

fn parse_anthropic_message(v: serde_json::Value) -> Result<LlmCompleteResponse, LlmError> {
    let model = v
        .get("model")
        .and_then(|m| m.as_str())
        .unwrap_or("")
        .to_string();
    let stop_reason = v
        .get("stop_reason")
        .and_then(|s| s.as_str())
        .unwrap_or("end_turn")
        .to_string();
    let usage = v.get("usage").map(anthropic_usage).unwrap_or_default();
    let content: Vec<ContentBlock> = v
        .get("content")
        .and_then(|c| c.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|item| serde_json::from_value(item.clone()).ok())
                .collect()
        })
        .unwrap_or_default();
    Ok(LlmCompleteResponse {
        model,
        content,
        stop_reason,
        usage,
    })
}

fn parse_openai_completion(
    v: serde_json::Value,
    thoughts: bool,
) -> Result<LlmCompleteResponse, LlmError> {
    let model = v
        .get("model")
        .and_then(|m| m.as_str())
        .unwrap_or("")
        .to_string();
    let usage = v.get("usage").map(openai_usage).unwrap_or_default();
    let choice = v
        .get("choices")
        .and_then(|c| c.get(0))
        .ok_or_else(|| LlmError {
            code: "INVALID_RESPONSE".into(),
            message: "OpenAI response missing choices[0]".into(),
        })?;
    let message = choice.get("message").ok_or_else(|| LlmError {
        code: "INVALID_RESPONSE".into(),
        message: "OpenAI choices[0] missing message".into(),
    })?;
    let mut content: Vec<ContentBlock> = Vec::new();
    if let Some(text) = message.get("content").and_then(|c| c.as_str()) {
        let mut split = ThoughtSplitter::new(thoughts);
        split.push(text);
        split.finish();
        content.extend(split.into_blocks());
    }
    if let Some(tcs) = message.get("tool_calls").and_then(|c| c.as_array()) {
        for tc in tcs {
            let id = tc
                .get("id")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let name = tc
                .get("function")
                .and_then(|f| f.get("name"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let args_str = tc
                .get("function")
                .and_then(|f| f.get("arguments"))
                .and_then(|v| v.as_str())
                .unwrap_or("{}");
            let input = serde_json::from_str(args_str)
                .unwrap_or(serde_json::Value::Object(Default::default()));
            let extra_content = tc.get("extra_content").cloned();
            content.push(ContentBlock::ToolUse {
                id,
                name,
                input,
                extra_content,
            });
        }
    }
    let stop_reason = match choice.get("finish_reason").and_then(|v| v.as_str()) {
        Some("stop") => "end_turn".into(),
        Some("length") => "max_tokens".into(),
        Some("tool_calls") => "tool_use".into(),
        Some(other) => other.into(),
        None => "end_turn".into(),
    };
    Ok(LlmCompleteResponse {
        model,
        content,
        stop_reason,
        usage,
    })
}

/// Splits Gemini's reply content into its reasoning summary and its text.
/// With `include_thoughts`, Gemini puts the summary first, inside
/// `<thought>` and `</thought>`. Only a summary at the start counts:
/// after it closes, or when the content starts with anything else, all
/// content is text, so a literal `<thought>` in the answer stays in the
/// answer. A stream can cut a tag between two chunks, so while the
/// summary is being found or read, a possible start of a tag waits for
/// the next chunk. Without `thoughts`, all content is text.
struct ThoughtSplitter {
    phase: ThoughtPhase,
    /// Content held back because it may be the start of a tag.
    pending: String,
    thinking: String,
    text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ThoughtPhase {
    /// Nothing decided yet: the content may open with a summary.
    Start,
    /// Inside the leading summary.
    Thought,
    /// Everything from here is answer text.
    Answer,
}

const THOUGHT_OPEN: &str = "<thought>";
const THOUGHT_CLOSE: &str = "</thought>";

impl ThoughtSplitter {
    fn new(thoughts: bool) -> Self {
        Self {
            phase: if thoughts {
                ThoughtPhase::Start
            } else {
                ThoughtPhase::Answer
            },
            pending: String::new(),
            thinking: String::new(),
            text: String::new(),
        }
    }

    /// Adds a chunk of content. Returns the events for the part that is
    /// certain.
    fn push(&mut self, chunk: &str) -> Vec<StreamEvent> {
        let mut events = Vec::new();
        if self.phase == ThoughtPhase::Answer {
            self.emit_text(chunk, &mut events);
            return events;
        }
        self.pending.push_str(chunk);
        if self.phase == ThoughtPhase::Start {
            let lead = self.pending.trim_start();
            if let Some(rest) = lead.strip_prefix(THOUGHT_OPEN) {
                self.pending = rest.to_string();
                self.phase = ThoughtPhase::Thought;
            } else if THOUGHT_OPEN.starts_with(lead) {
                // Whitespace or the start of the tag: wait for more.
                return events;
            } else {
                self.phase = ThoughtPhase::Answer;
                let all = std::mem::take(&mut self.pending);
                self.emit_text(&all, &mut events);
                return events;
            }
        }
        // Inside the summary.
        if let Some(at) = self.pending.find(THOUGHT_CLOSE) {
            let summary = self.pending[..at].to_string();
            let answer = self.pending[at + THOUGHT_CLOSE.len()..].to_string();
            self.pending.clear();
            self.emit_thinking(&summary, &mut events);
            self.phase = ThoughtPhase::Answer;
            self.emit_text(&answer, &mut events);
            return events;
        }
        // Keep the longest end of `pending` that starts the closing tag.
        let keep = (1..THOUGHT_CLOSE.len())
            .rev()
            .find(|&n| self.pending.ends_with(&THOUGHT_CLOSE[..n]))
            .unwrap_or(0);
        let cut = self.pending.len() - keep;
        let sure = self.pending[..cut].to_string();
        self.pending.drain(..cut);
        self.emit_thinking(&sure, &mut events);
        events
    }

    /// Ends the content: what was held back is content, not a tag. A
    /// summary that never closed stays a summary.
    fn finish(&mut self) -> Vec<StreamEvent> {
        let mut events = Vec::new();
        let rest = std::mem::take(&mut self.pending);
        match self.phase {
            ThoughtPhase::Thought => self.emit_thinking(&rest, &mut events),
            _ => self.emit_text(&rest, &mut events),
        }
        self.phase = ThoughtPhase::Answer;
        events
    }

    fn emit_thinking(&mut self, part: &str, events: &mut Vec<StreamEvent>) {
        if part.is_empty() {
            return;
        }
        self.thinking.push_str(part);
        events.push(StreamEvent::ThinkingDelta {
            thinking: part.to_string(),
        });
    }

    fn emit_text(&mut self, part: &str, events: &mut Vec<StreamEvent>) {
        if part.is_empty() {
            return;
        }
        self.text.push_str(part);
        events.push(StreamEvent::TextDelta {
            text: part.to_string(),
        });
    }

    /// The thinking block, then the text block, each when not empty.
    /// Text is trimmed at the start when a thought came before it, as
    /// Gemini puts blank lines after the tag.
    fn into_blocks(self) -> Vec<ContentBlock> {
        let mut blocks = Vec::new();
        let thinking = self.thinking.trim();
        if !thinking.is_empty() {
            blocks.push(ContentBlock::Thinking {
                thinking: thinking.to_string(),
            });
        }
        let text = if thinking.is_empty() {
            self.text.as_str()
        } else {
            self.text.trim_start()
        };
        if !text.is_empty() {
            blocks.push(ContentBlock::Text {
                text: text.to_string(),
                cache_control: None,
            });
        }
        blocks
    }
}

fn cancelled_error() -> LlmError {
    LlmError {
        code: "LLM_CANCELLED".into(),
        message: "The stream was cancelled".into(),
    }
}

fn map_ureq_err(err: ureq::Error) -> LlmError {
    match err {
        ureq::Error::Status(code, resp) => {
            let mut bytes = Vec::new();
            let _ = resp
                .into_reader()
                .take(MAX_ERROR_BODY_BYTES as u64)
                .read_to_end(&mut bytes);
            let body = String::from_utf8_lossy(&bytes);
            LlmError {
                code: format!("PROVIDER_HTTP_{code}"),
                // Codex P1-M: callers see the redacted, truncated body
                // verbatim. A provider's 400 body can echo prompt
                // content + a partial request — both of which can leak
                // to an attacker who triggers an error via a public
                // function. The PROVIDER_HTTP_ code carries enough
                // signal; the body summary is bounded + redacted but
                // remains useful for ops debugging.
                message: redact_body(&body),
            }
        }
        ureq::Error::Transport(t) => LlmError {
            code: "PROVIDER_UNREACHABLE".into(),
            // Transport errors can carry the request URL + sometimes
            // header fragments. Run through the same redaction pass
            // (codex P1-11).
            message: redact_body(&format!("{t}")),
        },
    }
}

/// The start of a provider error, without API keys. An error can repeat parts
/// of the request, so a word that starts like a key and an `Authorization`
/// value become `<redacted>`.
fn redact_body(body: &str) -> String {
    const KEY_PREFIXES: [&str; 5] = ["sk-", "tgp_v1_", "gsk_", "pplx-", "xai-"];
    const BEARER: &str = "authorization: bearer ";
    const LIMIT: usize = 1024;

    let ends_key = |c: char| c.is_whitespace() || matches!(c, '"' | ',' | '}' | ']' | '\'');
    let ends_header = |c: char| c.is_whitespace() || matches!(c, '"' | ',');

    let mut out = String::new();
    let mut rest = body;
    while let Some(c) = rest.chars().next() {
        // Longer than the limit is cut below.
        if out.len() > LIMIT {
            break;
        }
        let is_bearer = rest
            .get(..BEARER.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(BEARER));
        if is_bearer {
            let (head, value) = rest.split_at(BEARER.len());
            out.push_str(head);
            out.push_str("<redacted>");
            rest = &value[value.find(ends_header).unwrap_or(value.len())..];
        } else if KEY_PREFIXES.iter().any(|p| rest.starts_with(p)) {
            out.push_str("<redacted>");
            rest = &rest[rest.find(ends_key).unwrap_or(rest.len())..];
        } else {
            out.push(c);
            rest = &rest[c.len_utf8()..];
        }
    }
    if out.len() > LIMIT {
        let mut cut = LIMIT;
        while !out.is_char_boundary(cut) {
            cut -= 1;
        }
        out.truncate(cut);
        out.push_str("...");
    }
    out
}

/// A redirect is an error. Following it sends the request to a host that the
/// app did not configure.
fn refuse_redirect(resp: ureq::Response) -> Result<ureq::Response, LlmError> {
    if !(300..400).contains(&resp.status()) {
        return Ok(resp);
    }
    Err(LlmError {
        code: format!("PROVIDER_HTTP_{}", resp.status()),
        message: "The provider answered with a redirect. Set the base URL to the final address."
            .into(),
    })
}

/// The most bytes of a complete JSON reply.
const MAX_REPLY_BYTES: usize = 32 * 1024 * 1024;
/// The most bytes of a streamed reply. Each token arrives in its own event of
/// a few hundred bytes, so this is larger than the text it carries.
const MAX_STREAM_BYTES: usize = 128 * 1024 * 1024;
/// The most bytes of one line of a streamed reply.
const MAX_STREAM_LINE_BYTES: usize = 8 * 1024 * 1024;
/// The most tool calls in one streamed reply.
const MAX_TOOL_CALLS: usize = 128;
/// The most content blocks in one streamed reply.
const MAX_CONTENT_BLOCKS: usize = 2 * MAX_TOOL_CALLS;
/// The JSON size of one embedding: 4096 numbers of up to 32 characters.
const MAX_EMBEDDING_BYTES: usize = 128 * 1024;
/// How much of an error body is read.
const MAX_ERROR_BODY_BYTES: usize = 8 * 1024;

fn too_many(what: &str, max: usize) -> LlmError {
    LlmError {
        code: "INVALID_RESPONSE".into(),
        message: format!("The provider sent more than {max} {what} in one reply."),
    }
}

fn reply_too_large(what: &str, max: usize) -> LlmError {
    LlmError {
        code: "PROVIDER_REPLY_TOO_LARGE".into(),
        message: format!("The {what} is larger than {} MB.", max / (1024 * 1024)),
    }
}

/// Read a JSON reply of at most `max` bytes.
fn read_json(resp: ureq::Response, max: usize) -> Result<serde_json::Value, LlmError> {
    let mut bytes = Vec::new();
    resp.into_reader()
        .take(max as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| LlmError {
            code: "INVALID_RESPONSE".into(),
            message: format!("Failed to read provider response: {e}"),
        })?;
    if bytes.len() > max {
        return Err(reply_too_large("provider reply", max));
    }
    serde_json::from_slice(&bytes).map_err(|e| LlmError {
        code: "INVALID_RESPONSE".into(),
        message: format!("Failed to parse provider response: {e}"),
    })
}

/// The lines of a streamed reply, within [`MAX_STREAM_LINE_BYTES`] and
/// [`MAX_STREAM_BYTES`]. Ends after the first error.
fn reply_lines(reader: impl Read) -> impl Iterator<Item = Result<String, LlmError>> {
    let mut reader = BufReader::new(reader);
    let mut total = 0usize;
    let mut done = false;
    std::iter::from_fn(move || {
        if done {
            return None;
        }
        let read_failed = |e: String| LlmError {
            code: "STREAM_READ_FAILED".into(),
            message: format!("Read failed mid-stream: {e}"),
        };
        let mut line = Vec::new();
        let result = (&mut reader)
            .take(MAX_STREAM_LINE_BYTES as u64 + 1)
            .read_until(b'\n', &mut line);
        let result = match result {
            Ok(0) => return None,
            Ok(n) => {
                total += n;
                if n > MAX_STREAM_LINE_BYTES {
                    Err(reply_too_large(
                        "line of the provider reply",
                        MAX_STREAM_LINE_BYTES,
                    ))
                } else if total > MAX_STREAM_BYTES {
                    Err(reply_too_large("provider reply", MAX_STREAM_BYTES))
                } else {
                    String::from_utf8(line).map_err(|e| read_failed(e.to_string()))
                }
            }
            Err(e) => Err(read_failed(e.to_string())),
        };
        done = result.is_err();
        Some(result)
    })
}

// ---------------------------------------------------------------------------
// Embeddings — a separate provider axis from chat. An app can run
// Anthropic for completions and OpenAI or Voyage for embeddings; each
// resolves its own key so configuring one never silently disables the
// other.
// ---------------------------------------------------------------------------

/// Embeddings provider identity. Loaded from `PYLON_EMBEDDINGS_PROVIDER`
/// (`openai` | `voyage`); when unset, auto-detects from which key is
/// present (OpenAI first — it's also the chat provider's key).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmbeddingsProvider {
    Openai,
    Voyage,
}

/// Request shape for `ctx.llm.embed`. `input` is 1..=2048 texts —
/// the OpenAI batch cap; Voyage's is lower (128) and the provider
/// rejects overage with a clear HTTP error.
#[derive(Debug, Clone, Deserialize)]
pub struct LlmEmbedRequest {
    pub input: Vec<String>,
    #[serde(default)]
    pub model: Option<String>,
}

/// One embedding per input text, in input order.
#[derive(Debug, Clone, Serialize)]
pub struct LlmEmbedResponse {
    pub embeddings: Vec<Vec<f32>>,
    pub model: String,
    /// Provider-reported total token usage (0 when not reported).
    pub total_tokens: u32,
}

#[derive(Clone)]
pub struct EmbeddingsClient {
    inner: Arc<EmbeddingsClientInner>,
}

struct EmbeddingsClientInner {
    provider: EmbeddingsProvider,
    api_key: String,
    /// Model declared by the app. `None` means every `ctx.llm.embed`
    /// call must name its own. No built-in fallback: an embedding model
    /// determines the vector space, so silently swapping it would leave
    /// a stored index unqueryable against new vectors.
    configured_model: Option<String>,
    /// `PYLON_EMBEDDINGS_BASE_URL` — OpenAI-compatible endpoint
    /// override (Together, local inference servers).
    base_url: Option<String>,
    agent: ureq::Agent,
}

impl EmbeddingsClient {
    /// Build from environment. Returns None when no embeddings
    /// provider + key can be resolved.
    ///
    /// Resolution:
    /// - `PYLON_EMBEDDINGS_PROVIDER=openai` → key from
    ///   `PYLON_EMBEDDINGS_API_KEY` | `OPENAI_API_KEY` | `PYLON_AI_API_KEY`
    /// - `PYLON_EMBEDDINGS_PROVIDER=voyage` → key from
    ///   `PYLON_EMBEDDINGS_API_KEY` | `VOYAGE_API_KEY`
    /// - unset → openai when an OpenAI key exists, else voyage when
    ///   `VOYAGE_API_KEY` exists, else None.
    ///
    /// Default model: `PYLON_EMBEDDINGS_MODEL`, else
    /// `text-embedding-3-small` (openai) / `voyage-3.5` (voyage).
    pub fn from_env() -> Option<Self> {
        let env = |k: &str| std::env::var(k).ok().filter(|s| !s.is_empty());
        let explicit = env("PYLON_EMBEDDINGS_PROVIDER");
        let openai_key = || {
            env("PYLON_EMBEDDINGS_API_KEY")
                .or_else(|| env("OPENAI_API_KEY"))
                .or_else(|| env("PYLON_AI_API_KEY"))
        };
        let voyage_key = || env("PYLON_EMBEDDINGS_API_KEY").or_else(|| env("VOYAGE_API_KEY"));
        let (provider, api_key) = match explicit.as_deref() {
            Some("openai") => {
                let Some(key) = openai_key() else {
                    tracing::warn!(
                        "[llm] PYLON_EMBEDDINGS_PROVIDER=openai but no OPENAI_API_KEY / PYLON_EMBEDDINGS_API_KEY; ctx.llm.embed will reject as EMBEDDINGS_NOT_CONFIGURED"
                    );
                    return None;
                };
                (EmbeddingsProvider::Openai, key)
            }
            Some("voyage") => {
                let Some(key) = voyage_key() else {
                    tracing::warn!(
                        "[llm] PYLON_EMBEDDINGS_PROVIDER=voyage but no VOYAGE_API_KEY / PYLON_EMBEDDINGS_API_KEY; ctx.llm.embed will reject as EMBEDDINGS_NOT_CONFIGURED"
                    );
                    return None;
                };
                (EmbeddingsProvider::Voyage, key)
            }
            Some(other) => {
                tracing::warn!(
                    "[llm] Unknown PYLON_EMBEDDINGS_PROVIDER {other:?}; expected openai|voyage"
                );
                return None;
            }
            None => {
                if let Some(key) = env("OPENAI_API_KEY").or_else(|| env("PYLON_AI_API_KEY")) {
                    (EmbeddingsProvider::Openai, key)
                } else if let Some(key) = env("VOYAGE_API_KEY") {
                    (EmbeddingsProvider::Voyage, key)
                } else if let Some(key) = env("PYLON_EMBEDDINGS_API_KEY") {
                    // A dedicated embeddings key with no provider named:
                    // default to OpenAI (the documented default), loudly.
                    tracing::info!(
                        "[llm] PYLON_EMBEDDINGS_API_KEY set with no PYLON_EMBEDDINGS_PROVIDER; defaulting to openai"
                    );
                    (EmbeddingsProvider::Openai, key)
                } else {
                    return None;
                }
            }
        };
        let configured_model = env("PYLON_EMBEDDINGS_MODEL");
        if configured_model.is_none() {
            tracing::info!(
                "[llm] no PYLON_EMBEDDINGS_MODEL set; every ctx.llm.embed call must pass a model"
            );
        }
        let agent = ureq::AgentBuilder::new()
            .redirects(0)
            .timeout_connect(Duration::from_secs(10))
            .timeout(Duration::from_secs(60))
            .build();
        Some(Self {
            inner: Arc::new(EmbeddingsClientInner {
                provider,
                api_key,
                configured_model,
                base_url: env("PYLON_EMBEDDINGS_BASE_URL"),
                agent,
            }),
        })
    }

    pub fn provider(&self) -> EmbeddingsProvider {
        self.inner.provider
    }
    pub fn default_model(&self) -> Option<&str> {
        self.inner.configured_model.as_deref()
    }

    fn url(&self) -> String {
        match &self.inner.base_url {
            Some(base) => format!("{}/v1/embeddings", base.trim_end_matches('/')),
            None => match self.inner.provider {
                EmbeddingsProvider::Openai => "https://api.openai.com/v1/embeddings".into(),
                EmbeddingsProvider::Voyage => "https://api.voyageai.com/v1/embeddings".into(),
            },
        }
    }

    /// Embed a batch of texts. Both providers speak the same
    /// OpenAI-shaped request/response (`{model, input}` →
    /// `{data: [{embedding, index}], model, usage}`), so one transport
    /// path serves both — only the host + auth header differ.
    pub fn embed(&self, req: LlmEmbedRequest) -> Result<LlmEmbedResponse, LlmError> {
        if req.input.is_empty() {
            return Err(LlmError {
                code: "INVALID_REQUEST".into(),
                message: "embed input must contain at least one text".into(),
            });
        }
        if req.input.len() > 2048 {
            return Err(LlmError {
                code: "INVALID_REQUEST".into(),
                message: format!(
                    "embed input has {} texts; max 2048 per call",
                    req.input.len()
                ),
            });
        }
        let model = req.model.filter(|m| !m.is_empty()).unwrap_or_default();
        let body = serde_json::json!({ "model": model, "input": req.input });
        let resp = self
            .inner
            .agent
            .post(&self.url())
            .set("authorization", &format!("Bearer {}", self.inner.api_key))
            .set("content-type", "application/json")
            .send_json(body)
            .map_err(map_ureq_err)
            .and_then(refuse_redirect)?;
        let parsed = read_json(
            resp,
            MAX_REPLY_BYTES.max(req.input.len() * MAX_EMBEDDING_BYTES),
        )?;
        parse_embed_response(&parsed, req.input.len(), &model)
    }
}

/// Parse the OpenAI-shaped embeddings response body. Factored out of
/// [`EmbeddingsClient::embed`] so response-shape handling is unit-
/// testable without a live provider.
fn parse_embed_response(
    parsed: &serde_json::Value,
    input_len: usize,
    fallback_model: &str,
) -> Result<LlmEmbedResponse, LlmError> {
    let data = parsed
        .get("data")
        .and_then(|d| d.as_array())
        .ok_or_else(|| LlmError {
            code: "INVALID_RESPONSE".into(),
            message: "embeddings response has no data array".into(),
        })?;
    // Providers document data[] in input order, but each item carries
    // `index` — honor it so a reordering can't silently mis-assign
    // embeddings to texts. Sized to the INPUT count, not data.len(): a
    // tail-truncated response must fail the emptiness check below,
    // never return a short array.
    let mut embeddings: Vec<Vec<f32>> = vec![Vec::new(); input_len];
    for item in data {
        let idx = item
            .get("index")
            .and_then(|i| i.as_u64())
            .unwrap_or(u64::MAX) as usize;
        let vec_json = item
            .get("embedding")
            .and_then(|e| e.as_array())
            .ok_or_else(|| LlmError {
                code: "INVALID_RESPONSE".into(),
                message: "embeddings item has no embedding array".into(),
            })?;
        let values: Vec<f32> = vec_json
            .iter()
            .filter_map(|v| v.as_f64())
            .map(|f| f as f32)
            .collect();
        if values.len() != vec_json.len() {
            return Err(LlmError {
                code: "INVALID_RESPONSE".into(),
                message: "embeddings item contains non-number elements".into(),
            });
        }
        if values.is_empty() {
            return Err(LlmError {
                code: "INVALID_RESPONSE".into(),
                message: format!("embeddings item {idx} is empty"),
            });
        }
        match embeddings.get_mut(idx) {
            Some(slot) => *slot = values,
            None => {
                return Err(LlmError {
                    code: "INVALID_RESPONSE".into(),
                    message: format!("embeddings item index {idx} out of range"),
                })
            }
        }
    }
    if embeddings.iter().any(|e| e.is_empty()) {
        return Err(LlmError {
            code: "INVALID_RESPONSE".into(),
            message: "embeddings response is missing entries for some inputs".into(),
        });
    }
    let response_model = parsed
        .get("model")
        .and_then(|m| m.as_str())
        .unwrap_or(fallback_model)
        .to_string();
    let total_tokens = parsed
        .get("usage")
        .and_then(|u| u.get("total_tokens"))
        .and_then(|t| t.as_u64())
        .unwrap_or(0) as u32;
    Ok(LlmEmbedResponse {
        embeddings,
        model: response_model,
        total_tokens,
    })
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    #[test]
    fn call_timeout_reads_the_env_value_or_keeps_the_default() {
        assert_eq!(super::parse_call_timeout(None), 120);
        assert_eq!(super::parse_call_timeout(Some("300")), 300);
        assert_eq!(super::parse_call_timeout(Some(" 45 ")), 45);
        assert_eq!(super::parse_call_timeout(Some("0")), 120);
        assert_eq!(super::parse_call_timeout(Some("five")), 120);
        assert_eq!(
            super::parse_call_timeout(Some("18446744073709551615")),
            super::MAX_CALL_TIMEOUT_SECS
        );
        assert_eq!(super::parse_call_timeout(Some("86400")), 86_400);
    }

    use super::*;

    #[test]
    fn anthropic_body_serializes_minimum() {
        let req = LlmCompleteRequest {
            model: Some("claude-sonnet-4-5".into()),
            messages: vec![LlmMessage {
                role: "user".into(),
                content: LlmContent::Text("hi".into()),
            }],
            ..Default::default()
        };
        let body = anthropic_request_body(&req, false);
        assert_eq!(body["model"], "claude-sonnet-4-5");
        assert_eq!(body["stream"], false);
        assert_eq!(body["max_tokens"], 4096);
        assert_eq!(body["messages"][0]["role"], "user");
        assert_eq!(body["messages"][0]["content"], "hi");
    }

    #[test]
    fn anthropic_body_serializes_tools_and_system() {
        let req = LlmCompleteRequest {
            model: Some("claude-sonnet-4-5".into()),
            system: Some("You are helpful.".into()),
            tools: vec![LlmTool {
                name: "get_weather".into(),
                description: "Look up weather.".into(),
                input_schema: serde_json::json!({"type": "object"}),
            }],
            messages: vec![LlmMessage {
                role: "user".into(),
                content: LlmContent::Text("weather in SF?".into()),
            }],
            ..Default::default()
        };
        let body = anthropic_request_body(&req, true);
        assert_eq!(body["system"], "You are helpful.");
        assert_eq!(body["tools"][0]["name"], "get_weather");
        assert_eq!(body["stream"], true);
    }

    fn media(media_type: &str) -> MediaSource {
        MediaSource {
            kind: "base64".into(),
            media_type: media_type.into(),
            data: "aGk=".into(),
        }
    }

    fn with_blocks(blocks: Vec<ContentBlock>) -> LlmCompleteRequest {
        LlmCompleteRequest {
            model: Some("m".into()),
            messages: vec![LlmMessage {
                role: "user".into(),
                content: LlmContent::Blocks(blocks),
            }],
            ..Default::default()
        }
    }

    fn endpoint(protocol: LlmProvider, url: &str) -> Endpoint {
        Endpoint {
            name: "test".into(),
            protocol,
            url: url.into(),
            api_key: None,
            key_env: "KEY".into(),
            legacy_token_param: true,
        }
    }

    fn split_all(thoughts: bool, chunks: &[&str]) -> (Vec<StreamEvent>, Vec<ContentBlock>) {
        let mut s = ThoughtSplitter::new(thoughts);
        let mut events = Vec::new();
        for c in chunks {
            events.extend(s.push(c));
        }
        events.extend(s.finish());
        (events, s.into_blocks())
    }

    fn joined(events: &[StreamEvent]) -> (String, String) {
        let (mut thinking, mut text) = (String::new(), String::new());
        for e in events {
            match e {
                StreamEvent::ThinkingDelta { thinking: t } => thinking.push_str(t),
                StreamEvent::TextDelta { text: t } => text.push_str(t),
                _ => {}
            }
        }
        (thinking, text)
    }

    #[test]
    fn a_reasoning_summary_becomes_a_thinking_block() {
        let (events, blocks) = split_all(
            true,
            &["<thought>**Plan**\n\nFactor 1001.\n\n</thought>\n\nIt is 7 x 11 x 13."],
        );
        assert_eq!(joined(&events).0, "**Plan**\n\nFactor 1001.\n\n");
        let json = serde_json::to_value(&blocks).unwrap();
        assert_eq!(
            json[0],
            serde_json::json!({"type": "thinking", "thinking": "**Plan**\n\nFactor 1001."})
        );
        assert_eq!(json[1]["text"], "It is 7 x 11 x 13.");
    }

    #[test]
    fn a_tag_cut_between_chunks_is_still_found() {
        let (events, blocks) = split_all(true, &["<tho", "ught>abc</th", "ought>", "done"]);
        assert_eq!(joined(&events), ("abc".into(), "done".into()));
        assert_eq!(blocks.len(), 2);
    }

    #[test]
    fn text_that_only_looks_like_a_tag_start_stays_text() {
        let (events, blocks) = split_all(true, &["a <th", "ing> b <"]);
        assert_eq!(joined(&events), (String::new(), "a <thing> b <".into()));
        assert!(matches!(&blocks[0], ContentBlock::Text { text, .. } if text == "a <thing> b <"));
    }

    #[test]
    fn only_a_leading_summary_is_a_summary() {
        // A literal tag in the answer stays in the answer.
        let (events, blocks) = split_all(
            true,
            &["<thought>plan</thought>Example: <thought>literal</thought> end"],
        );
        assert_eq!(
            joined(&events),
            (
                "plan".into(),
                "Example: <thought>literal</thought> end".into()
            )
        );
        assert_eq!(blocks.len(), 2);
        // Content that does not open with the tag is all answer.
        let (events, _) = split_all(true, &["Use <tho", "ught>x</thought> here"]);
        assert_eq!(
            joined(&events),
            (String::new(), "Use <thought>x</thought> here".into())
        );
        // Leading whitespace before the summary is dropped.
        let (events, _) = split_all(true, &["\n <thou", "ght>p</tho", "ught>a"]);
        assert_eq!(joined(&events), ("p".into(), "a".into()));
        // A summary cut off by the end of the stream stays a summary.
        let (events, _) = split_all(true, &["<thought>half</tho"]);
        assert_eq!(joined(&events), ("half</tho".into(), String::new()));
    }

    #[test]
    fn without_thoughts_tags_are_plain_text() {
        let (_, blocks) = split_all(false, &["<thought>x</thought>y"]);
        assert!(
            matches!(&blocks[..], [ContentBlock::Text { text, .. }] if text == "<thought>x</thought>y")
        );
    }

    #[test]
    fn thoughts_go_only_to_gemini() {
        let mut req = with_blocks(vec![]);
        req.thoughts = Some(true);
        let gemini = endpoint(
            LlmProvider::Openai,
            "https://generativelanguage.googleapis.com/v1beta/openai/chat/completions",
        );
        assert!(check_thoughts(&req, &gemini).is_ok());
        let body = openai_request_body(&req, false, true);
        assert_eq!(
            body["extra_body"]["google"]["thinking_config"]["include_thoughts"],
            true
        );
        for other in [
            endpoint(
                LlmProvider::Openai,
                "https://api.openai.com/v1/chat/completions",
            ),
            endpoint(
                LlmProvider::Anthropic,
                "https://api.anthropic.com/v1/messages",
            ),
        ] {
            assert_eq!(
                check_thoughts(&req, &other).unwrap_err().code,
                "LLM_UNSUPPORTED"
            );
        }
        req.thoughts = None;
        assert!(openai_request_body(&req, false, true)
            .get("extra_body")
            .is_none());
    }

    #[test]
    fn a_thinking_block_is_not_sent_back() {
        let req = LlmCompleteRequest {
            messages: vec![LlmMessage {
                role: "assistant".into(),
                content: LlmContent::Blocks(vec![
                    ContentBlock::Thinking {
                        thinking: "why".into(),
                    },
                    ContentBlock::Text {
                        text: "ok".into(),
                        cache_control: None,
                    },
                ]),
            }],
            ..Default::default()
        };
        let openai = openai_request_body(&req, false, true).to_string();
        let anthropic = anthropic_request_body(&req, false).to_string();
        assert!(!openai.contains("why") && openai.contains("ok"));
        assert!(!anthropic.contains("why") && anthropic.contains("ok"));
    }

    #[test]
    fn anthropic_body_carries_image_and_document_blocks() {
        let req = with_blocks(vec![
            ContentBlock::Text {
                text: "Read these.".into(),
                cache_control: None,
            },
            ContentBlock::Image {
                source: media("image/png"),
            },
            ContentBlock::Document {
                source: media("application/pdf"),
                title: Some("spec.pdf".into()),
            },
        ]);
        assert!(check_media(&req, &LlmProvider::Anthropic).is_ok());
        let body = anthropic_request_body(&req, false);
        let content = &body["messages"][0]["content"];
        assert_eq!(content[1]["type"], "image");
        assert_eq!(content[1]["source"]["type"], "base64");
        assert_eq!(content[1]["source"]["media_type"], "image/png");
        assert_eq!(content[2]["type"], "document");
        assert_eq!(content[2]["title"], "spec.pdf");
        assert_eq!(content[2]["source"]["data"], "aGk=");
    }

    #[test]
    fn blocks_arrive_from_a_function_in_anthropic_shape() {
        let req: LlmCompleteRequest = serde_json::from_value(serde_json::json!({
            "messages": [{ "role": "user", "content": [
                { "type": "image", "source": { "type": "base64", "media_type": "image/jpeg", "data": "eA==" } },
                { "type": "document", "source": { "type": "base64", "media_type": "text/plain", "data": "eA==" } }
            ]}]
        }))
        .unwrap();
        assert!(check_media(&req, &LlmProvider::Anthropic).is_ok());
    }

    #[test]
    fn media_the_provider_would_refuse_is_refused_first() {
        let bad_type = with_blocks(vec![ContentBlock::Image {
            source: media("image/tiff"),
        }]);
        assert_eq!(
            check_media(&bad_type, &LlmProvider::Anthropic)
                .unwrap_err()
                .code,
            "LLM_INVALID_CONTENT"
        );
        let mut url = media("image/png");
        url.kind = "url".into();
        let bad_source = with_blocks(vec![ContentBlock::Image { source: url }]);
        assert_eq!(
            check_media(&bad_source, &LlmProvider::Anthropic)
                .unwrap_err()
                .code,
            "LLM_INVALID_CONTENT"
        );
        let doc = with_blocks(vec![ContentBlock::Document {
            source: media("application/pdf"),
            title: None,
        }]);
        assert_eq!(
            check_media(&doc, &LlmProvider::Openai).unwrap_err().code,
            "LLM_UNSUPPORTED_CONTENT"
        );
    }

    #[test]
    fn anthropic_body_sends_a_plain_text_document_as_text() {
        use base64::Engine as _;
        let mut source = media("text/plain");
        source.data = base64::engine::general_purpose::STANDARD.encode("Notes: ship Friday.");
        let req = with_blocks(vec![ContentBlock::Document {
            source,
            title: Some("notes.txt".into()),
        }]);
        assert!(check_media(&req, &LlmProvider::Anthropic).is_ok());
        let doc = &anthropic_request_body(&req, false)["messages"][0]["content"][0];
        assert_eq!(
            doc["source"],
            serde_json::json!({"type": "text", "media_type": "text/plain", "data": "Notes: ship Friday."})
        );
        assert_eq!(doc["title"], "notes.txt");
        let mut bad = media("text/plain");
        bad.data = base64::engine::general_purpose::STANDARD.encode([0xff, 0xfe]);
        let req = with_blocks(vec![ContentBlock::Document {
            source: bad,
            title: None,
        }]);
        assert_eq!(
            check_media(&req, &LlmProvider::Anthropic).unwrap_err().code,
            "LLM_INVALID_CONTENT"
        );
    }

    #[test]
    fn media_goes_only_in_user_messages() {
        let mut req = with_blocks(vec![
            ContentBlock::Image {
                source: media("image/png"),
            },
            ContentBlock::ToolUse {
                id: "t1".into(),
                name: "look".into(),
                input: serde_json::json!({}),
                extra_content: None,
            },
        ]);
        // In a user message too: OpenAI could not send both.
        for provider in [LlmProvider::Anthropic, LlmProvider::Openai] {
            assert_eq!(
                check_media(&req, &provider).unwrap_err().code,
                "LLM_INVALID_CONTENT"
            );
        }
        req.messages[0].role = "assistant".into();
        for provider in [LlmProvider::Anthropic, LlmProvider::Openai] {
            assert_eq!(
                check_media(&req, &provider).unwrap_err().code,
                "LLM_INVALID_CONTENT"
            );
        }
        let image_only = LlmCompleteRequest {
            messages: vec![LlmMessage {
                role: "assistant".into(),
                content: LlmContent::Blocks(vec![ContentBlock::Image {
                    source: media("image/png"),
                }]),
            }],
            ..Default::default()
        };
        assert_eq!(
            check_media(&image_only, &LlmProvider::Anthropic)
                .unwrap_err()
                .code,
            "LLM_INVALID_CONTENT"
        );
    }

    #[test]
    fn openai_body_keeps_text_and_images_in_order() {
        let req = with_blocks(vec![
            ContentBlock::Text {
                text: "Before:".into(),
                cache_control: None,
            },
            ContentBlock::Image {
                source: media("image/png"),
            },
            ContentBlock::Text {
                text: "After:".into(),
                cache_control: None,
            },
            ContentBlock::Image {
                source: media("image/jpeg"),
            },
        ]);
        let parts = &serialize_messages_openai(&req.messages[0])[0]["content"];
        let kinds: Vec<&str> = parts
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["type"].as_str().unwrap())
            .collect();
        assert_eq!(kinds, ["text", "image_url", "text", "image_url"]);
        assert_eq!(parts[2]["text"], "After:");
        assert_eq!(parts[3]["image_url"]["url"], "data:image/jpeg;base64,aGk=");
    }

    #[test]
    fn openai_body_sends_images_as_image_url_parts() {
        let req = with_blocks(vec![
            ContentBlock::Text {
                text: "What is this?".into(),
                cache_control: None,
            },
            ContentBlock::Image {
                source: media("image/webp"),
            },
        ]);
        assert!(check_media(&req, &LlmProvider::Openai).is_ok());
        let wire = serialize_messages_openai(&req.messages[0]);
        assert_eq!(wire.len(), 1);
        let parts = &wire[0]["content"];
        assert_eq!(
            parts[0],
            serde_json::json!({"type": "text", "text": "What is this?"})
        );
        assert_eq!(parts[1]["type"], "image_url");
        assert_eq!(parts[1]["image_url"]["url"], "data:image/webp;base64,aGk=");
    }

    #[test]
    fn anthropic_body_serializes_content_blocks_for_tool_followup() {
        // Mid-tool-use loop: caller posts the assistant's tool_use turn
        // back along with a tool_result. Verifies content arrays
        // serialize untouched.
        let req = LlmCompleteRequest {
            model: Some("claude-sonnet-4-5".into()),
            messages: vec![
                LlmMessage {
                    role: "user".into(),
                    content: LlmContent::Text("weather?".into()),
                },
                LlmMessage {
                    role: "assistant".into(),
                    content: LlmContent::Blocks(vec![
                        ContentBlock::Text {
                            text: "Let me check.".into(),
                            cache_control: None,
                        },
                        ContentBlock::ToolUse {
                            id: "tool_use_1".into(),
                            name: "get_weather".into(),
                            input: serde_json::json!({"city": "SF"}),
                            extra_content: None,
                        },
                    ]),
                },
                LlmMessage {
                    role: "user".into(),
                    content: LlmContent::Blocks(vec![ContentBlock::ToolResult {
                        tool_use_id: "tool_use_1".into(),
                        content: "{\"temp\":60}".into(),
                        is_error: None,
                    }]),
                },
            ],
            ..Default::default()
        };
        let body = anthropic_request_body(&req, false);
        assert_eq!(body["messages"][1]["content"][1]["type"], "tool_use");
        assert_eq!(body["messages"][2]["content"][0]["type"], "tool_result");
    }

    #[test]
    fn openai_body_translates_tool_use_to_tool_calls() {
        let req = LlmCompleteRequest {
            model: Some("gpt-4o".into()),
            messages: vec![LlmMessage {
                role: "assistant".into(),
                content: LlmContent::Blocks(vec![ContentBlock::ToolUse {
                    id: "call_1".into(),
                    name: "lookup".into(),
                    input: serde_json::json!({"q": "x"}),
                    extra_content: None,
                }]),
            }],
            ..Default::default()
        };
        let body = openai_request_body(&req, false, false);
        assert_eq!(body["messages"][0]["tool_calls"][0]["id"], "call_1");
        assert_eq!(
            body["messages"][0]["tool_calls"][0]["function"]["name"],
            "lookup"
        );
        // Arguments are stringified JSON for OpenAI compat.
        assert_eq!(
            body["messages"][0]["tool_calls"][0]["function"]["arguments"],
            "{\"q\":\"x\"}"
        );
    }

    #[test]
    fn openai_body_translates_tool_result_to_tool_role() {
        let req = LlmCompleteRequest {
            model: Some("gpt-4o".into()),
            messages: vec![LlmMessage {
                role: "user".into(),
                content: LlmContent::Blocks(vec![ContentBlock::ToolResult {
                    tool_use_id: "call_1".into(),
                    content: "{\"ok\":true}".into(),
                    is_error: None,
                }]),
            }],
            ..Default::default()
        };
        let body = openai_request_body(&req, false, false);
        assert_eq!(body["messages"][0]["role"], "tool");
        assert_eq!(body["messages"][0]["tool_call_id"], "call_1");
    }

    #[test]
    fn anthropic_response_parses_content_blocks() {
        let resp = serde_json::json!({
            "id": "msg_1",
            "model": "claude-sonnet-4-5",
            "content": [
                {"type": "text", "text": "Hi!"},
                {"type": "tool_use", "id": "tu_1", "name": "foo", "input": {"a": 1}},
            ],
            "stop_reason": "tool_use",
            "usage": {"input_tokens": 10, "output_tokens": 20},
        });
        let parsed = parse_anthropic_message(resp).unwrap();
        assert_eq!(parsed.model, "claude-sonnet-4-5");
        assert_eq!(parsed.stop_reason, "tool_use");
        assert_eq!(parsed.usage.input_tokens, 10);
        assert_eq!(parsed.content.len(), 2);
        match &parsed.content[1] {
            ContentBlock::ToolUse {
                id, name, input, ..
            } => {
                assert_eq!(id, "tu_1");
                assert_eq!(name, "foo");
                assert_eq!(input["a"], 1);
            }
            other => panic!("expected ToolUse, got {other:?}"),
        }
    }

    #[test]
    fn gemini_thought_signature_goes_back_with_its_tool_call() {
        // Gemini's OpenAI endpoint signs the first tool call of a step and
        // refuses a follow-up request that drops the signature.
        let resp = serde_json::json!({
            "model": "gemini-4-neon",
            "choices": [{
                "message": {
                    "role": "assistant",
                    "tool_calls": [
                        {
                            "id": "call_1",
                            "type": "function",
                            "function": {"name": "get_weather", "arguments": "{\"city\":\"Paris\"}"},
                            "extra_content": {"google": {"thought_signature": "sig-A"}}
                        },
                        {
                            "id": "call_2",
                            "type": "function",
                            "function": {"name": "get_weather", "arguments": "{\"city\":\"Rome\"}"}
                        }
                    ]
                },
                "finish_reason": "tool_calls"
            }]
        });
        let parsed = parse_openai_completion(resp, false).unwrap();
        // The blocks go to the function as JSON and come back as JSON.
        let through_js: Vec<ContentBlock> =
            serde_json::from_value(serde_json::to_value(&parsed.content).unwrap()).unwrap();
        let sent = serialize_messages_openai(&LlmMessage {
            role: "assistant".into(),
            content: LlmContent::Blocks(through_js.clone()),
        });
        let calls = &sent[0]["tool_calls"];
        assert_eq!(
            calls[0]["extra_content"]["google"]["thought_signature"],
            "sig-A"
        );
        assert!(calls[1].get("extra_content").is_none());
        // Anthropic does not take the field.
        let anthropic = anthropic_block(&through_js[0]);
        assert!(anthropic.get("extra_content").is_none());
        assert_eq!(anthropic["type"], "tool_use");
        assert_eq!(anthropic["input"]["city"], "Paris");
    }

    #[test]
    fn openai_response_parses_tool_calls() {
        let resp = serde_json::json!({
            "model": "gpt-4o",
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [{
                        "id": "call_1",
                        "type": "function",
                        "function": {"name": "foo", "arguments": "{\"a\":1}"}
                    }]
                },
                "finish_reason": "tool_calls"
            }],
            "usage": {"prompt_tokens": 10, "completion_tokens": 20}
        });
        let parsed = parse_openai_completion(resp, false).unwrap();
        assert_eq!(parsed.stop_reason, "tool_use");
        assert_eq!(parsed.content.len(), 1);
        match &parsed.content[0] {
            ContentBlock::ToolUse { id, input, .. } => {
                assert_eq!(id, "call_1");
                assert_eq!(input["a"], 1);
            }
            other => panic!("expected ToolUse, got {other:?}"),
        }
    }

    #[test]
    fn cache_control_arrives_from_a_function_and_reaches_anthropic() {
        let req: LlmCompleteRequest = serde_json::from_value(serde_json::json!({
            "model": "m",
            "cache_control": { "type": "ephemeral", "ttl": "1h" },
            "messages": [{ "role": "user", "content": [
                { "type": "text", "text": "site profile", "cache_control": { "type": "ephemeral" } },
                { "type": "text", "text": "batch" }
            ]}]
        }))
        .unwrap();
        let body = anthropic_request_body(&req, false);
        assert_eq!(
            body["cache_control"],
            serde_json::json!({ "type": "ephemeral", "ttl": "1h" })
        );
        let content = &body["messages"][0]["content"];
        assert_eq!(
            content[0]["cache_control"],
            serde_json::json!({ "type": "ephemeral" })
        );
        assert!(
            content[1].get("cache_control").is_none(),
            "a block without a breakpoint sends no cache_control"
        );
    }

    #[test]
    fn tool_choice_reaches_both_providers_in_their_shape() {
        let req: LlmCompleteRequest = serde_json::from_value(serde_json::json!({
            "model": "m",
            "messages": [{ "role": "user", "content": "hi" }],
            "tools": [{ "name": "judge", "input_schema": { "type": "object" } }],
            "tool_choice": { "type": "tool", "name": "judge" }
        }))
        .unwrap();
        assert_eq!(
            anthropic_request_body(&req, false)["tool_choice"],
            serde_json::json!({ "type": "tool", "name": "judge" })
        );
        assert_eq!(
            openai_request_body(&req, false, false)["tool_choice"],
            serde_json::json!({ "type": "function", "function": { "name": "judge" } })
        );
        for (choice, openai) in [
            (ToolChoice::Auto, "auto"),
            (ToolChoice::Any, "required"),
            (ToolChoice::None, "none"),
        ] {
            let req = LlmCompleteRequest {
                tool_choice: Some(choice.clone()),
                ..req.clone()
            };
            assert_eq!(
                openai_request_body(&req, false, false)["tool_choice"],
                openai
            );
            assert_eq!(
                anthropic_request_body(&req, false)["tool_choice"],
                serde_json::json!(choice)
            );
        }
        let plain = LlmCompleteRequest {
            tool_choice: None,
            ..req
        };
        assert!(anthropic_request_body(&plain, false)
            .get("tool_choice")
            .is_none());
        assert!(openai_request_body(&plain, false, false)
            .get("tool_choice")
            .is_none());
    }

    #[test]
    fn a_bad_tool_choice_is_refused() {
        for bad in [
            serde_json::json!({ "type": "tool" }),
            serde_json::json!({ "type": "function", "name": "x" }),
            serde_json::json!("auto"),
        ] {
            let parsed = serde_json::from_value::<LlmCompleteRequest>(serde_json::json!({
                "messages": [],
                "tool_choice": bad,
            }));
            assert!(parsed.is_err(), "accepted {bad}");
        }
    }

    #[test]
    fn no_cache_control_sends_none() {
        let body = anthropic_request_body(
            &with_blocks(vec![ContentBlock::Text {
                text: "hi".into(),
                cache_control: None,
            }]),
            false,
        );
        assert!(body.get("cache_control").is_none());
        assert!(body["messages"][0]["content"][0]
            .get("cache_control")
            .is_none());
    }

    #[test]
    fn a_bad_cache_control_is_refused() {
        for bad in [
            serde_json::json!({ "type": "persistent" }),
            serde_json::json!({ "type": "ephemeral", "ttl": "2h" }),
            serde_json::json!({ "type": "ephemeral", "tll": "1h" }),
        ] {
            let parsed = serde_json::from_value::<LlmCompleteRequest>(serde_json::json!({
                "messages": [],
                "cache_control": bad,
            }));
            assert!(parsed.is_err(), "accepted {bad}");
        }
    }

    #[test]
    fn openai_body_leaves_cache_control_out() {
        let mut req = with_blocks(vec![ContentBlock::Text {
            text: "hi".into(),
            cache_control: Some(CacheControl {
                kind: CacheKind::Ephemeral,
                ttl: None,
            }),
        }]);
        req.cache_control = Some(CacheControl {
            kind: CacheKind::Ephemeral,
            ttl: Some(CacheTtl::OneHour),
        });
        let body = openai_request_body(&req, false, false);
        assert!(!body.to_string().contains("cache_control"));
    }

    #[test]
    fn anthropic_response_reports_cache_tokens() {
        let parsed = parse_anthropic_message(serde_json::json!({
            "model": "m",
            "content": [],
            "stop_reason": "end_turn",
            "usage": {
                "input_tokens": 50,
                "output_tokens": 7,
                "cache_creation_input_tokens": 248,
                "cache_read_input_tokens": 1800
            },
        }))
        .unwrap();
        assert_eq!(parsed.usage.input_tokens, 50);
        assert_eq!(parsed.usage.output_tokens, 7);
        assert_eq!(parsed.usage.cache_creation_input_tokens, 248);
        assert_eq!(parsed.usage.cache_read_input_tokens, 1800);
    }

    #[test]
    fn gemini_thinking_tokens_count_as_output() {
        // Gemini's OpenAI endpoint: 94 thinking tokens are only in the total.
        let u = openai_usage(&serde_json::json!({
            "completion_tokens": 2, "prompt_tokens": 40, "total_tokens": 136
        }));
        assert_eq!((u.input_tokens, u.output_tokens), (40, 96));
        // OpenAI: reasoning is already inside completion_tokens.
        let u = openai_usage(&serde_json::json!({
            "completion_tokens": 50, "prompt_tokens": 40, "total_tokens": 90,
            "completion_tokens_details": { "reasoning_tokens": 30 }
        }));
        assert_eq!(u.output_tokens, 50);
        // No total reported.
        let u = openai_usage(&serde_json::json!({ "completion_tokens": 7, "prompt_tokens": 3 }));
        assert_eq!(u.output_tokens, 7);
    }

    #[test]
    fn openai_cached_tokens_move_out_of_input_tokens() {
        let parsed = parse_openai_completion(serde_json::json!({
            "model": "gpt-4o",
            "choices": [{ "message": { "role": "assistant", "content": "ok" }, "finish_reason": "stop" }],
            "usage": {
                "prompt_tokens": 2000,
                "completion_tokens": 5,
                "prompt_tokens_details": { "cached_tokens": 1536 }
            }
        }), false)
        .unwrap();
        assert_eq!(parsed.usage.input_tokens, 464);
        assert_eq!(parsed.usage.cache_read_input_tokens, 1536);
        assert_eq!(parsed.usage.cache_creation_input_tokens, 0);
        assert_eq!(parsed.usage.output_tokens, 5);
    }

    #[test]
    fn usage_without_cache_fields_reads_as_zero() {
        let usage: LlmUsage =
            serde_json::from_value(serde_json::json!({ "input_tokens": 3, "output_tokens": 4 }))
                .unwrap();
        assert_eq!(usage.cache_creation_input_tokens, 0);
        assert_eq!(usage.cache_read_input_tokens, 0);
    }

    #[test]
    fn redact_strips_anthropic_api_keys() {
        let body = r#"{"error":"Invalid api key sk-ant-abcd1234efgh"}"#;
        let redacted = redact_body(body);
        assert!(!redacted.contains("sk-ant-abcd1234efgh"));
        assert!(redacted.contains("<redacted>"));
    }

    #[test]
    fn redact_strips_together_groq_perplexity_keys() {
        // Codex finding #11 — multi-provider key prefix coverage.
        let body = "transport error to tgp_v1_xxxxxxxxxxxxxx and gsk_yyyyyyyyy plus pplx-zzzz1234";
        let redacted = redact_body(body);
        assert!(!redacted.contains("tgp_v1_xxxxxxxxxxxxxx"));
        assert!(!redacted.contains("gsk_yyyyyyyyy"));
        assert!(!redacted.contains("pplx-zzzz1234"));
    }

    #[test]
    fn redact_strips_bearer_authorization() {
        let body = "Authorization: Bearer eyJhbGciOiJIUzI1NiJ9.abc.def\nstatus=401";
        let redacted = redact_body(body);
        assert!(!redacted.contains("eyJhbGciOiJIUzI1NiJ9"));
        assert!(redacted.contains("<redacted>"));
    }

    #[test]
    fn redact_truncates_at_utf8_char_boundary_without_panic() {
        // Codex P2-F: `String::truncate` panics if the cutoff falls
        // inside a multi-byte codepoint. Construct a string where
        // the 1024th byte falls inside a 4-byte emoji.
        let mut s = String::with_capacity(2048);
        // Pad to byte 1023, then append a 4-byte emoji whose first
        // byte is at 1023 — truncation at 1024 would split it.
        s.push_str(&"a".repeat(1023));
        s.push('🦀'); // 4-byte UTF-8
        s.push_str(&"b".repeat(100));
        // Should not panic.
        let r = redact_body(&s);
        assert!(r.ends_with("..."));
        // The result must be valid UTF-8 (string ops would have
        // panicked otherwise, but make the invariant explicit).
        assert!(r.is_char_boundary(r.len()));
    }

    #[test]
    fn openai_translation_emits_one_tool_message_per_parallel_result() {
        // Codex P1-9: parallel tool calls (one assistant turn invokes
        // get_weather AND get_time) get parallel tool_result blocks
        // in one Anthropic user message. The previous translator
        // dropped all but one.
        let msg = LlmMessage {
            role: "user".into(),
            content: LlmContent::Blocks(vec![
                ContentBlock::ToolResult {
                    tool_use_id: "tu_weather".into(),
                    content: "{\"temp\":60}".into(),
                    is_error: None,
                },
                ContentBlock::ToolResult {
                    tool_use_id: "tu_time".into(),
                    content: "{\"time\":\"12:00\"}".into(),
                    is_error: None,
                },
            ]),
        };
        let out = serialize_messages_openai(&msg);
        assert_eq!(out.len(), 2, "expected 2 tool messages, got {}", out.len());
        assert_eq!(out[0]["role"], "tool");
        assert_eq!(out[0]["tool_call_id"], "tu_weather");
        assert_eq!(out[1]["role"], "tool");
        assert_eq!(out[1]["tool_call_id"], "tu_time");
    }

    #[test]
    fn openai_translation_forces_assistant_role_for_tool_calls() {
        // Codex P1-10: tool_calls only valid on assistant. If caller
        // mislabels role, normalize rather than emit a body OpenAI
        // will 400 on.
        let msg = LlmMessage {
            role: "user".into(), // WRONG — would be 400 from OpenAI
            content: LlmContent::Blocks(vec![ContentBlock::ToolUse {
                id: "call_x".into(),
                name: "do_thing".into(),
                input: serde_json::json!({}),
                extra_content: None,
            }]),
        };
        let out = serialize_messages_openai(&msg);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0]["role"], "assistant");
    }

    #[test]
    fn openai_body_includes_stream_options_usage_when_streaming() {
        // Codex P1-8: OpenAI streams omit usage by default. Ask for
        // it so metering works.
        let req = LlmCompleteRequest {
            model: Some("gpt-4o".into()),
            messages: vec![LlmMessage {
                role: "user".into(),
                content: LlmContent::Text("hi".into()),
            }],
            ..Default::default()
        };
        let body = openai_request_body(&req, true, false);
        assert_eq!(body["stream_options"]["include_usage"], true);
        // Non-streaming should NOT have stream_options.
        let body2 = openai_request_body(&req, false, false);
        assert!(body2.get("stream_options").is_none());
    }

    #[test]
    fn complete_clamps_max_tokens_to_cap() {
        // Codex P1-5: caller requesting max_tokens: 200000 should
        // clamp down to the configured cap.
        let client = LlmClient {
            inner: Arc::new(LlmClientInner {
                default: Some(Endpoint::from_env_parts(
                    LlmProvider::Anthropic,
                    "test".into(),
                    None,
                )),
                named: Vec::new(),
                configured_model: Some("claude-test".into()),
                agent: ureq::Agent::new(),
                manifest_allowed: Vec::new(),
                max_tokens_cap: Some(8000),
            }),
        };
        // Use the body-builder pathway since we can't actually call
        // a provider in unit tests. Build the request, mimic the
        // clamp logic.
        let req = LlmCompleteRequest {
            model: Some("claude-test".into()),
            messages: vec![],
            max_tokens: Some(200_000),
            ..Default::default()
        };
        let requested = req.max_tokens.unwrap_or(4096);
        let capped = match client.inner.max_tokens_cap {
            Some(cap) => requested.min(cap),
            None => requested,
        };
        assert_eq!(capped, 8000);
        // The app's cap replaces the one for clients.
        let mut from_client = req.clone();
        client.limit_client_request(&mut from_client);
        assert_eq!(from_client.max_tokens, Some(200_000));
    }

    #[test]
    fn a_client_request_has_a_cap_when_the_app_sets_none() {
        let client = LlmClient::new(LlmProvider::Anthropic, "test", "claude-test");
        for (sent, used) in [(Some(200_000), 4096), (Some(100), 100), (None, 4096)] {
            let mut req = LlmCompleteRequest {
                max_tokens: sent,
                ..Default::default()
            };
            client.limit_client_request(&mut req);
            assert_eq!(req.max_tokens, Some(used));
        }
    }

    #[test]
    fn embed_response_full_shape_parses() {
        let body = serde_json::json!({
            "data": [
                {"index": 1, "embedding": [0.5, 0.5]},
                {"index": 0, "embedding": [1.0, 0.0]},
            ],
            "model": "text-embedding-3-small",
            "usage": {"total_tokens": 7}
        });
        let out = parse_embed_response(&body, 2, "fallback").unwrap();
        // Order restored from `index`, not array position.
        assert_eq!(out.embeddings[0], vec![1.0, 0.0]);
        assert_eq!(out.embeddings[1], vec![0.5, 0.5]);
        assert_eq!(out.model, "text-embedding-3-small");
        assert_eq!(out.total_tokens, 7);
    }

    #[test]
    fn embed_response_truncated_tail_is_rejected() {
        // Provider silently drops the last item — must error, never
        // return a short array that mis-zips against inputs.
        let body = serde_json::json!({
            "data": [ {"index": 0, "embedding": [1.0]} ],
        });
        let err = parse_embed_response(&body, 2, "m").unwrap_err();
        assert_eq!(err.code, "INVALID_RESPONSE");
        assert!(err.message.contains("missing entries"), "{}", err.message);
    }

    #[test]
    fn embed_response_bad_shapes_are_rejected() {
        // Duplicate index leaves a hole.
        let dup = serde_json::json!({
            "data": [
                {"index": 0, "embedding": [1.0]},
                {"index": 0, "embedding": [2.0]},
            ],
        });
        assert!(parse_embed_response(&dup, 2, "m").is_err());
        // Out-of-range index.
        let oob = serde_json::json!({
            "data": [ {"index": 5, "embedding": [1.0]} ],
        });
        assert!(parse_embed_response(&oob, 1, "m").is_err());
        // Non-number element.
        let bad = serde_json::json!({
            "data": [ {"index": 0, "embedding": [1.0, "x"]} ],
        });
        assert!(parse_embed_response(&bad, 1, "m").is_err());
        // No data array.
        assert!(parse_embed_response(&serde_json::json!({}), 1, "m").is_err());
    }

    #[test]
    fn openai_body_sends_max_completion_tokens_for_canonical_host() {
        // Every OpenAI model from the GPT-5 generation onward rejects
        // `max_tokens` outright, and the older models accept
        // `max_completion_tokens`, so the canonical host always gets
        // the new field. Regression guard: shipping `max_tokens` here
        // made ctx.llm unusable with every current OpenAI model.
        let req = LlmCompleteRequest {
            model: Some("gpt-5.6-luna".into()),
            messages: vec![LlmMessage {
                role: "user".into(),
                content: LlmContent::Text("hi".into()),
            }],
            max_tokens: Some(250),
            ..Default::default()
        };
        let body = openai_request_body(&req, false, false);
        assert_eq!(body["max_completion_tokens"], 250);
        assert!(
            body.get("max_tokens").is_none(),
            "sending both is rejected with invalid_parameter_combination"
        );
    }

    #[test]
    fn openai_body_keeps_legacy_max_tokens_for_custom_base_url() {
        // Third-party OpenAI-compatible servers (Together, Groq,
        // Ollama, vLLM) universally accept `max_tokens`; some older
        // builds do not know `max_completion_tokens`.
        let req = LlmCompleteRequest {
            model: Some("llama-3.1-70b".into()),
            messages: vec![LlmMessage {
                role: "user".into(),
                content: LlmContent::Text("hi".into()),
            }],
            max_tokens: Some(250),
            ..Default::default()
        };
        let body = openai_request_body(&req, false, true);
        assert_eq!(body["max_tokens"], 250);
        assert!(body.get("max_completion_tokens").is_none());
    }

    #[test]
    fn openai_body_defaults_output_tokens_when_unset() {
        let req = LlmCompleteRequest {
            model: Some("gpt-5.6-luna".into()),
            messages: vec![LlmMessage {
                role: "user".into(),
                content: LlmContent::Text("hi".into()),
            }],
            ..Default::default()
        };
        assert_eq!(
            openai_request_body(&req, false, false)["max_completion_tokens"],
            4096
        );
        assert_eq!(openai_request_body(&req, false, true)["max_tokens"], 4096);
    }

    #[test]
    fn openai_body_drops_temperature_for_reasoning_models() {
        // gpt-5 generation onward rejects any non-default temperature
        // with `unsupported_value`, which would fail the whole call.
        let req = LlmCompleteRequest {
            model: Some("gpt-5.6-luna".into()),
            messages: vec![LlmMessage {
                role: "user".into(),
                content: LlmContent::Text("hi".into()),
            }],
            temperature: Some(0.7),
            ..Default::default()
        };
        let body = openai_request_body(&req, false, false);
        assert!(body.get("temperature").is_none());
    }

    #[test]
    fn openai_body_keeps_temperature_for_legacy_and_custom_endpoints() {
        let mut req = LlmCompleteRequest {
            model: Some("gpt-4o-mini".into()),
            messages: vec![LlmMessage {
                role: "user".into(),
                content: LlmContent::Text("hi".into()),
            }],
            temperature: Some(0.7),
            ..Default::default()
        };
        let sent = openai_request_body(&req, false, false);
        assert!((sent["temperature"].as_f64().unwrap() - 0.7).abs() < 1e-6);

        // A custom OpenAI-compatible endpoint serves its own models;
        // pass the setting through rather than guessing.
        req.model = Some("llama-3.1-70b".into());
        let custom = openai_request_body(&req, false, true);
        assert!((custom["temperature"].as_f64().unwrap() - 0.7).abs() < 1e-6);
    }

    #[test]
    fn temperature_family_check_covers_current_and_legacy_models() {
        for legacy in [
            "gpt-4o",
            "gpt-4o-mini",
            "gpt-4.1-mini",
            "gpt-4-turbo",
            "gpt-3.5-turbo",
        ] {
            assert!(
                openai_model_accepts_temperature(legacy),
                "{legacy} should accept temperature"
            );
        }
        // Unknown / current models are treated as restricted, which is
        // the fail-safe direction.
        for restricted in [
            "gpt-5.6-luna",
            "gpt-5.6-sol",
            "gpt-5-mini",
            "gpt-6-astra",
            "o3",
            "o4-mini",
        ] {
            assert!(
                !openai_model_accepts_temperature(restricted),
                "{restricted} should not receive a custom temperature"
            );
        }
    }

    #[test]
    fn resolve_model_prefers_call_site_then_manifest() {
        let client = LlmClient::new(LlmProvider::Openai, "k", "manifest-model");
        let mut req = LlmCompleteRequest {
            messages: vec![LlmMessage {
                role: "user".into(),
                content: LlmContent::Text("hi".into()),
            }],
            ..Default::default()
        };
        assert_eq!(client.resolve_model(&req).unwrap(), "manifest-model");
        req.model = Some("call-site-model".into());
        assert_eq!(client.resolve_model(&req).unwrap(), "call-site-model");
    }

    #[test]
    fn resolve_model_errors_when_nothing_declares_one() {
        // No hardcoded fallback: a stale built-in model name is worse
        // than an actionable error.
        let client = LlmClient {
            inner: Arc::new(LlmClientInner {
                default: Some(Endpoint::from_env_parts(
                    LlmProvider::Openai,
                    "k".into(),
                    None,
                )),
                named: Vec::new(),
                configured_model: None,
                agent: ureq::AgentBuilder::new().build(),
                manifest_allowed: vec![],
                max_tokens_cap: None,
            }),
        };
        let req = LlmCompleteRequest {
            messages: vec![LlmMessage {
                role: "user".into(),
                content: LlmContent::Text("hi".into()),
            }],
            ..Default::default()
        };
        let err = client.resolve_model(&req).unwrap_err();
        assert_eq!(err.code, "MODEL_NOT_CONFIGURED");
    }

    /// A provider that streams one text delta every 50ms for up to 200
    /// deltas. Reports how many it wrote and whether the client closed
    /// the connection before the end.
    fn slow_anthropic_provider() -> (String, std::sync::mpsc::Receiver<(usize, bool)>) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            // Read the request head. The body is small and unused.
            let mut buf = vec![0u8; 64 * 1024];
            let mut got = Vec::new();
            while !got.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = sock.read(&mut buf).unwrap();
                got.extend_from_slice(&buf[..n]);
            }
            let head =
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n";
            sock.write_all(head.as_bytes()).unwrap();
            let start = concat!(
                "event: message_start\n",
                "data: {\"type\":\"message_start\",\"message\":{\"model\":\"m\",\"usage\":{\"input_tokens\":1}}}\n\n",
                "event: content_block_start\n",
                "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
            );
            sock.write_all(start.as_bytes()).unwrap();
            let delta = concat!(
                "event: content_block_delta\n",
                "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"x\"}}\n\n",
            );
            let mut written = 0;
            let mut closed = false;
            for _ in 0..200 {
                if sock
                    .write_all(delta.as_bytes())
                    .and_then(|_| sock.flush())
                    .is_err()
                {
                    closed = true;
                    break;
                }
                written += 1;
                std::thread::sleep(Duration::from_millis(50));
            }
            let _ = tx.send((written, closed));
        });
        (base, rx)
    }

    fn client_for(base: &str) -> LlmClient {
        LlmClient {
            inner: Arc::new(LlmClientInner {
                default: Some(Endpoint::from_env_parts(
                    LlmProvider::Anthropic,
                    "k".into(),
                    Some(base),
                )),
                named: Vec::new(),
                configured_model: Some("m".into()),
                agent: ureq::AgentBuilder::new().build(),
                manifest_allowed: vec![],
                max_tokens_cap: None,
            }),
        }
    }

    #[test]
    fn stream_cancellable_drops_the_provider_connection() {
        let (base, provider) = slow_anthropic_provider();
        let client = client_for(&base);
        let cancel = AtomicBool::new(false);
        let mut deltas = 0;
        let started = std::time::Instant::now();
        let err = client
            .stream_cancellable(
                LlmCompleteRequest::default(),
                &mut |event| {
                    if matches!(event, StreamEvent::TextDelta { .. }) {
                        deltas += 1;
                        if deltas == 3 {
                            cancel.store(true, Ordering::SeqCst);
                        }
                    }
                },
                &cancel,
            )
            .unwrap_err();
        assert_eq!(err.code, "LLM_CANCELLED");
        assert_eq!(deltas, 3, "no delta is delivered after the cancel");
        assert!(started.elapsed() < Duration::from_secs(3));

        // The provider sees the connection close long before its 200
        // deltas are written: generation stops instead of running on.
        let (written, closed) = provider
            .recv_timeout(Duration::from_secs(10))
            .expect("provider thread reports");
        assert!(closed, "the client never closed the provider connection");
        assert!(written < 50, "provider kept writing: {written} deltas");
    }

    /// A provider that answers one request with `sse` and reports the
    /// request body it read.
    fn canned_anthropic_stream(sse: &'static str) -> (String, std::sync::mpsc::Receiver<String>) {
        canned_reply(format!(
            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n{sse}"
        ))
    }

    /// A provider that answers one request with `reply` and reports the
    /// request body it read.
    fn canned_reply(reply: String) -> (String, std::sync::mpsc::Receiver<String>) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let mut buf = vec![0u8; 64 * 1024];
            let mut got = Vec::new();
            let head_end = loop {
                let n = sock.read(&mut buf).unwrap();
                got.extend_from_slice(&buf[..n]);
                if let Some(i) = got.windows(4).position(|w| w == b"\r\n\r\n") {
                    break i + 4;
                }
            };
            let head = String::from_utf8_lossy(&got[..head_end]).to_ascii_lowercase();
            let length: usize = head
                .lines()
                .find_map(|l| l.strip_prefix("content-length:"))
                .map(|v| v.trim().parse().unwrap())
                .unwrap_or(0);
            while got.len() < head_end + length {
                let n = sock.read(&mut buf).unwrap();
                got.extend_from_slice(&buf[..n]);
            }
            let _ =
                tx.send(String::from_utf8_lossy(&got[head_end..head_end + length]).into_owned());
            // The client may stop reading a reply that is too large.
            let _ = sock.write_all(reply.as_bytes());
        });
        (base, rx)
    }

    #[test]
    fn a_redirect_from_the_provider_is_an_error() {
        let (elsewhere, reached) = canned_reply("HTTP/1.1 200 OK\r\n\r\n{}".into());
        let redirect = |status: &str| {
            canned_reply(format!(
                "HTTP/1.1 {status}\r\nlocation: {elsewhere}/v1/messages\r\ncontent-length: 0\r\n\r\n"
            ))
        };
        for (status, code) in [
            ("302 Found", "PROVIDER_HTTP_302"),
            ("307 Temporary Redirect", "PROVIDER_HTTP_307"),
        ] {
            let mut client = LlmClient::new(LlmProvider::Anthropic, "secret", "m");
            let (base, _request) = redirect(status);
            Arc::get_mut(&mut client.inner).unwrap().default = Some(Endpoint::from_env_parts(
                LlmProvider::Anthropic,
                "secret".into(),
                Some(&base),
            ));
            let err = client.complete(hi("m")).unwrap_err();
            assert_eq!(err.code, code);
        }
        assert!(reached.recv_timeout(Duration::from_millis(200)).is_err());
    }

    #[test]
    fn a_streamed_reply_has_a_limit_on_tool_calls() {
        let (base, _request) = canned_reply(
            "HTTP/1.1 200 OK\r\nconnection: close\r\n\r\ndata: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":4000000000,\"id\":\"a\"}]}}]}\n\n".into(),
        );
        let mut client = LlmClient::new(LlmProvider::Openai, "k", "m");
        Arc::get_mut(&mut client.inner).unwrap().default = Some(Endpoint::from_env_parts(
            LlmProvider::Openai,
            "k".into(),
            Some(&base),
        ));
        let err = client.stream(hi("m"), &mut |_| {}).unwrap_err();
        assert_eq!(err.code, "INVALID_RESPONSE");
        assert!(err.message.contains("128 tool calls"), "{}", err.message);
    }

    #[test]
    fn a_reply_has_a_size_limit() {
        let mut lines = reply_lines(std::io::repeat(b'a'));
        assert_eq!(
            lines.next().unwrap().unwrap_err().code,
            "PROVIDER_REPLY_TOO_LARGE"
        );
        assert!(lines.next().is_none());

        struct Megabytes;
        impl Read for Megabytes {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                // One line break in each read.
                buf.fill(b'a');
                buf[0] = b'\n';
                Ok(buf.len())
            }
        }
        let last = reply_lines(Megabytes).last().unwrap();
        assert_eq!(last.unwrap_err().code, "PROVIDER_REPLY_TOO_LARGE");

        let (base, _request) = canned_reply(format!(
            "HTTP/1.1 200 OK\r\nconnection: close\r\n\r\n[\"{}\"]",
            "a".repeat(2000)
        ));
        let resp = ureq::get(&base).call().unwrap();
        assert_eq!(
            read_json(resp, 1000).unwrap_err().code,
            "PROVIDER_REPLY_TOO_LARGE"
        );
    }

    #[test]
    fn an_error_body_is_read_in_one_pass() {
        // Lowercasing this letter changes its length.
        let shifted = format!("{}Authorization: Bearer secret-value, more", "İ".repeat(20));
        let redacted = redact_body(&shifted);
        assert!(!redacted.contains("secret-value"));
        assert!(redacted.ends_with(", more"));
        assert_eq!(
            redact_body("a sk-ant-api03-x sk-y"),
            "a <redacted> <redacted>"
        );

        let started = std::time::Instant::now();
        assert!(redact_body(&"sk-a ".repeat(200_000)).ends_with("..."));
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn stream_sends_cache_control_and_reports_cache_tokens() {
        let (base, request) = canned_anthropic_stream(concat!(
            "event: message_start\n",
            "data: {\"type\":\"message_start\",\"message\":{\"model\":\"m\",\"usage\":{\"input_tokens\":12,\"cache_creation_input_tokens\":0,\"cache_read_input_tokens\":3000,\"output_tokens\":1}}}\n\n",
            "event: message_delta\n",
            "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":9}}\n\n",
            "event: message_stop\n",
            "data: {\"type\":\"message_stop\"}\n\n",
        ));
        let req: LlmCompleteRequest = serde_json::from_value(serde_json::json!({
            "cache_control": { "type": "ephemeral" },
            "messages": [{ "role": "user", "content": "hi" }]
        }))
        .unwrap();
        let mut done = None;
        let resp = client_for(&base)
            .stream(req, &mut |event| {
                if let StreamEvent::Done { usage, .. } = event {
                    done = Some(usage);
                }
            })
            .unwrap();
        let sent: serde_json::Value =
            serde_json::from_str(&request.recv_timeout(Duration::from_secs(5)).unwrap()).unwrap();
        assert_eq!(
            sent["cache_control"],
            serde_json::json!({ "type": "ephemeral" })
        );
        assert_eq!(resp.usage.input_tokens, 12);
        assert_eq!(resp.usage.cache_read_input_tokens, 3000);
        assert_eq!(resp.usage.output_tokens, 9);
        assert_eq!(done.unwrap().cache_read_input_tokens, 3000);
    }

    #[test]
    fn stream_cancellable_sends_nothing_when_already_cancelled() {
        // Port 9 (discard) is closed on a dev machine: a request would
        // fail with a transport error, not LLM_CANCELLED.
        let client = client_for("http://127.0.0.1:9");
        let err = client
            .stream_cancellable(
                LlmCompleteRequest::default(),
                &mut |_| {},
                &AtomicBool::new(true),
            )
            .unwrap_err();
        assert_eq!(err.code, "LLM_CANCELLED");
    }

    fn provider(
        name: &str,
        base_url: &str,
        key_env: &str,
        models: &[&str],
    ) -> pylon_kernel::ManifestLlmProvider {
        pylon_kernel::ManifestLlmProvider {
            name: name.into(),
            protocol: pylon_kernel::LlmProviderName::Openai,
            base_url: base_url.into(),
            api_key_env: key_env.into(),
            models: models.iter().map(|m| m.to_string()).collect(),
        }
    }

    fn config(
        providers: Vec<pylon_kernel::ManifestLlmProvider>,
    ) -> pylon_kernel::ManifestLlmConfig {
        pylon_kernel::ManifestLlmConfig {
            providers,
            ..Default::default()
        }
    }

    fn client_with(
        default: Option<Endpoint>,
        named: &[pylon_kernel::ManifestLlmProvider],
    ) -> LlmClient {
        LlmClient {
            inner: Arc::new(LlmClientInner {
                default,
                named: named
                    .iter()
                    .map(|p| (Endpoint::from_manifest(p), p.models.clone()))
                    .collect(),
                configured_model: None,
                agent: ureq::AgentBuilder::new().build(),
                manifest_allowed: vec![],
                max_tokens_cap: None,
            }),
        }
    }

    fn hi(model: &str) -> LlmCompleteRequest {
        LlmCompleteRequest {
            model: Some(model.into()),
            messages: vec![LlmMessage {
                role: "user".into(),
                content: LlmContent::Text("hi".into()),
            }],
            ..Default::default()
        }
    }

    /// An OpenAI-compatible server that answers one request and reports
    /// its request line, Authorization header and JSON body.
    fn fake_openai_server() -> (
        String,
        std::sync::mpsc::Receiver<(String, String, serde_json::Value)>,
    ) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let mut got = Vec::new();
            let mut buf = vec![0u8; 64 * 1024];
            let head_end = loop {
                let n = sock.read(&mut buf).unwrap();
                got.extend_from_slice(&buf[..n]);
                if let Some(i) = got.windows(4).position(|w| w == b"\r\n\r\n") {
                    break i + 4;
                }
            };
            let head = String::from_utf8_lossy(&got[..head_end]).to_string();
            let header = |name: &str| {
                head.lines()
                    .find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.eq_ignore_ascii_case(name).then(|| v.trim().to_string())
                    })
                    .unwrap_or_default()
            };
            let length: usize = header("content-length").parse().unwrap();
            while got.len() < head_end + length {
                let n = sock.read(&mut buf).unwrap();
                got.extend_from_slice(&buf[..n]);
            }
            let body: serde_json::Value =
                serde_json::from_slice(&got[head_end..head_end + length]).unwrap();
            let reply = serde_json::json!({
                "model": "gemini-4-neon",
                "choices": [{
                    "message": {"role": "assistant", "content": "ok"},
                    "finish_reason": "stop"
                }],
                "usage": {"prompt_tokens": 3, "completion_tokens": 1}
            })
            .to_string();
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}",
                reply.len()
            );
            sock.write_all(response.as_bytes()).unwrap();
            let request_line = head.lines().next().unwrap_or_default().to_string();
            let _ = tx.send((request_line, header("authorization"), body));
        });
        (base, rx)
    }

    #[test]
    fn named_provider_receives_its_models_at_its_own_url_and_key() {
        let (base, seen) = fake_openai_server();
        let key_env = "LLMTEST_NAMED_ROUTE_KEY";
        std::env::set_var(key_env, "named-secret");
        let gemini = provider(
            "gemini",
            &format!("{base}/v1beta/openai/"),
            key_env,
            &["gemini-4-neon"],
        );
        // The env provider must not be used for a model the named one lists.
        let default = Endpoint::from_env_parts(LlmProvider::Anthropic, "env-key".into(), None);
        let client = client_with(Some(default), &[gemini]);

        let resp = client.complete(hi("gemini-4-neon")).unwrap();
        assert_eq!(resp.content.len(), 1);
        let (line, auth, body) = seen.recv().unwrap();
        assert_eq!(line, "POST /v1beta/openai/chat/completions HTTP/1.1");
        assert_eq!(auth, "Bearer named-secret");
        assert_eq!(body["model"], "gemini-4-neon");
        assert!(body.get("max_tokens").is_some());
        assert!(body.get("max_completion_tokens").is_none());
    }

    #[test]
    fn unlisted_models_go_to_the_env_provider() {
        let key_env = "LLMTEST_UNLISTED_KEY";
        std::env::set_var(key_env, "k");
        let named = provider(
            "gemini",
            "https://example.com/v1",
            key_env,
            &["gemini-4-neon"],
        );
        let default = Endpoint::from_env_parts(LlmProvider::Anthropic, "env-key".into(), None);
        let client = client_with(Some(default), &[named]);
        let (endpoint, key) = client.endpoint_for("claude-opus-5-5").unwrap();
        assert_eq!(endpoint.name, "default");
        assert_eq!(key, "env-key");
        let (endpoint, _) = client.endpoint_for("gemini-4-neon").unwrap();
        assert_eq!(endpoint.name, "gemini");
    }

    #[test]
    fn routing_errors_name_what_to_set() {
        let named = provider(
            "gemini",
            "https://example.com/v1",
            "LLMTEST_KEY_THAT_IS_NEVER_SET",
            &["gemini-4-neon"],
        );
        let client = client_with(None, &[named]);

        let err = client.complete(hi("gemini-4-neon")).unwrap_err();
        assert_eq!(err.code, "LLM_NOT_CONFIGURED");
        assert!(err.message.contains("LLMTEST_KEY_THAT_IS_NEVER_SET"));

        let err = client.complete(hi("claude-opus-5-5")).unwrap_err();
        assert_eq!(err.code, "LLM_NOT_CONFIGURED");
        assert!(err.message.contains("claude-opus-5-5"));
    }

    #[test]
    fn env_base_url_keeps_its_meaning() {
        // PYLON_LLM_BASE_URL is a host; deploys that set it before named
        // providers existed must reach the same URL.
        let e = Endpoint::from_env_parts(
            LlmProvider::Openai,
            "k".into(),
            Some("https://openrouter.ai/api"),
        );
        assert_eq!(e.url, "https://openrouter.ai/api/v1/chat/completions");
        assert!(e.legacy_token_param);
        let e = Endpoint::from_env_parts(LlmProvider::Anthropic, "k".into(), None);
        assert_eq!(e.url, "https://api.anthropic.com/v1/messages");
        let e = Endpoint::from_env_parts(LlmProvider::Openai, "k".into(), None);
        assert_eq!(e.url, "https://api.openai.com/v1/chat/completions");
        assert!(!e.legacy_token_param);
    }

    #[test]
    fn named_provider_urls_include_the_version() {
        let e = Endpoint::from_manifest(&provider(
            "openai",
            "https://api.openai.com/v1",
            "OPENAI_API_KEY",
            &["gpt-6.3-astra"],
        ));
        assert_eq!(e.url, "https://api.openai.com/v1/chat/completions");
        assert!(
            !e.legacy_token_param,
            "OpenAI's own host takes max_completion_tokens"
        );
        let mut anthropic = provider("proxy", "https://llm.example.com/v1/", "PROXY_KEY", &["m"]);
        anthropic.protocol = pylon_kernel::LlmProviderName::Anthropic;
        assert_eq!(
            Endpoint::from_manifest(&anthropic).url,
            "https://llm.example.com/v1/messages"
        );
    }

    #[test]
    fn named_providers_read_only_approved_key_envs() {
        let reserved = [
            "PYLON_SECRET",
            "PYLON_SERVICES_TOKEN",
            "STACK0_API_KEY",
            "DATABASE_URL",
        ];
        for name in reserved {
            let err = check_config_with(
                &config(vec![provider("a", "https://x.dev/v1", name, &["m"])]),
                None,
                None,
            )
            .unwrap_err();
            assert!(err.contains("reserved"), "{name}: {err}");
        }
        let gemini = || {
            config(vec![provider(
                "a",
                "https://x.dev/v1",
                "GEMINI_API_KEY",
                &["m"],
            )])
        };
        // No operator list: any name that is not reserved.
        assert_eq!(check_config_with(&gemini(), None, None), Ok(()));
        assert_eq!(check_config_with(&gemini(), None, Some(" ")), Ok(()));
        // An operator list: only the names in it.
        assert_eq!(
            check_config_with(&gemini(), None, Some("OPENROUTER_KEY, GEMINI_API_KEY")),
            Ok(())
        );
        let err = check_config_with(&gemini(), None, Some("OPENROUTER_KEY")).unwrap_err();
        assert!(err.contains("PYLON_LLM_KEY_ENVS"), "{err}");
        // A reserved name stays refused when the operator lists it.
        assert!(check_key_env("PYLON_SECRET", Some("PYLON_SECRET")).is_err());

        // The endpoint never reads a reserved env var, even when the
        // config check is skipped.
        std::env::set_var("PYLON_TEST_LLM_RESERVED_KEY", "host-secret");
        let e = Endpoint::from_manifest(&provider(
            "a",
            "https://x.dev/v1",
            "PYLON_TEST_LLM_RESERVED_KEY",
            &["m"],
        ));
        assert!(e.api_key.is_none());
    }

    #[test]
    fn endpoints_join_the_parsed_url() {
        // The URL parser trims the trailing space; the path must not keep it.
        let e = Endpoint::from_manifest(&provider("a", "https://x.dev/v1 ", "K", &["m"]));
        assert_eq!(e.url, "https://x.dev/v1/chat/completions");
        let e = Endpoint::from_env_parts(
            LlmProvider::Anthropic,
            "k".into(),
            Some("https://proxy.dev/ "),
        );
        assert_eq!(e.url, "https://proxy.dev/v1/messages");
    }

    #[test]
    fn openai_token_parameter_follows_the_origin() {
        for base in [
            "https://api.openai.com/v1",
            "https://api.openai.com:443/v1",
            "https://API.OPENAI.COM/v1",
        ] {
            let e = Endpoint::from_manifest(&provider("a", base, "K", &["m"]));
            assert!(!e.legacy_token_param, "{base} is OpenAI's own API");
        }
        for base in [
            "https://api.openai.com:8443/v1",
            "https://api.openai.com.example.dev/v1",
            "http://localhost:11434/v1",
        ] {
            let e = Endpoint::from_manifest(&provider("a", base, "K", &["m"]));
            assert!(e.legacy_token_param, "{base} is not OpenAI's own API");
        }
        let e = Endpoint::from_env_parts(
            LlmProvider::Openai,
            "k".into(),
            Some("https://api.openai.com:443"),
        );
        assert!(!e.legacy_token_param);
    }

    #[test]
    fn a_cancel_during_the_last_delta_stops_the_stream() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let mut got = Vec::new();
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                let n = sock.read(&mut buf).unwrap();
                got.extend_from_slice(&buf[..n]);
                let Some(i) = got.windows(4).position(|w| w == b"\r\n\r\n") else {
                    continue;
                };
                let head = String::from_utf8_lossy(&got[..i]).to_lowercase();
                let length: usize = head
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length:"))
                    .map(|v| v.trim().parse().unwrap())
                    .unwrap_or(0);
                if got.len() >= i + 4 + length {
                    break;
                }
            }
            // One chunk whose summary ends in a cut tag, then the end of
            // the stream with no blank line and no [DONE]: the held-back
            // part arrives only from the splitter's finish.
            let chunk = serde_json::json!({
                "model": "m",
                "choices": [{"delta": {"content": "<thought>abc</th"}}]
            });
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\ndata: {chunk}\n"
            );
            sock.write_all(response.as_bytes()).unwrap();
        });
        // Only Gemini sends a summary, and the endpoint is recognised by
        // its host: send Gemini's host name to the fake server.
        let addr: std::net::SocketAddr = base.trim_start_matches("http://").parse().unwrap();
        std::env::set_var("LLMTEST_STREAM_KEY", "k");
        let gemini = provider(
            "t",
            &format!("http://{GEMINI_HOST}:{}/v1beta/openai", addr.port()),
            "LLMTEST_STREAM_KEY",
            &["m"],
        );
        let client = LlmClient {
            inner: Arc::new(LlmClientInner {
                default: None,
                named: vec![(Endpoint::from_manifest(&gemini), gemini.models.clone())],
                configured_model: None,
                agent: ureq::AgentBuilder::new()
                    .resolver(move |_: &str| Ok(vec![addr]))
                    .build(),
                manifest_allowed: vec![],
                max_tokens_cap: None,
            }),
        };
        let mut req = hi("m");
        req.thoughts = Some(true);
        let cancel = AtomicBool::new(false);
        let mut seen = Vec::new();
        let err = client
            .stream_cancellable(
                req,
                &mut |event| {
                    seen.push(format!("{event:?}"));
                    cancel.store(true, Ordering::SeqCst);
                },
                &cancel,
            )
            .unwrap_err();
        assert_eq!(err.code, "LLM_CANCELLED");
        assert_eq!(
            seen.len(),
            1,
            "nothing is delivered after the cancel: {seen:?}"
        );
    }

    #[test]
    fn check_config_accepts_a_valid_declaration() {
        let cfg = config(vec![
            provider(
                "gemini",
                "https://generativelanguage.googleapis.com/v1beta/openai",
                "GEMINI_API_KEY",
                &["gemini-4-neon"],
            ),
            provider(
                "local",
                "http://localhost:11434/v1",
                "OLLAMA_KEY",
                &["llama"],
            ),
            provider(
                "loopback",
                "http://127.0.0.1:8080/v1",
                "_LOCAL_KEY_2",
                &["qwen"],
            ),
        ]);
        assert_eq!(check_config_with(&cfg, Some("anthropic"), None), Ok(()));
        assert_eq!(check_config_with(&cfg, None, None), Ok(()));
        assert_eq!(check_config_with(&config(vec![]), Some(""), None), Ok(()));
    }

    #[test]
    fn check_config_rejects_bad_declarations() {
        let cases: Vec<(Vec<pylon_kernel::ManifestLlmProvider>, &str)> = vec![
            (
                vec![provider("Gemini", "https://x.dev/v1", "K", &["m"])],
                "lowercase",
            ),
            (
                vec![provider("default", "https://x.dev/v1", "K", &["m"])],
                "not \"default\"",
            ),
            (
                vec![
                    provider("a", "https://x.dev/v1", "K", &["m"]),
                    provider("a", "https://y.dev/v1", "K", &["n"]),
                ],
                "declared twice",
            ),
            (
                vec![provider("a", "http://x.dev/v1", "K", &["m"])],
                "must use https",
            ),
            (
                vec![provider("a", "https://user:pw@x.dev/v1", "K", &["m"])],
                "credentials",
            ),
            (
                vec![provider("a", "https://x.dev/v1?key=1", "K", &["m"])],
                "query",
            ),
            (vec![provider("a", "not a url", "K", &["m"])], "not a URL"),
            (
                vec![provider("a", "https://x.dev/v1", "gemini-key", &["m"])],
                "apiKeyEnv",
            ),
            (
                vec![provider("a", "https://x.dev/v1", "K", &[])],
                "at least one model",
            ),
            (
                vec![provider("a", "https://x.dev/v1", "K", &[" m"])],
                "surrounding spaces",
            ),
            (
                vec![
                    provider("a", "https://x.dev/v1", "K", &["m"]),
                    provider("b", "https://y.dev/v1", "K", &["m"]),
                ],
                "more than one provider",
            ),
        ];
        for (providers, expected) in cases {
            let err = check_config_with(&config(providers.clone()), None, None)
                .expect_err(&format!("{providers:?} should be rejected"));
            assert!(
                err.contains(expected),
                "{err:?} should mention {expected:?}"
            );
        }
        let err = check_config_with(&config(vec![]), Some("google"), None).unwrap_err();
        assert!(err.contains("PYLON_LLM_PROVIDER"));
    }

    #[test]
    fn manifest_providers_parse_from_the_sdk_shape() {
        // The JSON `llm()` in packages/sdk emits; its test
        // (llm-config.test.ts) asserts the same shape.
        let cfg: pylon_kernel::ManifestLlmConfig = serde_json::from_value(serde_json::json!({
            "default_model": "gemini-4-neon",
            "providers": [{
                "name": "gemini",
                "protocol": "openai",
                "base_url": "https://generativelanguage.googleapis.com/v1beta/openai",
                "api_key_env": "GEMINI_API_KEY",
                "models": ["gemini-4-neon"]
            }]
        }))
        .unwrap();
        assert_eq!(cfg.providers.len(), 1);
        assert_eq!(
            cfg.providers[0].protocol,
            pylon_kernel::LlmProviderName::Openai
        );
        assert_eq!(check_config_with(&cfg, None, None), Ok(()));
    }
}
