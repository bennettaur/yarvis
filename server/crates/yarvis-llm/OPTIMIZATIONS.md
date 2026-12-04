# Optimizations not taken

Performance opportunities seen while porting and in review, each left out to
keep the first version simple. One line each, with where it applies.

## Request building

- `generate.rs`: every step re-serializes the whole conversation, so a long tool loop sends O(n²) bytes of JSON; caching the serialized prefix per provider would make each step O(new messages).
- `generate.rs`: `ToolSet::specs` clones every `ToolSpec` (and its schema `Value`) on each step; serializing the tool list once per turn and reusing the bytes would skip that.
- `http.rs`: `json_body` serializes into an empty `Vec` that grows by doubling; sizing it from the previous step's body would skip the regrowth on a long conversation.
- `registry.rs`: `model_compact_at_tokens` and `resolve_model_with_ollama` build every provider's catalogue to look up one model; looking up only the named provider would skip the rest.
- `registry.rs`: a `LanguageModel` is built per `resolve_model` call; caching resolved models by (provider, model, effort) until the context changes would save the URL parsing and header building per turn.
- `guarded.rs`: Ollama and System One calls rebuild their `HeaderMap` from strings on every call; `DirectTarget` could hold a built `HeaderMap`.

## Response parsing

- `providers/anthropic.rs`: stream events go through nested tagged enums; flat structs with optional fields would parse each event with fewer intermediate allocations.
- `http.rs`: `SseParser` copies each event's `data` into a `String` before `serde_json` parses it; parsing from the buffered slice would skip one copy per event.
- `http.rs`: provider JSON is parsed into `serde_json::Value` in places (Bedrock response blocks, Responses output items) where typed borrowed structs would avoid the allocation tree.
- `providers/*`: streamed tool-call arguments are collected into a `String` and then parsed into a `Value`; a deserializer that reads the pieces as they come would skip the intermediate string.

## The tool loop

- `generate.rs`: `append_step` clones the step's content and tool results into the history and also keeps them in `StepResult`; sharing them through `Arc` would halve that copy.
- `generate.rs`: `StreamEvent::ToolResult` clones each tool's output `Value` for the event and keeps another for the history; an `Arc<Value>` shared by both would skip the copy.
- `generate.rs`: `stream_text` sends one channel message per text delta; coalescing deltas that arrive in the same read would cut channel traffic on fast providers.
- `generate.rs`: a tool that keeps its `ToolContext::messages` past its call (in a task it spawned, say) makes `append_step`'s `Arc::make_mut` deep-copy the whole history on the next step. Nothing does this today; a tool that needs the history later should copy what it needs.

## Connections

- `http.rs`: the shared client keeps idle connections for 90s and sets no TCP keepalive; 300s plus keepalive would keep a connection to a provider warm across a slow conversation.

## Embeddings

- `embeddings.rs`: OpenAI-compatible embeddings are asked for as JSON floats; `encoding_format: "base64"` is a third of the size or less, with a fallback to floats for a gateway that doesn't support it.
- `embeddings.rs`: batches of more than 100 texts go out one request at a time; the AI SDK's Google provider runs them in parallel, which would cut a large re-embed's wall time.
