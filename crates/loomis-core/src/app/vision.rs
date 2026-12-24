//! Select a vision-capable model for the actual outgoing history, including
//! resumed images and hints. Keep text-only and auxiliary requests unchanged.
use agent_oxide::{
    CompletionRequest, CompletionResponse, ContentBlock, DeepSeekClient, LLMClient, ProviderError,
    StreamChunk,
};
use futures_util::stream::BoxStream;

/// Main conversation transport. The original client still owns auth and HTTP.
pub(crate) struct ConversationClient(pub(crate) DeepSeekClient);

/// Select Flash only while images remain in the request after compaction.
fn route(mut request: CompletionRequest) -> CompletionRequest {
    if request.messages.iter().any(|message| {
        message.content.as_blocks().is_some_and(|blocks| {
            blocks
                .iter()
                .any(|block| matches!(block, ContentBlock::Image(_)))
        })
    }) {
        request.model = "deepseek-flash".into();
    }
    request
}

impl LLMClient for ConversationClient {
    /// Forward one completion with the selected model and unchanged error semantics.
    async fn generate(
        &self,
        request: CompletionRequest,
    ) -> Result<CompletionResponse, ProviderError> {
        self.0.generate(route(request)).await
    }
    /// Forward a streaming request. Dropping the returned stream cancels the response.
    async fn stream(
        &self,
        request: CompletionRequest,
    ) -> Result<BoxStream<'static, Result<StreamChunk, ProviderError>>, ProviderError> {
        self.0.stream(route(request)).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_oxide::{Image, Message, MessageContent, Role};
    /// A text follow-up still needs the image until it leaves active history.
    #[test]
    fn image_history_routes_follow_up_and_clear_restores_configured_model()
    -> Result<(), Box<dyn std::error::Error>> {
        let blocks = MessageContent::blocks(vec![ContentBlock::image(Image::from_file_id(
            "file-api-chart",
        )?)])?;
        let image = Message::with_content(Role::User, blocks)?;
        let question = Message::new(Role::User, "which column?");
        let request = CompletionRequest::new("custom", vec![image, question.clone()]);
        assert_eq!(route(request).model, "deepseek-flash");
        assert_eq!(
            route(CompletionRequest::new("custom", vec![question])).model,
            "custom"
        );
        Ok(())
    }
}
