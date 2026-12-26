//! LLM layer: one interface, any model. Add a provider by adding a [`providers::ProviderSpec`] row.
pub mod base;
pub mod offline;
pub mod providers;

use std::sync::Arc;

pub use base::{
    KeyLookup, LlmError, LlmProvider, LlmResult, Meta, ToolBudget, ToolSpec, Usage, extract_json,
};
pub use offline::OfflineProvider;

use crate::config::LlmConfig;

/// Every selectable provider name, sorted (offline included).
pub fn provider_names() -> Vec<&'static str> {
    let mut v: Vec<_> = providers::SPECS
        .iter()
        .map(|s| s.name)
        .chain(["offline"])
        .collect();
    v.sort_unstable();
    v
}

/// Build the configured provider. API keys come from `keys` (the CLI passes an env lookup, the server a
/// per-user secret lookup); `proxy` applies to hosted providers only (local ones are on localhost).
pub fn get_provider(
    cfg: &LlmConfig,
    seed: Option<u64>,
    keys: KeyLookup,
    proxy: Option<&str>,
) -> LlmResult<Arc<dyn LlmProvider>> {
    let name = cfg.provider.to_lowercase();
    let name = name.trim();
    if name == "offline" {
        return Ok(Arc::new(OfflineProvider::new(seed)));
    }
    let spec = providers::spec(name).ok_or_else(|| {
        LlmError(format!(
            "Unknown provider '{}'. Available: {}",
            cfg.provider,
            provider_names().join(", ")
        ))
    })?;
    let client = crate::net::http_client(proxy.filter(|_| spec.needs_key))
        .map_err(|e| LlmError(format!("invalid proxy: {e}")))?;
    Ok(Arc::new(providers::HttpProvider::new(
        spec, cfg, keys, client,
    )?))
}
