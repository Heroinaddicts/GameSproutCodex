mod backend;
mod extension;
mod local;
mod metrics;
mod prompts;
mod schema;
mod tools;

pub use extension::install;

/// Read a complete summary from the caller's authorized local partition.
/// In particular this does not enable the model-facing tools or start extraction.
pub async fn read_partition_summary(root: &std::path::Path) -> std::io::Result<String> {
    use backend::MemoriesBackend;
    let result = local::LocalMemoriesBackend::from_memory_root(root)
        .read(backend::ReadMemoryRequest {
            path: "memory_summary.md".to_string(),
            line_offset: 1,
            max_lines: None,
            max_tokens: 65_536,
        })
        .await
        .map_err(|_| std::io::Error::other("memory partition unavailable"))?;
    if result.truncated {
        return Err(std::io::Error::other("incomplete memory partition"));
    }
    Ok(result.content)
}

pub(crate) const DEFAULT_LIST_MAX_RESULTS: usize = 2_000;
pub(crate) const MAX_LIST_RESULTS: usize = 2_000;
pub(crate) const DEFAULT_SEARCH_MAX_RESULTS: usize = 200;
pub(crate) const MAX_SEARCH_RESULTS: usize = 200;
pub(crate) const DEFAULT_READ_MAX_TOKENS: usize = 20_000;
pub(crate) const MEMORY_TOOL_DEVELOPER_INSTRUCTIONS_SUMMARY_TOKEN_LIMIT: usize = 2_500;

pub(crate) const MEMORY_TOOLS_NAMESPACE: &str = "memories";
pub(crate) const ADD_AD_HOC_NOTE_TOOL_NAME: &str = "add_ad_hoc_note";
pub(crate) const LIST_TOOL_NAME: &str = "list";
pub(crate) const READ_TOOL_NAME: &str = "read";
pub(crate) const SEARCH_TOOL_NAME: &str = "search";

#[cfg(test)]
mod tests;
