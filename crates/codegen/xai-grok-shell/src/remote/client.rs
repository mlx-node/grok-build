use indexmap::IndexMap;
use xai_grok_sampling_types::{MODEL_NOTICE_META_KEY, ModelNotice};

#[derive(Debug, thiserror::Error)]
pub enum BackendError {
    #[error("Network error: {0}")]
    Network(#[from] reqwest::Error),

    #[error("Request failed: {status} - {body}")]
    RequestFailed { status: u16, body: String },

    #[error("Auth error: {0}")]
    Auth(String),
}

/// Default context window when the remote endpoint doesn't provide one.
pub(crate) const DEFAULT_CONTEXT_WINDOW: u64 = 256_000;

/// The `owned_by` of every mlx-node engine `/v1/models` row.
const MLX_NODE_OWNER: &str = "mlx-node";

pub struct FetchModelsResult {
    pub models: Vec<crate::agent::config::ModelEntryConfig>,
    pub etag: Option<String>,
}

/// Parse a single model entry from the /models-v2 response.
/// Used by both initial model fetch and session-resume metadata refresh.
pub(crate) fn parse_remote_model_value(
    value: &serde_json::Value,
    default_base_url: &str,
) -> Option<crate::agent::config::ModelEntryConfig> {
    let obj = value.as_object()?;
    let meta = obj.get("_meta").and_then(|v| v.as_object());

    let id = get_string(obj, "id");
    let model = get_string(obj, "model")
        .or_else(|| get_string(obj, "modelId"))
        .or_else(|| id.clone()) // OpenAI standard field
        .or_else(|| meta.and_then(|m| get_string(m, "model")))
        .or_else(|| meta.and_then(|m| get_string(m, "modelId")))?;
    let model_family = get_string(obj, "modelFamily")
        .or_else(|| get_string(obj, "model_family"))
        .or_else(|| meta.and_then(|m| get_string(m, "modelFamily")))
        .or_else(|| meta.and_then(|m| get_string(m, "model_family")));
    let base_url = row_base_url(obj).unwrap_or_else(|| default_base_url.to_owned());
    let name = get_string(obj, "name").or_else(|| Some(model.clone()));
    let listed: Vec<std::num::NonZeroU64> = get_u64_array(obj, "contextWindows")
        .or_else(|| get_u64_array(obj, "context_windows"))
        .or_else(|| meta.and_then(|m| get_u64_array(m, "contextWindows")))
        .map(|windows| {
            windows
                .into_iter()
                .filter_map(std::num::NonZeroU64::new)
                .collect()
        })
        .unwrap_or_default();
    let scalar = match get_u64(obj, "contextWindow")
        .or_else(|| get_u64(obj, "context_window"))
        .or_else(|| meta.and_then(|m| get_u64(m, "contextWindow")))
        .or_else(|| meta.and_then(|m| get_u64(m, "totalContextTokens")))
    {
        Some(window) => Some(std::num::NonZeroU64::new(window)?),
        None => None,
    };
    let (context_window, context_windows) =
        crate::agent::config::context_window_choices(scalar, &listed).or_else(|| {
            std::num::NonZeroU64::new(DEFAULT_CONTEXT_WINDOW).map(|w| (w, Vec::new()))
        })?;
    let agent_type = get_string(obj, "systemPromptType")
        .or_else(|| get_string(obj, "system_prompt_type"))
        .or_else(|| get_string(obj, "agent_type"))
        .or_else(|| get_string(obj, "agentType"))
        .or_else(|| meta.and_then(|m| get_string(m, "agentType")))
        .or_else(|| meta.and_then(|m| get_string(m, "agent_type")))
        .unwrap_or_else(crate::agent::config::default_agent_type);

    let api_backend = get_string(obj, "apiBackend")
        .or_else(|| get_string(obj, "api_backend"))
        .and_then(|s| match s.as_str() {
            "responses" => Some(crate::sampling::ApiBackend::Responses),
            "chat_completions" => Some(crate::sampling::ApiBackend::ChatCompletions),
            "messages" => Some(crate::sampling::ApiBackend::Messages),
            _ => None,
        })
        .unwrap_or_default();

    // A non-empty explicit menu wins; the public `/v1/models` advertises one under `capabilities` instead.
    let listed_efforts = obj
        .get("reasoningEfforts")
        .or_else(|| obj.get("reasoning_efforts"))
        .or_else(|| meta.and_then(|m| m.get("reasoningEfforts")))
        .and_then(|v| v.as_array())
        .map(|arr| xai_grok_sampling_types::parse_reasoning_effort_options(arr, "reasoningEfforts"))
        .filter(|options| !options.is_empty());
    // mlx-node fork: only an mlx-node engine that lists its levels reads `extra_body.reasoning_effort`; a strict Messages endpoint answers 400 to the unknown field.
    let extra_body_reasoning_effort = obj.get("owned_by").and_then(|v| v.as_str())
        == Some(MLX_NODE_OWNER)
        && listed_efforts.is_some();
    let (reasoning_efforts, reasoning_effort_server_default) = listed_efforts
        .map(|options| (options, false))
        .or_else(|| {
            obj.get("capabilities")
                .and_then(|v| v.as_object())
                .and_then(parse_capabilities_reasoning_efforts)
        })
        .unwrap_or_default();

    Some(crate::agent::config::ModelEntryConfig {
        id,
        model,
        model_family,
        base_url,
        name,
        description: get_string(obj, "description"),
        notice: obj
            .get(MODEL_NOTICE_META_KEY)
            .or_else(|| meta.and_then(|m| m.get(MODEL_NOTICE_META_KEY)))
            .and_then(ModelNotice::from_value),
        max_completion_tokens: get_u64(obj, "maxCompletionTokens")
            .or_else(|| get_u64(obj, "max_completion_tokens"))
            .and_then(|v| u32::try_from(v).ok()),
        temperature: get_f64(obj, "temperature").map(|v| v as f32),
        top_p: get_f64(obj, "topP")
            .or_else(|| get_f64(obj, "top_p"))
            .map(|v| v as f32),
        api_key: get_string(obj, "apiKey").or_else(|| get_string(obj, "api_key")),
        env_key: get_env_keys(obj, "envKey").or_else(|| get_env_keys(obj, "env_key")),
        api_backend,
        context_window,
        context_windows,
        max_request_bytes: get_u64(obj, "maxRequestBytes")
            .or_else(|| get_u64(obj, "max_request_bytes"))
            .and_then(std::num::NonZeroU64::new),
        auto_compact_threshold_percent: get_u64(obj, "autoCompactThresholdPercent")
            .or_else(|| get_u64(obj, "auto_compact_threshold_percent"))
            .and_then(|v| u8::try_from(v).ok()),
        system_prompt_label: get_string(obj, "systemPromptLabel")
            .or_else(|| get_string(obj, "system_prompt_label"))
            .filter(|s| !s.trim().is_empty()),
        extra_headers: get_string_map(obj, "extraHeaders"),
        api_base_url: get_string(obj, "apiBaseUrl").or_else(|| get_string(obj, "api_base_url")),
        use_concise: obj
            .get("useConcise")
            .or_else(|| obj.get("use_concise"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        agent_type,
        inference_idle_timeout_secs: get_u64(obj, "inferenceIdleTimeoutSecs")
            .or_else(|| get_u64(obj, "inference_idle_timeout_secs")),
        max_retries: get_u64(obj, "maxRetries")
            .or_else(|| get_u64(obj, "max_retries"))
            .and_then(|v| u32::try_from(v).ok()),
        rate_limit_retry_threshold: get_u64(obj, "rateLimitRetryThreshold")
            .or_else(|| get_u64(obj, "rate_limit_retry_threshold"))
            .and_then(|v| u32::try_from(v).ok()),
        subagent_rate_limit_max_attempts: get_u64(obj, "subagentRateLimitMaxAttempts")
            .or_else(|| get_u64(obj, "subagent_rate_limit_max_attempts"))
            .and_then(|v| u32::try_from(v).ok()),
        hidden: obj
            .get("hidden")
            .or_else(|| meta.and_then(|m| m.get("hidden")))
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        supported_in_api: obj
            .get("supportedInApi")
            .or_else(|| obj.get("supported_in_api"))
            .or_else(|| meta.and_then(|m| m.get("supportedInApi")))
            .and_then(|v| v.as_bool())
            .unwrap_or(true),
        auth_scheme: None,
        // This field is from the old format with one reasoning effort. It goes away with reasoning-efforts-deprecation
        reasoning_effort: get_string(obj, "reasoningEffort")
            .or_else(|| get_string(obj, "reasoning_effort"))
            .or_else(|| meta.and_then(|m| get_string(m, "reasoningEffort")))
            .and_then(|s| s.parse().ok()),
        // This field is from the old format with one reasoning effort. It goes away with reasoning-efforts-deprecation
        supports_reasoning_effort: obj
            .get("supportsReasoningEffort")
            .or_else(|| obj.get("supports_reasoning_effort"))
            .or_else(|| meta.and_then(|m| m.get("supportsReasoningEffort")))
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        reasoning_efforts,
        reasoning_effort_server_default,
        extra_body_reasoning_effort,
        discovery_base_url: None,
        // Each entry is read on its own so one bad entry costs only its effort, never the whole list.
        variants: obj
            .get("variants")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|value| match serde_json::from_value(value.clone()) {
                        Ok(variant) => Some(variant),
                        Err(e) => {
                            tracing::warn!("Dropping a model variant this build cannot read: {e}");
                            None
                        }
                    })
                    .collect()
            })
            .unwrap_or_default(),
        supports_backend_search: obj
            .get("supportsBackendSearch")
            .or_else(|| obj.get("supports_backend_search"))
            .or_else(|| meta.and_then(|m| m.get("supportsBackendSearch")))
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        compactions_remaining: obj
            .get("compactionsRemaining")
            .or_else(|| obj.get("compactions_remaining"))
            .or_else(|| meta.and_then(|m| m.get("compactionsRemaining")))
            .and_then(parse_compactions_remaining)
            // Back-compat: honor the legacy bool key as the dynamic variant.
            .or_else(|| {
                obj.get("sendCompactionsRemaining")
                    .or_else(|| obj.get("send_compactions_remaining"))
                    .or_else(|| meta.and_then(|m| m.get("sendCompactionsRemaining")))
                    .and_then(|v| v.as_bool())
                    .map(xai_grok_sampling_types::CompactionsRemaining::Dynamic)
            }),
        compaction_at_tokens: obj
            .get("compactionAtTokens")
            .or_else(|| obj.get("compaction_at_tokens"))
            .or_else(|| meta.and_then(|m| m.get("compactionAtTokens")))
            .and_then(parse_compaction_at_tokens),
        show_model_fingerprint: obj
            .get("showModelFingerprint")
            .or_else(|| obj.get("show_model_fingerprint"))
            .or_else(|| meta.and_then(|m| m.get("showModelFingerprint")))
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        supports_images: obj
            .get("supportsImages")
            .or_else(|| obj.get("supports_images"))
            .and_then(|v| v.as_bool()),
        supports_images_route: None,
        stream_tool_calls: obj
            .get("streamToolCalls")
            .or_else(|| obj.get("stream_tool_calls"))
            .and_then(|v| v.as_bool()),
        reasoning_summary: obj
            .get("reasoningSummary")
            .or_else(|| obj.get("reasoning_summary"))
            .and_then(|v| serde_json::from_value(v.clone()).ok()),
        laziness_detector: get_object(obj, "lazinessDetector")
            .or_else(|| get_object(obj, "laziness_detector"))
            .or_else(|| meta.and_then(|m| get_object(m, "lazinessDetector")))
            .and_then(|v| {
                match serde_json::from_value::<
                    crate::agent::config::LazinessDetectorPerModelConfig,
                >(v.clone())
                {
                    Ok(cfg) => Some(cfg),
                    Err(e) => {
                        tracing::warn!(
                            error = %e,
                            "Failed to deserialize laziness_detector block from remote model; falling back to default"
                        );
                        None
                    }
                }
            })
            .unwrap_or_default(),
    })
}

