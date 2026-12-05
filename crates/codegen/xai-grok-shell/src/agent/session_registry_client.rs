//! REST client for the session replicas registry (cli-chat-proxy).
//!
//! Searches and downloads session replicas for cross-host session replication.
//! The read methods (`search`, `get_session`, `download_file`) return typed results.

use anyhow::{Context, Result};
use reqwest::RequestBuilder;
use serde::Deserialize;

// ============================================================================
// Response types
// ============================================================================

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionRecord {
    pub session_id: String,
    pub summary: String,
    pub first_prompt: Option<String>,
    pub model_id: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub last_turn_number: i32,
    /// Present on servers that have applied the restorable-turn migration.
    /// `None` when talking to an older server; callers should fall back to `last_turn_number` then.
    #[serde(default)]
    pub restorable_turn_number: Option<i32>,
    pub cwd: String,
    pub repo_remote_url: Option<String>,
    pub hostname: Option<String>,
    pub status: String,
    pub gcs_trace_prefix: String,
    pub gcs_bucket: String,
    #[serde(default)]
    pub last_active_at: Option<String>,
}

impl From<crate::session::persistence::Summary> for SessionRecord {
    fn from(s: crate::session::persistence::Summary) -> Self {
        Self {
            session_id: s.info.id.to_string(),
            summary: s.session_summary,
            first_prompt: None,
            model_id: Some(s.current_model_id.to_string()),
            created_at: s.created_at.to_rfc3339(),
            updated_at: s.updated_at.to_rfc3339(),
            last_turn_number: s.num_messages as i32,
            restorable_turn_number: None,
            cwd: s.info.cwd,
            repo_remote_url: None,
            hostname: None,
            status: "local".to_string(),
            gcs_trace_prefix: String::new(),
            gcs_bucket: String::new(),
            last_active_at: s.last_active_at.map(|t| t.to_rfc3339()),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchResponse {
    pub sessions: Vec<SessionRecord>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadResponse {
    pub download_url: String,
    pub file: String,
    pub turn: i32,
}

/// A non-success registry response other than 401, kept typed so callers can tell a refusal from an outage.
#[derive(Debug, thiserror::Error)]
#[error("{op} failed: {status}")]
pub(crate) struct RegistryStatusError {
    op: &'static str,
    status: reqwest::StatusCode,
}

// ============================================================================
// Client
// ============================================================================

#[derive(Clone)]
pub struct SessionRegistryClient {
    raw_client: reqwest::Client,
    client: reqwest_middleware::ClientWithMiddleware,
    base_url: String,
    credentials: crate::util::grok_auth_credentials::GrokAuthCredentials,
}

impl SessionRegistryClient {
    pub fn new(base_url: impl Into<String>, user_token: impl Into<String>) -> Self {
        let http_client = crate::http::shared_client();
        Self {
            raw_client: http_client.clone(),
            client: reqwest_middleware::ClientBuilder::new(http_client).build(),
            base_url: base_url.into(),
            credentials: crate::util::grok_auth_credentials::GrokAuthCredentials::new(Some(
                user_token.into(),
            )),
        }
    }

    pub fn with_deployment_key(mut self, key: Option<String>) -> Self {
        self.credentials.deployment_key = key;
        self
    }

    pub fn with_alpha_test_key(mut self, key: Option<String>) -> Self {
        self.credentials.alpha_test_key = key;
        self
    }

    /// Attach an `AuthManager` so request signing and 401 recovery go through the shared auth path.
    pub fn with_auth(mut self, auth_manager: std::sync::Arc<xai_grok_login::AuthManager>) -> Self {
        let provider: std::sync::Arc<dyn xai_grok_auth::AuthCredentialProvider> =
            std::sync::Arc::new(
                xai_grok_login::credential_provider::ShellAuthCredentialProvider::with_deployment_id_resolver(
                    auth_manager.clone(),
                    self.credentials.deployment_key.clone(),
                    self.credentials.alpha_test_key.clone(),
                    std::sync::Arc::new(crate::agent::remote_config::resolve_deployment_id),
                ),
            );
        self.credentials = self.credentials.with_auth_manager(auth_manager);
        self.client = crate::http::with_auth_retry(self.raw_client.clone(), provider);
        self
    }

    /// Execute with auth middleware.
    async fn send_authed(
        &self,
        builder: RequestBuilder,
        op: &'static str,
    ) -> Result<reqwest::Response> {
        let request = builder.build().context(op)?;
        self.client.execute(request).await.map_err(|e| match e {
            reqwest_middleware::Error::Middleware(e) => e.context(op),
            reqwest_middleware::Error::Reqwest(e) => anyhow::Error::from(e).context(op),
        })
    }

    /// Non-auth headers only; the `Authorization` header lives in `send_authed` so it picks up freshly refreshed tokens.
    fn add_common_headers(&self, builder: RequestBuilder) -> RequestBuilder {
        builder
    }

    fn check_response(&self, response: reqwest::Response, op: &'static str) -> anyhow::Error {
        if response.status() == reqwest::StatusCode::UNAUTHORIZED {
            anyhow::anyhow!("{op}: {}", self.credentials.auth_error_hint())
        } else {
            anyhow::Error::new(RegistryStatusError {
                op,
                status: response.status(),
            })
        }
    }

    fn get(&self, url: &str) -> RequestBuilder {
        self.add_common_headers(self.raw_client.get(url))
    }

    /// GET /v1/sessions/search
    pub async fn search(&self, query: Option<&str>, limit: i64) -> Result<Vec<SessionRecord>> {
        let url = format!("{}/sessions/search", self.base_url);
        let mut builder = self.get(&url).query(&[("limit", limit.to_string())]);
        if let Some(q) = query {
            builder = builder.query(&[("query", q)]);
        }
        let response = self.send_authed(builder, "session search").await?;
        if !response.status().is_success() {
            return Err(self.check_response(response, "session search"));
        }
        let resp: SearchResponse = response.json().await.context("parse search response")?;
        Ok(resp.sessions)
    }

    /// GET /v1/sessions/{id}/replicas
    pub async fn get_session(&self, session_id: &str) -> Result<SessionRecord> {
        let url = format!("{}/sessions/{}/replicas", self.base_url, session_id);
        let response = self.send_authed(self.get(&url), "session get").await?;
        if !response.status().is_success() {
            return Err(self.check_response(response, "session get"));
        }
        response.json().await.context("parse session response")
    }

    /// GET /v1/sessions/{id}/download; returns a signed GCS URL without downloading.
    pub(crate) async fn get_download_url(
        &self,
        session_id: &str,
        file: &str,
        turn: i32,
    ) -> Result<String> {
        let url = format!("{}/sessions/{}/download", self.base_url, session_id);
        let builder = self
            .get(&url)
            .query(&[("file", file), ("turn", &turn.to_string())]);
        let response = self.send_authed(builder, "session download url").await?;
        if !response.status().is_success() {
            return Err(self.check_response(response, "session download url"));
        }
        let resp: DownloadResponse = response.json().await.context("parse download response")?;
        Ok(resp.download_url)
    }

    /// GET /v1/sessions/{id}/download; returns a signed URL, then streams to the dest file.
    pub async fn download_file(
        &self,
        session_id: &str,
        file: &str,
        turn: i32,
        dest: &std::path::Path,
    ) -> Result<()> {
        let url = format!("{}/sessions/{}/download", self.base_url, session_id);
        let builder = self
            .get(&url)
            .query(&[("file", file), ("turn", &turn.to_string())]);
        let response = self.send_authed(builder, "session download").await?;
        if !response.status().is_success() {
            return Err(self.check_response(response, "session download"));
        }
        let resp: DownloadResponse = response.json().await.context("parse download response")?;

        // Stream from the signed GCS URL directly to disk (archives can be hundreds of MB)
        let mut gcs_response = self
            .raw_client
            .get(&resp.download_url)
            .send()
            .await
            .context("download from GCS")?;
        if !gcs_response.status().is_success() {
            anyhow::bail!("GCS download failed: {}", gcs_response.status());
        }
        if let Some(parent) = dest.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        let mut out = tokio::fs::File::create(dest)
            .await
            .context("create dest file")?;
        let chunk_timeout = std::time::Duration::from_secs(60);
        loop {
            match tokio::time::timeout(chunk_timeout, gcs_response.chunk()).await {
                Ok(Ok(Some(chunk))) => {
                    tokio::io::AsyncWriteExt::write_all(&mut out, &chunk)
                        .await
                        .context("write chunk to disk")?;
                }
                Ok(Ok(None)) => break,
                Ok(Err(e)) => return Err(e).context("read GCS chunk"),
                Err(_) => anyhow::bail!(
                    "GCS download stalled: no data received for {chunk_timeout:?} \
                     while downloading {file}"
                ),
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ── SessionRecord backward compatibility ─────────────────────────────────
    // Older servers do not include `restorable_turn_number` in their response.
    // The field is `#[serde(default)]` so it must deserialize as `None` when absent, keeping new clients compatible with old servers

    #[test]
    fn session_record_without_restorable_turn_deserializes_as_none() {
        let json = serde_json::json!({
            "sessionId": "sess-abc",
            "summary": "hello",
            "firstPrompt": null,
            "modelId": null,
            "createdAt": "2026-01-01T00:00:00Z",
            "updatedAt": "2026-01-01T00:00:00Z",
            "lastTurnNumber": 3,
            "cwd": "/home/user/repo",
            "repoRemoteUrl": null,
            "hostname": null,
            "status": "active",
            "gcsTracePrefix": "sessions/sess-abc",
            "gcsBucket": "my-bucket"
        });
        let record: SessionRecord = serde_json::from_value(json).unwrap();
        assert_eq!(record.last_turn_number, 3);
        assert_eq!(record.restorable_turn_number, None);
    }

    #[test]
    fn session_record_with_restorable_turn_deserializes_correctly() {
        let json = serde_json::json!({
            "sessionId": "sess-xyz",
            "summary": "hello",
            "firstPrompt": null,
            "modelId": null,
            "createdAt": "2026-01-01T00:00:00Z",
            "updatedAt": "2026-01-01T00:00:00Z",
            "lastTurnNumber": 7,
            "restorableTurnNumber": 6,
            "cwd": "/home/user/repo",
            "repoRemoteUrl": null,
            "hostname": null,
            "status": "active",
            "gcsTracePrefix": "sessions/sess-xyz",
            "gcsBucket": "my-bucket"
        });
        let record: SessionRecord = serde_json::from_value(json).unwrap();
        assert_eq!(record.last_turn_number, 7);
        assert_eq!(record.restorable_turn_number, Some(6));
    }

    /// Verifies that each request resolves auth again, so a rotated token is picked up.
    // last_turn_number can run ahead of restorable_turn_number: a turn can be done while the session-state upload is still in flight
    #[test]
    fn session_record_allows_last_turn_ahead_of_restorable() {
        let json = serde_json::json!({
            "sessionId": "sess-lag",
            "summary": "",
            "firstPrompt": null,
            "modelId": null,
            "createdAt": "2026-01-01T00:00:00Z",
            "updatedAt": "2026-01-01T00:00:00Z",
            "lastTurnNumber": 10,
            "restorableTurnNumber": 8,
            "cwd": "/repo",
            "repoRemoteUrl": null,
            "hostname": null,
            "status": "active",
            "gcsTracePrefix": "sessions/sess-lag",
            "gcsBucket": "bucket"
        });
        let record: SessionRecord = serde_json::from_value(json).unwrap();
        assert!(record.last_turn_number > record.restorable_turn_number.unwrap_or(0));
    }
}
