use crate::error::ToolsError;

/// A single search result from any search engine.
#[derive(Debug, Clone)]
pub struct SearchResult {
    pub title: String,
    pub url: String,
    pub snippet: String,
}

/// Trait for search engine providers.
/// Only Bocha ships as a real engine today; the trait is the injection seam for
/// `WebSearchTool` (and for the `UnconfiguredProvider` placeholder).
#[async_trait::async_trait]
pub trait WebSearchProvider: Send + Sync {
    async fn search(&self, query: &str, count: usize) -> Result<Vec<SearchResult>, ToolsError>;
}