/// The `baseUrl` a catalog row names for itself.
pub(crate) fn row_base_url(obj: &serde_json::Map<String, serde_json::Value>) -> Option<String> {
    get_string(obj, "baseUrl").or_else(|| get_string(obj, "base_url"))
}

fn get_string(obj: &serde_json::Map<String, serde_json::Value>, key: &str) -> Option<String> {
    obj.get(key).and_then(|v| v.as_str()).map(|s| s.to_string())
}

/// Effort menu from a `/v1/models` `capabilities` block: `reasoning_effort` is a bare-string list, `default_reasoning_effort` names the marked entry.
/// The second value is true when no entry got marked, so the request omits the effort and the server applies its own.
fn parse_capabilities_reasoning_efforts(
    caps: &serde_json::Map<String, serde_json::Value>,
) -> Option<(Vec<xai_grok_sampling_types::ReasoningEffortOption>, bool)> {
    let arr = caps.get("reasoning_effort")?.as_array()?;
    let mut options = xai_grok_sampling_types::parse_reasoning_effort_options(
        arr,
        "capabilities.reasoning_effort",
    );
    let mut marked = false;
    if let Some(default) = caps
        .get("default_reasoning_effort")
        .filter(|v| !v.is_null())
    {
        let level = default
            .as_str()
            .and_then(|s| s.parse::<xai_grok_sampling_types::ReasoningEffort>().ok());
        for option in &mut options {
            option.default = level == Some(option.value);
            marked |= option.default;
        }
        if !marked {
            tracing::warn!(
                value = %default,
                "capabilities.default_reasoning_effort is not a listed level; leaving the server default"
            );
        }
    }
    Some((options, !marked))
}

