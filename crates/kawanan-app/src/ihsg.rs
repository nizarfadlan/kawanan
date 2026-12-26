//! `ihsg-cli` (lib `idx`) over our proxied reqwest client, so `net.proxy` applies to IDX sources too.
use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use idx::cache::Cache;
use idx::http::{Backend, CacheMode, Fetcher, RawResponse, USER_AGENT};

pub struct ProxiedBackend(pub reqwest::Client);

fn net_err(e: reqwest::Error) -> idx::IdxError {
    idx::IdxError::Network(e.to_string())
}

async fn read(resp: reqwest::Response) -> idx::Result<RawResponse> {
    let status = resp.status().as_u16();
    let headers = resp
        .headers()
        .iter()
        .map(|(k, v)| {
            (
                k.as_str().to_ascii_lowercase(),
                v.to_str().unwrap_or("").to_string(),
            )
        })
        .collect();
    let body = resp.text().await.map_err(net_err)?;
    Ok(RawResponse {
        status,
        body,
        headers,
    })
}

#[async_trait]
impl Backend for ProxiedBackend {
    async fn get(&self, url: &str, headers: &[(String, String)]) -> idx::Result<RawResponse> {
        let mut req = self
            .0
            .get(url)
            .header("User-Agent", USER_AGENT)
            .header("Accept", "application/json, text/plain, */*");
        for (k, v) in headers {
            req = req.header(k.as_str(), v.as_str());
        }
        read(req.send().await.map_err(net_err)?).await
    }

    async fn post(
        &self,
        url: &str,
        headers: &[(String, String)],
        body: &str,
    ) -> idx::Result<RawResponse> {
        let mut req = self
            .0
            .post(url)
            .header("User-Agent", USER_AGENT)
            .header("Accept", "application/json, text/plain, */*")
            .header("Content-Type", "application/json")
            .body(body.to_string());
        for (k, v) in headers {
            req = req.header(k.as_str(), v.as_str());
        }
        read(req.send().await.map_err(net_err)?).await
    }
}

/// Fetcher whose cache lives in `<data_dir>/ihsg-cache`.
pub fn fetcher(http: reqwest::Client, data_dir: &Path, mode: CacheMode) -> Arc<Fetcher> {
    let cache = Cache::new(data_dir.join("ihsg-cache"));
    Arc::new(Fetcher::new(Arc::new(ProxiedBackend(http)), cache, mode))
}
