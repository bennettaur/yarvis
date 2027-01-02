//! LLM provider clients for Yarvis: the parts of the Vercel AI SDK the app
//! uses, and nothing more.
//!
//! # API
//!
//! - **Models.** [`model::LanguageModel`] is one model at one provider, with
//!   `generate` (one non-streamed call) and `stream` (a [`model::ModelStream`]
//!   of [`types::ModelEvent`]s parsed as the bytes arrive). Every provider
//!   takes the same [`types::ModelRequest`]: system prompt,
//!   [`types::Message`]s, tools, tool choice, output cap, JSON-schema output,
//!   effort, reasoning display and prompt caching. The clients are in
//!   [`providers`]: Anthropic Messages, OpenAI Chat Completions and
//!   Responses, Gemini, and Bedrock Converse (SigV4 or API key, see [`aws`]).
//! - **Resolution.** [`registry::resolve_model`] builds the model for a
//!   provider/model pair from a [`registry::ProviderContext`], which holds
//!   everything it reads: keys, custom providers and their secrets, saved
//!   catalogue rows, AWS settings. [`registry::available_providers`],
//!   [`registry::default_provider_model`] and [`registry::wants_reasoning`]
//!   answer what the UI and chat surfaces ask. The catalogue's defaults and
//!   its `providerModels` settings section are in [`catalog`].
//! - **The tool loop.** [`generate::generate_text`] and
//!   [`generate::stream_text`] run a turn over a [`generate::ToolSet`] of
//!   [`generate::Tool`]s, with [`generate::StopCondition`]s, per-step active
//!   tools, retries of transient failures, and cancellation through a
//!   `CancellationToken`. Dropping a [`generate::TextStream`] cancels its turn.
//!   `on_step` reports each step, with the tools it offered, as it ends.
//! - **Tool schemas.** [`schema::input_schema`] and [`schema::typed_tool`]
//!   build a tool's input schema from a Rust type, shaped like zod's output.
//!   A tool whose schema is someone else's JSON (an MCP
//!   server's) uses [`generate::tool`] with that `Value`.
//! - **Decisions.** [`decision::decide`] asks the decision model for a typed
//!   answer, through System One ([`system_one`]), Gemini's Decisions API
//!   ([`gemini_decisions`]), Ollama's native chat ([`ollama`]) or a model's
//!   structured output. [`complexity`] maps
//!   complexity tiers to models.
//! - **Embeddings.** [`embeddings`] has the OpenAI-compatible and Gemini
//!   clients.
//! - **Errors.** [`error::LlmError`] covers every failure.
//!   [`error::describe_error`], [`error::redact_secrets`] and
//!   [`error::is_transient_error`] are for logging and retries;
//!   [`error::is_context_window_error`] says a conversation outgrew the model.
//!   A custom provider's errors leave its client without its saved key and
//!   header values ([`scrub::SavedValues`]).
//! - **URLs.** [`url_safety::validate_outbound_url`] is the static SSRF check
//!   a user-supplied base URL gets. [`guarded::get_same_origin`] is a GET to
//!   such a URL that follows only same-origin redirects, checking each hop.
//!
//! Nothing here reads the database or settings. The environment is read only
//! for AWS credentials and region, by [`aws::BedrockAuth::from_env`] and
//! [`registry::ProviderContext::from_env`].
//!
//! # For callers
//!
//! - A [`types::Message::System`] anywhere in the conversation is lifted into
//!   the request's top-level system prompt, so the model reads it as the
//!   app's own instructions. Never put third-party text (a web page, a file,
//!   a PR) in one: send it as user content, fenced as data.
//! - [`http::HttpClient`] never follows redirects. Ollama, System One and
//!   Gemini Decisions calls follow same-origin ones by hand, checking each hop with
//!   [`url_safety::validate_outbound_url`]. That check is static: it doesn't
//!   pin the address a host name resolves to, so a DNS-rebinding host isn't
//!   caught. [`untrusted`] pins it, for fetches of URLs nobody vetted.

pub mod aws;
pub mod catalog;
pub mod complexity;
pub mod decision;
pub mod effort;
pub mod embeddings;
pub mod error;
pub mod gemini_decisions;
pub mod generate;
pub mod guarded;
pub mod http;
pub mod model;
pub mod ollama;
pub mod providers;
pub mod registry;
pub mod schema;
pub mod scrub;
pub mod system_one;
pub mod testing;
pub mod types;
pub mod untrusted;
pub mod url_safety;
