//! The [`LanguageModel`] trait every provider client implements.

use futures_util::future::BoxFuture;
use futures_util::stream::BoxStream;
use tokio_util::sync::CancellationToken;

use crate::error::LlmError;
use crate::types::{ModelEvent, ModelRequest, ModelResponse};

/// A streamed answer. Dropping it closes the connection to the provider.
pub type ModelStream = BoxStream<'static, Result<ModelEvent, LlmError>>;

/// One model behind one provider. Callers usually go through
/// [`crate::generate::generate_text`] or [`crate::generate::stream_text`],
/// which add the tool loop and retries; a test can implement this directly
/// in place of a provider.
pub trait LanguageModel: Send + Sync {
    /// The wire protocol, such as `anthropic.messages` or `openai.chat`.
    fn provider(&self) -> &str;

    fn model_id(&self) -> &str;

    /// One non-streamed call.
    fn generate<'a>(
        &'a self,
        request: &'a ModelRequest,
        cancel: &'a CancellationToken,
    ) -> BoxFuture<'a, Result<ModelResponse, LlmError>>;

    /// One streamed call. Resolves once the provider has accepted the request,
    /// so an error status surfaces here rather than inside the stream. `cancel`
    /// covers the whole call: once it fires, the stream ends with
    /// [`LlmError::Cancelled`].
    fn stream<'a>(
        &'a self,
        request: &'a ModelRequest,
        cancel: &'a CancellationToken,
    ) -> BoxFuture<'a, Result<ModelStream, LlmError>>;
}
