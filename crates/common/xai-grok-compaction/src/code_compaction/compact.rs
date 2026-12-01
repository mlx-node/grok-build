//! grok-build's full-replace compaction sampling pass.
//!
//! grok-build does not select a tail to keep; it summarizes the whole
//! conversation and rebuilds a fresh history from scratch. This module is the
//! transport-agnostic orchestration of the sampling pass:
//!
//! ```text
//! build prompt → sample (retry + classify)
//! ```
//!
//! Per-harness concerns stay in the product host (for example `xai-grok-shell`):
//! the triggers, conversation gathering / sanitization that produces
//! `llm_turns`, the verbatim→fitted→lossy input ladder, the live LLM transport
//! (the [`CompactionSampler`] impl), history assembly, persistence/replay, and
//! rendering of `system_reminder`.

use std::time::{Duration, Instant};

use crate::prompt::CompactionPrompt;
use crate::sampler::CompactionSampler;

use super::config::FullReplaceConfig;
use super::observer::FullReplaceObserver;
use super::prompt::build_summary_prompt;
use super::sample::{SampleRetryError, SampledSummary, sample_summary_with_retries};

/// Outcome of a failed full-replace pass.
#[derive(Debug)]
pub enum FullReplaceError {
    /// No turns were supplied to summarize.
    NothingToCompact,
    /// The model returned no usable summary text after all attempts.
    EmptyResponse,
    /// The sampler failed deterministically (re-sending can't help), or all
    /// transient retries were exhausted.
    Sampler {
        /// The rendered upstream error.
        message: String,
        /// Whether re-sending the *same* input cannot help. The product host
        /// uses this to decide whether to suppress auto-compaction.
        deterministic: bool,
        /// Whether the failure was a context-length overflow. The product host
        /// uses this to step its input ladder (rebuild a smaller input and
        /// call this pass again) instead of suppressing.
        context_overflow: bool,
    },
}

impl std::fmt::Display for FullReplaceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NothingToCompact => write!(f, "nothing to compact"),
            Self::EmptyResponse => write!(f, "compaction model returned an empty summary"),
            Self::Sampler { message, .. } => write!(f, "compaction sampling failed: {message}"),
        }
    }
}

impl std::error::Error for FullReplaceError {}

/// A successful full-replace **sampling** pass (summary only, no assembly).
///
/// Returned by [`sample_full_replace_summary`] for harnesses (grok-build's
/// shell) that drive the input ladder and assemble the history themselves from
/// inputs gathered after the LLM call.
#[derive(Debug)]
pub struct FullReplaceSummary {
    /// The **raw** model summary (pre-clean).
    pub summary: String,
    /// Total sample attempts made (first try + retries).
    pub attempts: u32,
}