/// Parse `env_key` / `envKey` as a single string or a string array.
fn get_env_keys(
    obj: &serde_json::Map<String, serde_json::Value>,
    key: &str,
) -> Option<crate::agent::config::EnvKeys> {
    let v = obj.get(key)?;
    if let Some(s) = v.as_str() {
        return Some(crate::agent::config::EnvKeys::single(s));
    }
    if let Some(arr) = v.as_array() {
        let mut names = Vec::with_capacity(arr.len());
        for item in arr {
            // Reject rather than silently narrow, matching serde's strictness.
            let Some(s) = item.as_str() else {
                tracing::warn!(
                    key,
                    "env_key array has a non-string element; ignoring env_key"
                );
                return None;
            };
            if !s.is_empty() {
                names.push(s.to_owned());
            }
        }
        if names.is_empty() {
            return None;
        }
        return Some(crate::agent::config::EnvKeys::new(names));
    }
    None
}

/// Parses `key` as an array of integers; one non-integer element ignores the whole key.
fn get_u64_array(obj: &serde_json::Map<String, serde_json::Value>, key: &str) -> Option<Vec<u64>> {
    let values: Option<Vec<u64>> = obj
        .get(key)?
        .as_array()?
        .iter()
        .map(serde_json::Value::as_u64)
        .collect();
    if values.is_none() {
        tracing::warn!(key, "array has a non-integer element; ignoring it");
    }
    values
}