/// Run the **sampling** half of the full-replace pass: build the prompt,
/// sample with bounded retries (transient + degenerate), classify failures,
/// and report every attempt through `observer`. Returns the raw summary; the
/// caller assembles the history (and owns the input ladder).
///
/// This is the seam grok-build's shell uses: it drives the verbatim → fitted →
/// lossy input ladder around this call (stepping on a
/// [`FullReplaceError::Sampler`] with `context_overflow = true`) and assembles
/// the compacted history afterward from inputs it gathers post-sampling.
pub async fn sample_full_replace_summary<T, S, O>(
    sampler: &S,
    llm_turns: &[T],
    user_context: Option<&str>,
    config: &FullReplaceConfig,
    observer: &O,
) -> Result<FullReplaceSummary, FullReplaceError>
where
    T: Send + Sync,
    S: CompactionSampler<Item = T> + ?Sized,
    O: FullReplaceObserver + ?Sized,
{
    if llm_turns.is_empty() {
        return Err(FullReplaceError::NothingToCompact);
    }

    let prompt = CompactionPrompt {
        // grok-build appends the summarization prompt as the final user
        // message; there is no separate system prompt for the compaction call.
        system: String::new(),
        user: build_summary_prompt(user_context),
    };
    let timeout = Duration::from_secs(config.sampling_timeout_secs);
    let started = Instant::now();

    match sample_summary_with_retries(
        sampler,
        llm_turns,
        &prompt,
        config.max_attempts,
        Duration::from_secs(config.retry_delay_secs),
        timeout,
        observer,
    )
    .await
    {
        Ok(SampledSummary { summary, attempts }) => {
            observer.on_success(attempts, summary.chars().count(), started.elapsed());
            Ok(FullReplaceSummary { summary, attempts })
        }
        Err(SampleRetryError::Empty { attempts }) => {
            observer.on_error(attempts);
            Err(FullReplaceError::EmptyResponse)
        }
        Err(SampleRetryError::Failure {
            message,
            deterministic,
            context_overflow,
            attempts,
        }) => {
            observer.on_error(attempts);
            Err(FullReplaceError::Sampler {
                message,
                deterministic,
                context_overflow,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use async_trait::async_trait;

    use super::*;
    use crate::code_compaction::observer::FullReplaceAttemptOutcome;
    use crate::sampler::{CompactionSampleError, LlmCompactionOutput};

    /// Mock sampler with scripted responses (consumed in order).
    struct MockSampler {
        responses: Mutex<Vec<Result<String, CompactionSampleError>>>,
        calls: Mutex<usize>,
        last_prompt: Mutex<Option<CompactionPrompt>>,
    }

    impl MockSampler {
        fn returns(text: &str) -> Self {
            Self {
                responses: Mutex::new(vec![Ok(text.to_string())]),
                calls: Mutex::new(0),
                last_prompt: Mutex::new(None),
            }
        }
        fn scripted(responses: Vec<Result<String, CompactionSampleError>>) -> Self {
            Self {
                responses: Mutex::new(responses),
                calls: Mutex::new(0),
                last_prompt: Mutex::new(None),
            }
        }
        fn call_count(&self) -> usize {
            *self.calls.lock().unwrap()
        }
        fn last_prompt(&self) -> Option<CompactionPrompt> {
            self.last_prompt.lock().unwrap().clone()
        }
    }

    #[async_trait]
    impl CompactionSampler for MockSampler {
        type Item = String;

        async fn sample_compaction(
            &self,
            _turns: &[String],
            prompt: &CompactionPrompt,
            _timeout: Duration,
        ) -> Result<LlmCompactionOutput, CompactionSampleError> {
            *self.calls.lock().unwrap() += 1;
            *self.last_prompt.lock().unwrap() = Some(prompt.clone());
            let mut responses = self.responses.lock().unwrap();
            if responses.is_empty() {
                return Err(CompactionSampleError::Other(anyhow::anyhow!(
                    "no more scripted responses"
                )));
            }
            responses.remove(0).map(|response| LlmCompactionOutput {
                response,
                thinking: String::new(),
            })
        }
    }

    fn cfg() -> FullReplaceConfig {
        FullReplaceConfig {
            max_attempts: 3,
            retry_delay_secs: 0,
            sampling_timeout_secs: 5,
        }
    }

    /// A non-degenerate mock summary (cleaned seed >=
    /// [`crate::code_compaction::config::MIN_SUMMARY_SEED_CHARS`]).
    fn healthy_summary(primary: &str) -> String {
        let body = format!(
            "1. Primary Request: {primary}\n\
             2. Key Technical Concepts: Rust, auth, session tokens\n\
             3. Files and Code Sections: crates/foo/src/auth.rs — login handler\n\
             4. Errors and Fixes: None\n\
             5. Problem Solving: traced token validation failure\n\
             6. All User Messages: fix the login bug\n\
             7. Pending Tasks: run integration tests\n\
             8. Current Work: editing auth.rs login handler\n\
             9. Optional Next Step: run tests"
        );
        let padding = "x".repeat(
            crate::code_compaction::config::MIN_SUMMARY_SEED_CHARS.saturating_sub(body.len()),
        );
        format!(
            "<analysis>\nthinking about it\n</analysis>\n\n\
             <summary>\n{body}\n{padding}\n</summary>"
        )
    }

    #[tokio::test]
    async fn returns_raw_summary_and_passes_built_prompt() {
        let llm_turns = vec!["fix the login bug".to_string()];
        let raw = healthy_summary("fix login bug");
        let sampler = MockSampler::returns(&raw);

        let out =
            sample_full_replace_summary(&sampler, &llm_turns, Some("focus on auth"), &cfg(), &())
                .await
                .expect("compaction should succeed");

        assert_eq!(out.summary, raw);
        assert_eq!(out.attempts, 1);
        let prompt = sampler.last_prompt().expect("prompt recorded");
        assert!(prompt.system.is_empty());
        assert_eq!(prompt.user, build_summary_prompt(Some("focus on auth")));
    }

    #[tokio::test]
    async fn empty_turns_is_nothing_to_compact() {
        let sampler = MockSampler::returns("unused");
        let result = sample_full_replace_summary(&sampler, &[], None, &cfg(), &()).await;
        assert!(matches!(result, Err(FullReplaceError::NothingToCompact)));
        assert_eq!(sampler.call_count(), 0, "must not call the LLM");
    }

    #[tokio::test]
    async fn retries_transient_then_succeeds() {
        let llm_turns = vec!["q".to_string()];
        let raw = healthy_summary("q");
        let sampler = MockSampler::scripted(vec![
            Err(CompactionSampleError::Timeout {
                timeout_secs: 5,
                collected_bytes: 0,
            }),
            Ok(raw.clone()),
        ]);
        let out = sample_full_replace_summary(&sampler, &llm_turns, None, &cfg(), &())
            .await
            .expect("should succeed after one retry");
        assert_eq!(sampler.call_count(), 2);
        assert_eq!(out.attempts, 2);
        assert_eq!(out.summary, raw);
    }

    #[tokio::test]
    async fn deterministic_failure_does_not_retry() {
        let llm_turns = vec!["q".to_string()];
        let sampler = MockSampler::scripted(vec![
            Err(CompactionSampleError::Build("bad model".into())),
            Ok("never reached".into()),
        ]);
        let result = sample_full_replace_summary(&sampler, &llm_turns, None, &cfg(), &()).await;
        assert!(matches!(
            result,
            Err(FullReplaceError::Sampler {
                deterministic: true,
                context_overflow: false,
                ..
            })
        ));
        assert_eq!(
            sampler.call_count(),
            1,
            "deterministic error must not retry"
        );
    }

    #[tokio::test]
    async fn empty_response_after_retries_errors() {
        let llm_turns = vec!["q".to_string()];
        let sampler = MockSampler::scripted(vec![Ok("   ".into()), Ok("".into()), Ok("".into())]);
        let result = sample_full_replace_summary(&sampler, &llm_turns, None, &cfg(), &()).await;
        assert!(matches!(result, Err(FullReplaceError::EmptyResponse)));
        assert_eq!(sampler.call_count(), 3);
    }

    #[tokio::test]
    async fn degenerate_summary_retries_then_succeeds() {
        let llm_turns = vec!["q".to_string()];
        let short = "<summary>\n1. Primary Request: q\n</summary>";
        let long = format!(
            "<summary>\n1. Primary Request: fix the login bug\n{}\n</summary>",
            "x".repeat(600)
        );
        let sampler = MockSampler::scripted(vec![Ok(short.into()), Ok(long.clone())]);
        let out = sample_full_replace_summary(&sampler, &llm_turns, None, &cfg(), &())
            .await
            .expect("should succeed after degenerate retry");
        assert_eq!(sampler.call_count(), 2);
        assert_eq!(out.attempts, 2);
        assert_eq!(out.summary, long);
    }

    #[tokio::test]
    async fn degenerate_summary_after_retries_errors() {
        let llm_turns = vec!["q".to_string()];
        let short = "<summary>\n1. Primary Request: q\n</summary>";
        let sampler =
            MockSampler::scripted(vec![Ok(short.into()), Ok(short.into()), Ok(short.into())]);
        let result = sample_full_replace_summary(&sampler, &llm_turns, None, &cfg(), &()).await;
        assert!(matches!(result, Err(FullReplaceError::EmptyResponse)));
        assert_eq!(sampler.call_count(), 3);
    }

    /// A context-length overflow must short-circuit (no retry) and surface
    /// `context_overflow = true` so the product host steps its input ladder.
    #[tokio::test]
    async fn context_overflow_is_terminal_and_flagged() {
        let llm_turns = vec!["q".to_string()];
        let sampler = MockSampler::scripted(vec![
            Err(CompactionSampleError::Other(anyhow::anyhow!(
                "API error (status 400): The prompt is too long for this model's context window."
            ))),
            Ok(healthy_summary("never reached")),
        ]);
        let result = sample_full_replace_summary(&sampler, &llm_turns, None, &cfg(), &()).await;
        assert!(matches!(
            result,
            Err(FullReplaceError::Sampler {
                context_overflow: true,
                deterministic: true,
                ..
            })
        ));
        assert_eq!(sampler.call_count(), 1, "overflow must not retry");
    }

    /// The observer sees one terminal `on_success` and the right per-attempt
    /// outcomes (a degenerate retry then a success), and `on_error` on failure.
    #[tokio::test]
    async fn observer_receives_attempt_and_terminal_callbacks() {
        #[derive(Default)]
        struct RecordingObserver {
            attempts: Mutex<Vec<String>>,
            successes: Mutex<u32>,
            errors: Mutex<u32>,
        }
        impl FullReplaceObserver for RecordingObserver {
            fn on_attempt(&self, _attempt: u32, outcome: &FullReplaceAttemptOutcome<'_>) {
                let tag = match outcome {
                    FullReplaceAttemptOutcome::Success { .. } => "success",
                    FullReplaceAttemptOutcome::EmptyResponse { .. } => "empty",
                    FullReplaceAttemptOutcome::Degenerate { .. } => "degenerate",
                    FullReplaceAttemptOutcome::Failure { .. } => "failure",
                };
                self.attempts.lock().unwrap().push(tag.to_string());
            }
            fn on_success(&self, _attempts: u32, _summary_chars: usize, _elapsed: Duration) {
                *self.successes.lock().unwrap() += 1;
            }
            fn on_error(&self, _attempts: u32) {
                *self.errors.lock().unwrap() += 1;
            }
        }

        let llm_turns = vec!["q".to_string()];
        let short = "<summary>\n1. Primary Request: q\n</summary>";
        let sampler = MockSampler::scripted(vec![Ok(short.into()), Ok(healthy_summary("q"))]);
        let observer = RecordingObserver::default();
        let out = sample_full_replace_summary(&sampler, &llm_turns, None, &cfg(), &observer)
            .await
            .expect("should succeed");
        assert_eq!(out.attempts, 2);
        assert_eq!(
            *observer.attempts.lock().unwrap(),
            vec!["degenerate", "success"]
        );
        assert_eq!(*observer.successes.lock().unwrap(), 1);
        assert_eq!(*observer.errors.lock().unwrap(), 0);

        let failing = MockSampler::scripted(vec![Err(CompactionSampleError::Build("bad".into()))]);
        let err_observer = RecordingObserver::default();
        let err = sample_full_replace_summary(&failing, &llm_turns, None, &cfg(), &err_observer)
            .await
            .expect_err("should fail");
        assert!(matches!(err, FullReplaceError::Sampler { .. }));
        assert_eq!(*err_observer.attempts.lock().unwrap(), vec!["failure"]);
        assert_eq!(*err_observer.successes.lock().unwrap(), 0);
        assert_eq!(*err_observer.errors.lock().unwrap(), 1);
    }
}