fn parse_compaction_at_tokens(
    v: &serde_json::Value,
) -> Option<xai_grok_sampling_types::CompactionAtTokens> {
    use xai_grok_sampling_types::CompactionAtTokens;
    v.as_bool()
        .map(CompactionAtTokens::Enabled)
        .or_else(|| v.as_u64().map(CompactionAtTokens::Fixed))
}

fn parse_compactions_remaining(
    v: &serde_json::Value,
) -> Option<xai_grok_sampling_types::CompactionsRemaining> {
    use xai_grok_sampling_types::CompactionsRemaining;
    v.as_bool().map(CompactionsRemaining::Dynamic).or_else(|| {
        v.as_u64()
            // u8 is the header's domain; out-of-range counts fall through to disabled.
            .and_then(|n| u8::try_from(n).ok())
            .map(CompactionsRemaining::Fixed)
    })
}

fn get_u64(obj: &serde_json::Map<String, serde_json::Value>, key: &str) -> Option<u64> {
    obj.get(key).and_then(|v| v.as_u64())
}

fn get_f64(obj: &serde_json::Map<String, serde_json::Value>, key: &str) -> Option<f64> {
    obj.get(key).and_then(|v| v.as_f64())
}

fn get_object<'a>(
    obj: &'a serde_json::Map<String, serde_json::Value>,
    key: &str,
) -> Option<&'a serde_json::Value> {
    obj.get(key).filter(|v| v.is_object())
}

fn get_string_map(
    obj: &serde_json::Map<String, serde_json::Value>,
    key: &str,
) -> IndexMap<String, String> {
    obj.get(key)
        .and_then(|v| v.as_object())
        .map(|map| {
            map.iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
#[path = "client_tests.rs"]
mod tests;
