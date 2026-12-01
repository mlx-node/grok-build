//! [`WorkspaceOps`]: local workspace operations handle.
//!
//! Extensions dispatch through [`WorkspaceHandle`]; tool calls dispatch through the workspace session's [`FinalizedToolset`](xai_grok_tools::registry::types::FinalizedToolset).
//! The toolset is installed via [`WorkspaceOps::bind_local_session`] after the agent is built.
use crate::error::{WorkspaceError, WorkspaceResult};
use crate::file_system::ContentSearchRequest;
use crate::handle::WorkspaceHandle;
use crate::worktree::{ApplyWorktreeRequest, CreateWorktreeRequest, RemoveWorktreeRequest};
use async_trait::async_trait;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::Arc;
use xai_grok_tools::types::output::ToolRunResult;
pub use xai_grok_workspace_types::rpc::git::{
    BinaryFileInfoData, CheckoutCommitResponse, CommitWithPatchData, DetectVcsKindReq,
    DiffStatsSummary, GitBranchesReq, GitCheckoutCommitReq, GitCheckoutReq, GitCollectChangesReq,
    GitCollectChangesResponse, GitCommitReq, GitCurrentCommitReq, GitDiffReq, GitDiscardReq,
    GitEnsureBindingReq, GitFilesReq, GitInfoReq, GitMergeToMainReq, GitPushReq, GitResolveRootReq,
    GitStageContentReq, GitStageReq, GitStashReq, GitStatusExtReq, GitStatusExtResponse,
    GitStatusFormat, GitSyncBaseReq, GitUnstageReq, IdentityData, PublicBaseData, RepoInfo,
    UNTRACKED_CONTENT_THRESHOLD, UncommittedChangesData, UntrackedFileData,
};
pub use xai_grok_workspace_types::rpc::hooks::{
    HookEventNameWire, HookRegistryReq, HookRegistryWire, HookSpecWire,
};
pub use xai_grok_workspace_types::rpc::hunks::{
    BulkHunkActionResponse, FileContentEntryWire, FileContentStatusWire, FileContentViewWire,
    FileSummary, FilteredHunksResponse, HunkActionKind, HunkActionReq, HunkActionResponse,
    HunkAllActionReq, HunkFileActionReq, HunkGetAllFileContentsReq, HunkGetAllHunksReq,
    HunkGetFileSummariesReq, HunkGetFilteredHunksReq, HunkGetSessionSummaryReq,
    HunkGetStagedFilesReq, HunkLineInfoWire, HunkSingleActionReq, HunkSourceWire,
    HunkTurnActionReq, HunkWire, SessionStatsWire, SessionSummaryWire, TurnSummaryWire,
};
pub use xai_grok_workspace_types::rpc::repos::{
    ProvisionedRepo, RepoManifest, ReposListReq, ReposListResponse,
};
pub use xai_grok_workspace_types::rpc::search::{FuzzyChangeReq, FuzzyCloseReq, FuzzyOpenReq};
pub use xai_grok_workspace_types::rpc::worktree::{
    CreateWorktreeFromWorktreeRequestWire, CreateWorktreeFromWorktreeSyncReq,
    PrepareWorktreeFromWorktreeResponse, WorktreeDbPathReq, WorktreeDbPathResponse,
    WorktreeDbRebuildReq, WorktreeDbStatsReq, WorktreeGcReq, WorktreeListReq, WorktreeShowReq,
};
pub use xai_grok_workspace_types::rpc::{RpcActivityClass, WorkspaceRpc};
/// Implements [`WorkspaceRpc`] for request types whose responses reference crate-internal types and so cannot live in the types crate.
/// The activity class is a required argument for the same reason the trait const has no default: every method's author must decide.
macro_rules! workspace_rpc {
    ($ty:ty, $method:literal, $resp:ty, $activity:ident) => {
        impl crate::workspace_ops::WorkspaceRpc for $ty {
            const METHOD: &'static str = $method;
            const ACTIVITY: crate::workspace_ops::RpcActivityClass =
                crate::workspace_ops::RpcActivityClass::$activity;
            type Response = $resp;
        }
    };
}
/// Typed workspace operation: the wire contract (`METHOD`, `Response`) comes from the [`WorkspaceRpc`] supertrait; this adds local-mode `execute()`.
#[async_trait]
pub trait WorkspaceOp: WorkspaceRpc + DeserializeOwned + Send + Sync {
    /// Execute the operation locally against the workspace handle.
    async fn execute(
        &self,
        ws: &WorkspaceHandle,
        session_id: Option<&str>,
    ) -> WorkspaceResult<Self::Response>;
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PrepareWorktreeFromWorktreeReq {
    pub inner: crate::worktree::CreateWorktreeFromWorktreeRequest,
}
fn hunk_line_info_to_wire(info: &xai_hunk_tracker::types::HunkLineInfo) -> HunkLineInfoWire {
    HunkLineInfoWire {
        old_start: info.old_start,
        old_count: info.old_count,
        new_start: info.new_start,
        new_count: info.new_count,
    }
}
fn hunk_source_to_wire(source: xai_hunk_tracker::types::HunkSource) -> HunkSourceWire {
    use xai_hunk_tracker::types::HunkSource as S;
    match source {
        S::AgentEdit { prompt_index } => HunkSourceWire::AgentEdit { prompt_index },
        S::ExternalEditOnAgentFile => HunkSourceWire::ExternalEditOnAgentFile,
        S::External => HunkSourceWire::External,
    }
}
fn hunk_to_wire(hunk: &xai_hunk_tracker::types::Hunk) -> HunkWire {
    HunkWire {
        id: hunk.id.as_str().to_owned(),
        path: hunk.path.clone(),
        line_info: hunk_line_info_to_wire(&hunk.line_info),
        source: hunk_source_to_wire(hunk.source),
        old_text: hunk.old_text.clone(),
        new_text: hunk.new_text.clone(),
        patch: hunk.patch.clone(),
        created_at: hunk.created_at,
    }
}
fn file_content_status_to_wire(
    status: xai_hunk_tracker::types::FileContentStatus,
) -> FileContentStatusWire {
    use xai_hunk_tracker::types::FileContentStatus as S;
    match status {
        S::Missing => FileContentStatusWire::Missing,
        S::Binary => FileContentStatusWire::Binary,
        S::TooLarge => FileContentStatusWire::TooLarge,
        S::LfsPointer => FileContentStatusWire::LfsPointer,
        S::Symlink => FileContentStatusWire::Symlink,
        S::Full => FileContentStatusWire::Full,
    }
}
fn file_content_view_to_wire(
    view: xai_hunk_tracker::types::FileContentView,
) -> FileContentViewWire {
    FileContentViewWire {
        status: file_content_status_to_wire(view.status),
        byte_len: view.byte_len,
        content: view.content,
    }
}
fn file_content_entry_to_wire(entry: xai_hunk_tracker::FileContentEntry) -> FileContentEntryWire {
    FileContentEntryWire {
        path: entry.path,
        baseline: file_content_view_to_wire(entry.baseline),
        current: file_content_view_to_wire(entry.current),
        is_agent_file: entry.is_agent_file,
        staged: entry.staged,
    }
}
fn session_stats_to_wire(stats: &xai_hunk_tracker::types::SessionStats) -> SessionStatsWire {
    SessionStatsWire {
        accepted_hunks: stats.accepted_hunks,
        rejected_hunks: stats.rejected_hunks,
        accepted_lines_added: stats.accepted_lines_added,
        accepted_lines_removed: stats.accepted_lines_removed,
        rejected_lines_added: stats.rejected_lines_added,
        rejected_lines_removed: stats.rejected_lines_removed,
    }
}
fn turn_summary_to_wire(turn: xai_hunk_tracker::types::TurnSummary) -> TurnSummaryWire {
    TurnSummaryWire {
        prompt_index: turn.prompt_index,
        files: turn.files,
        pending_hunks: turn.pending_hunks.iter().map(|h| hunk_to_wire(h)).collect(),
        lines_added: turn.lines_added,
        lines_removed: turn.lines_removed,
    }
}
fn session_summary_to_wire(summary: xai_hunk_tracker::SessionSummary) -> SessionSummaryWire {
    SessionSummaryWire {
        stats: session_stats_to_wire(&summary.stats),
        turns: summary
            .turns
            .into_iter()
            .map(turn_summary_to_wire)
            .collect(),
        files_modified: summary.files_modified,
        files_with_pending: summary.files_with_pending,
        pending_hunks: summary.pending_hunks,
        pending_lines_added: summary.pending_lines_added,
        pending_lines_removed: summary.pending_lines_removed,
        unattributed_pending: summary.unattributed_pending,
    }
}
fn tracker_action(kind: HunkActionKind) -> xai_hunk_tracker::types::HunkAction {
    match kind {
        HunkActionKind::Accept => xai_hunk_tracker::types::HunkAction::Accept,
        HunkActionKind::Reject => xai_hunk_tracker::types::HunkAction::Reject,
    }
}
/// Access the per-session hunk tracker; the op must carry a session.
fn session_tracker(
    ws: &WorkspaceHandle,
    session_id: Option<&str>,
) -> WorkspaceResult<xai_hunk_tracker::HunkTrackerHandle> {
    let sid = session_id
        .ok_or_else(|| WorkspaceError::HubError("per-session hunk op requires a session".into()))?;
    let session = ws
        .session(sid)
        .ok_or_else(|| WorkspaceError::SessionNotFound(sid.to_owned()))?;
    Ok(session.hunk_tracker().clone())
}
/// Ancestor hop budget when locating `.mlx-agent/repos.json`.
/// A single-repo sandbox rewrite is one hop (`/workspace/app` to `/workspace`); desktop workspaces can sit deeper, so this is a backstop only.
/// Primary bounds are the sandbox root (`/workspace`) and the home folder.
const REPOS_MANIFEST_MAX_ANCESTOR_HOPS: usize = 16;
/// Manifest paths to probe, starting at `root_cwd` (the agent cwd after a single-repo rewrite) and walking up.
/// Stops at the home folder and at a folder whose `.mlx-agent` is the agent home, so the user-global home is never read as a provisioned workspace.
fn repos_manifest_search_paths(start: &std::path::Path) -> Vec<std::path::PathBuf> {
    let name = xai_grok_workspace_types::rpc::repos::REPOS_MANIFEST_FILENAME;
    let home = xai_dirs::home_dir();
    let mut out = Vec::new();
    let mut dir = Some(start);
    for _ in 0..=REPOS_MANIFEST_MAX_ANCESTOR_HOPS {
        let Some(d) = dir else {
            break;
        };
        if home.as_deref() == Some(d) || crate::trust::is_home_dir(d) {
            break;
        }
        let Some(folder) = xai_dirs::project_agent_dir(d) else {
            break;
        };
        out.push(folder.join(name));
        if d == std::path::Path::new("/workspace") {
            break;
        }
        dir = d.parent();
    }
    out
}
#[async_trait]
impl WorkspaceOp for ReposListReq {
    async fn execute(
        &self,
        ws: &WorkspaceHandle,
        _session_id: Option<&str>,
    ) -> WorkspaceResult<Self::Response> {
        let start = ws.root_cwd()?;
        let mut manifest = RepoManifest::new(Vec::new());
        for path in repos_manifest_search_paths(&start) {
            match tokio::fs::read(&path).await {
                Ok(bytes) => {
                    manifest = RepoManifest::from_json_bytes(&bytes).map_err(|e| {
                        WorkspaceError::HubError(format!(
                            "invalid repos manifest at {}: {e}",
                            path.display()
                        ))
                    })?;
                    break;
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    return Err(WorkspaceError::HubError(format!(
                        "failed to read repos manifest at {}: {e}",
                        path.display()
                    )));
                }
            }
        }
        Ok(ReposListResponse {
            version: manifest.version,
            repos: manifest.repos,
        })
    }
}
/// Resolve the directory a git op runs in: the explicit `git_root` when the caller provides one, else the workspace root.
/// The desktop sends `git_root` per window, so each session's git ops target that window's repo rather than the workspace launch directory's.
pub(crate) async fn git_op_cwd(
    ws: &WorkspaceHandle,
    git_root: &Option<std::path::PathBuf>,
) -> WorkspaceResult<std::path::PathBuf> {
    match git_root {
        Some(root) => Ok(root.clone()),
        None => ws.root_cwd(),
    }
}
/// Returns every provisioned mount, or the workspace root when there are none.
/// Prompt, graph, fs-notify, and turn-commit walk this list so multi-repo workspaces are not limited to the primary repo.
pub(crate) async fn materialized_git_roots(
    ws: &WorkspaceHandle,
) -> WorkspaceResult<Vec<std::path::PathBuf>> {
    let root = ws.root_cwd()?;
    let manifest = load_repos_manifest(&root).await?;
    Ok(manifest.materialized_mounts(&root))
}
async fn load_repos_manifest(root: &std::path::Path) -> WorkspaceResult<RepoManifest> {
    let Some(folder) = xai_dirs::project_agent_dir(root) else {
        return Ok(RepoManifest::new(Vec::new()));
    };
    let path = folder.join(xai_grok_workspace_types::rpc::repos::REPOS_MANIFEST_FILENAME);
    match tokio::fs::read(&path).await {
        Ok(bytes) => RepoManifest::from_json_bytes(&bytes)
            .map_err(|e| WorkspaceError::HubError(e.to_string())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(RepoManifest::new(Vec::new())),
        Err(e) => Err(WorkspaceError::HubError(e.to_string())),
    }
}
#[async_trait]
impl WorkspaceOp for GitStatusExtReq {
    async fn execute(
        &self,
        ws: &WorkspaceHandle,
        _session_id: Option<&str>,
    ) -> WorkspaceResult<Self::Response> {
        let cwd = git_op_cwd(ws, &self.git_root).await?;
        match self.format {
            GitStatusFormat::Structured => {
                let data = crate::session::git::status(
                    &cwd,
                    self.include_untracked,
                    self.include_stats,
                    self.ignore_submodules,
                    self.include_patches,
                )
                .await
                .map_err(|e| WorkspaceError::HubError(e.to_string()))?;
                Ok(GitStatusExtResponse::structured(data))
            }
            GitStatusFormat::Prompt => {
                let result = crate::file_system::git_status(cwd)
                    .await
                    .map_err(|e| WorkspaceError::HubError(e.to_string()))?;
                Ok(GitStatusExtResponse::prompt(result))
            }
        }
    }
}
#[async_trait]
impl WorkspaceOp for GitFilesReq {
    async fn execute(
        &self,
        ws: &WorkspaceHandle,
        _session_id: Option<&str>,
    ) -> WorkspaceResult<Self::Response> {
        let cwd = git_op_cwd(ws, &self.git_root).await?;
        crate::session::git::read_files(&cwd, &self.paths, &self.version)
            .await
            .map_err(|e| WorkspaceError::HubError(e.to_string()))
    }
}
#[async_trait]
impl WorkspaceOp for GitDiffReq {
    async fn execute(
        &self,
        ws: &WorkspaceHandle,
        _session_id: Option<&str>,
    ) -> WorkspaceResult<Self::Response> {
        let cwd = git_op_cwd(ws, &self.git_root).await?;
        crate::session::git::diffs(
            &cwd,
            self.paths.as_deref(),
            &self.from,
            &self.to,
            self.include_patch,
            self.include_content,
            self.merge_base,
        )
        .await
        .map_err(|e| WorkspaceError::HubError(e.to_string()))
    }
}
#[async_trait]
impl WorkspaceOp for GitStageReq {
    async fn execute(
        &self,
        ws: &WorkspaceHandle,
        _session_id: Option<&str>,
    ) -> WorkspaceResult<Self::Response> {
        let cwd = git_op_cwd(ws, &self.git_root).await?;
        crate::session::git::stage(&cwd, self.paths.clone())
            .await
            .map_err(|e| WorkspaceError::HubError(e.to_string()))
    }
}
#[async_trait]
impl WorkspaceOp for GitStageContentReq {
    async fn execute(
        &self,
        ws: &WorkspaceHandle,
        _session_id: Option<&str>,
    ) -> WorkspaceResult<Self::Response> {
        let cwd = git_op_cwd(ws, &self.git_root).await?;
        crate::session::git::stage_content(&cwd, &self.path, &self.content)
            .await
            .map_err(|e| WorkspaceError::HubError(e.to_string()))
    }
}
#[async_trait]
impl WorkspaceOp for GitUnstageReq {
    async fn execute(
        &self,
        ws: &WorkspaceHandle,
        _session_id: Option<&str>,
    ) -> WorkspaceResult<Self::Response> {
        let cwd = git_op_cwd(ws, &self.git_root).await?;
        crate::session::git::unstage(&cwd, self.paths.clone())
            .await
            .map_err(|e| WorkspaceError::HubError(e.to_string()))
    }
}
#[async_trait]
impl WorkspaceOp for GitDiscardReq {
    async fn execute(
        &self,
        ws: &WorkspaceHandle,
        _session_id: Option<&str>,
    ) -> WorkspaceResult<Self::Response> {
        let cwd = git_op_cwd(ws, &self.git_root).await?;
        crate::session::git::discard(&cwd, self.paths.clone(), self.scope, self.include_untracked)
            .await
            .map_err(|e| WorkspaceError::HubError(e.to_string()))
    }
}
#[async_trait]
impl WorkspaceOp for GitCommitReq {
    async fn execute(
        &self,
        ws: &WorkspaceHandle,
        _session_id: Option<&str>,
    ) -> WorkspaceResult<Self::Response> {
        let cwd = git_op_cwd(ws, &self.git_root).await?;
        crate::session::git::commit(&cwd, self)
            .await
            .map_err(|e| WorkspaceError::HubError(e.to_string()))
    }
}
#[async_trait]
impl WorkspaceOp for GitSyncBaseReq {
    async fn execute(
        &self,
        ws: &WorkspaceHandle,
        _session_id: Option<&str>,
    ) -> WorkspaceResult<Self::Response> {
        let cwd = git_op_cwd(ws, &self.git_root).await?;
        crate::session::git::sync_base(
            &cwd,
            self.base_ref.as_deref(),
            self.abort,
            self.expected_branch.as_deref(),
        )
        .await
        .map_err(|e| WorkspaceError::HubError(e.to_string()))
    }
}
#[async_trait]
impl WorkspaceOp for GitCheckoutReq {
    async fn execute(
        &self,
        ws: &WorkspaceHandle,
        _session_id: Option<&str>,
    ) -> WorkspaceResult<Self::Response> {
        let cwd = git_op_cwd(ws, &self.git_root).await?;
        crate::session::git::checkout_branch(&cwd, &self.branch, self.create)
            .await
            .map_err(|e| WorkspaceError::HubError(e.to_string()))
    }
}
#[async_trait]
impl WorkspaceOp for GitEnsureBindingReq {
    async fn execute(
        &self,
        ws: &WorkspaceHandle,
        _session_id: Option<&str>,
    ) -> WorkspaceResult<Self::Response> {
        let cwd = git_op_cwd(ws, &self.git_root).await?;
        crate::session::git::ensure_binding(&cwd, &self.session_branch, &self.base_ref)
            .await
            .map_err(|e| WorkspaceError::HubError(e.to_string()))
    }
}
#[async_trait]
impl WorkspaceOp for GitMergeToMainReq {
    async fn execute(
        &self,
        ws: &WorkspaceHandle,
        _session_id: Option<&str>,
    ) -> WorkspaceResult<Self::Response> {
        let cwd = git_op_cwd(ws, &self.git_root).await?;
        let target = self.required_target_branch().ok_or_else(|| {
            WorkspaceError::HubError(
                "target_branch is required; omit/empty is rejected (no silent main default)"
                    .to_string(),
            )
        })?;
        crate::session::git::merge_to_main(&cwd, &self.session_branch, target, self.push)
            .await
            .map_err(|e| WorkspaceError::HubError(e.to_string()))
    }
}
#[async_trait]
impl WorkspaceOp for GitPushReq {
    async fn execute(
        &self,
        ws: &WorkspaceHandle,
        _session_id: Option<&str>,
    ) -> WorkspaceResult<Self::Response> {
        let cwd = git_op_cwd(ws, &self.git_root).await?;
        crate::session::git::push_branch(&cwd, self.branch.as_deref())
            .await
            .map_err(|e| WorkspaceError::HubError(e.to_string()))
    }
}
#[async_trait]
impl WorkspaceOp for GitStashReq {
    async fn execute(
        &self,
        ws: &WorkspaceHandle,
        _session_id: Option<&str>,
    ) -> WorkspaceResult<Self::Response> {
        let cwd = git_op_cwd(ws, &self.git_root).await?;
        crate::session::git::stash(&cwd, self.include_untracked)
            .await
            .map_err(|e| WorkspaceError::HubError(e.to_string()))
    }
}
#[async_trait]
impl WorkspaceOp for GitInfoReq {
    async fn execute(
        &self,
        ws: &WorkspaceHandle,
        _session_id: Option<&str>,
    ) -> WorkspaceResult<Self::Response> {
        let cwd = git_op_cwd(ws, &self.git_root).await?;
        crate::session::git::git_info(&cwd)
            .await
            .map_err(|e| WorkspaceError::HubError(e.to_string()))
    }
}
#[async_trait]
impl WorkspaceOp for GitBranchesReq {
    async fn execute(
        &self,
        ws: &WorkspaceHandle,
        _session_id: Option<&str>,
    ) -> WorkspaceResult<Self::Response> {
        let cwd = git_op_cwd(ws, &self.git_root).await?;
        crate::session::git::list_branches(&cwd)
            .await
            .map_err(|e| WorkspaceError::HubError(e.to_string()))
    }
}
#[async_trait]
impl WorkspaceOp for GitCollectChangesReq {
    async fn execute(
        &self,
        _ws: &WorkspaceHandle,
        _session_id: Option<&str>,
    ) -> WorkspaceResult<Self::Response> {
        {
            return Err(WorkspaceError::HubError(
                "git collect changes is unavailable in this build".to_string(),
            ));
        }
    }
}
#[async_trait]
impl WorkspaceOp for GitResolveRootReq {
    async fn execute(
        &self,
        _ws: &WorkspaceHandle,
        _session_id: Option<&str>,
    ) -> WorkspaceResult<Self::Response> {
        Ok(crate::session::git::find_git_root_from_path(&self.cwd).ok())
    }
}
#[async_trait]
impl WorkspaceOp for GitCurrentCommitReq {
    async fn execute(
        &self,
        _ws: &WorkspaceHandle,
        _session_id: Option<&str>,
    ) -> WorkspaceResult<Self::Response> {
        Ok(crate::session::git::get_current_commit(&self.git_root).await)
    }
}
#[async_trait]
impl WorkspaceOp for DetectVcsKindReq {
    async fn execute(
        &self,
        _ws: &WorkspaceHandle,
        _session_id: Option<&str>,
    ) -> WorkspaceResult<Self::Response> {
        Ok(crate::session::git::detect_vcs_kind(&self.path))
    }
}
#[async_trait]
impl WorkspaceOp for GitCheckoutCommitReq {
    async fn execute(
        &self,
        _ws: &WorkspaceHandle,
        _session_id: Option<&str>,
    ) -> WorkspaceResult<Self::Response> {
        Ok(crate::session::git::checkout_commit_with_fetch(
            &self.git_root,
            &self.head_commit,
            self.stash_if_dirty,
        )
        .await)
    }
}
workspace_rpc!(
    PrepareWorktreeFromWorktreeReq,
    "workspace.prepare_worktree_from_worktree",
    PrepareWorktreeFromWorktreeResponse,
    // Validation and path resolution only; the fork itself is the (Mutation) `worktree_create_from_worktree_sync` that follows
    Read
);
#[async_trait]
impl WorkspaceOp for PrepareWorktreeFromWorktreeReq {
    async fn execute(
        &self,
        _ws: &WorkspaceHandle,
        _session_id: Option<&str>,
    ) -> WorkspaceResult<Self::Response> {
        let result = crate::worktree::prepare_worktree_from_worktree(&self.inner).await;
        match result.response {
            Ok(resp) => Ok(PrepareWorktreeFromWorktreeResponse {
                spawn_task: result.spawn_task,
                response: Some(
                    serde_json::to_value(&resp)
                        .map_err(|e| WorkspaceError::HubError(e.to_string()))?,
                ),
                error: None,
            }),
            Err(e) => Ok(PrepareWorktreeFromWorktreeResponse {
                spawn_task: false,
                response: None,
                error: Some(e.to_string()),
            }),
        }
    }
}
#[async_trait]
impl WorkspaceOp for CreateWorktreeFromWorktreeSyncReq {
    async fn execute(
        &self,
        _ws: &WorkspaceHandle,
        _session_id: Option<&str>,
    ) -> WorkspaceResult<Self::Response> {
        let req = crate::worktree::CreateWorktreeFromWorktreeRequest::from(self.inner.clone());
        crate::worktree::create_worktree_from_worktree_sync(&req)
            .await
            .map_err(|e| WorkspaceError::HubError(e.to_string()))
    }
}
#[async_trait]
impl WorkspaceOp for WorktreeDbRebuildReq {
    async fn execute(
        &self,
        _ws: &WorkspaceHandle,
        _session_id: Option<&str>,
    ) -> WorkspaceResult<Self::Response> {
        let report = crate::worktree::worktree_db_rebuild()
            .map_err(|e| WorkspaceError::HubError(e.to_string()))?;
        serde_json::to_value(report).map_err(|e| WorkspaceError::HubError(e.to_string()))
    }
}
#[async_trait]
impl WorkspaceOp for WorktreeDbPathReq {
    async fn execute(
        &self,
        _ws: &WorkspaceHandle,
        _session_id: Option<&str>,
    ) -> WorkspaceResult<Self::Response> {
        let path = crate::worktree::worktree_db_path()
            .map_err(|e| WorkspaceError::HubError(e.to_string()))?;
        Ok(WorktreeDbPathResponse {
            path: Some(path.display().to_string()),
        })
    }
}
#[async_trait]
impl WorkspaceOp for HunkSingleActionReq {
    async fn execute(
        &self,
        ws: &WorkspaceHandle,
        session_id: Option<&str>,
    ) -> WorkspaceResult<Self::Response> {
        let hunk_id = xai_hunk_tracker::types::HunkId::from_string(self.action.hunk_id.clone());
        let hunk_action = tracker_action(self.action.action);
        session_tracker(ws, session_id)?
            .hunk_action(hunk_id, hunk_action)
            .await
            .map_err(|e| WorkspaceError::HunkActionFailed(e.to_string()))?;
        Ok(HunkActionResponse {})
    }
}
#[async_trait]
impl WorkspaceOp for HunkFileActionReq {
    async fn execute(
        &self,
        ws: &WorkspaceHandle,
        session_id: Option<&str>,
    ) -> WorkspaceResult<Self::Response> {
        let hunk_action = tracker_action(self.action);
        let affected = session_tracker(ws, session_id)?
            .file_action(std::path::PathBuf::from(&self.path), hunk_action)
            .await
            .map_err(|e| WorkspaceError::HunkActionFailed(e.to_string()))?;
        Ok(BulkHunkActionResponse {
            affected: affected.iter().map(|id| id.as_str().to_owned()).collect(),
        })
    }
}
#[async_trait]
impl WorkspaceOp for HunkTurnActionReq {
    async fn execute(
        &self,
        ws: &WorkspaceHandle,
        session_id: Option<&str>,
    ) -> WorkspaceResult<Self::Response> {
        let hunk_action = tracker_action(self.action);
        let affected = session_tracker(ws, session_id)?
            .turn_action(self.prompt_index, hunk_action)
            .await
            .map_err(|e| WorkspaceError::HunkActionFailed(e.to_string()))?;
        Ok(BulkHunkActionResponse {
            affected: affected.iter().map(|id| id.as_str().to_owned()).collect(),
        })
    }
}
#[async_trait]
impl WorkspaceOp for HunkAllActionReq {
    async fn execute(
        &self,
        ws: &WorkspaceHandle,
        session_id: Option<&str>,
    ) -> WorkspaceResult<Self::Response> {
        let hunk_action = tracker_action(self.action);
        let affected = session_tracker(ws, session_id)?
            .all_action(hunk_action)
            .await
            .map_err(|e| WorkspaceError::HunkActionFailed(e.to_string()))?;
        Ok(BulkHunkActionResponse {
            affected: affected.iter().map(|id| id.as_str().to_owned()).collect(),
        })
    }
}
#[async_trait]
impl WorkspaceOp for HunkGetAllFileContentsReq {
    async fn execute(
        &self,
        ws: &WorkspaceHandle,
        session_id: Option<&str>,
    ) -> WorkspaceResult<Self::Response> {
        Ok(session_tracker(ws, session_id)?
            .get_all_file_contents()
            .await
            .into_iter()
            .map(file_content_entry_to_wire)
            .collect())
    }
}
#[async_trait]
impl WorkspaceOp for HunkGetSessionSummaryReq {
    async fn execute(
        &self,
        ws: &WorkspaceHandle,
        session_id: Option<&str>,
    ) -> WorkspaceResult<Self::Response> {
        Ok(session_summary_to_wire(
            session_tracker(ws, session_id)?.get_session_summary().await,
        ))
    }
}
#[async_trait]
impl WorkspaceOp for HunkGetAllHunksReq {
    async fn execute(
        &self,
        ws: &WorkspaceHandle,
        session_id: Option<&str>,
    ) -> WorkspaceResult<Self::Response> {
        let hunks = session_tracker(ws, session_id)?.get_all_hunks().await;
        Ok(hunks.iter().map(|arc| hunk_to_wire(arc)).collect())
    }
}
#[async_trait]
impl WorkspaceOp for HunkGetStagedFilesReq {
    async fn execute(
        &self,
        ws: &WorkspaceHandle,
        session_id: Option<&str>,
    ) -> WorkspaceResult<Self::Response> {
        let files = session_tracker(ws, session_id)?.get_staged_files().await;
        Ok(files
            .iter()
            .map(|p| p.to_string_lossy().to_string())
            .collect())
    }
}
#[async_trait]
impl WorkspaceOp for HunkGetFilteredHunksReq {
    async fn execute(
        &self,
        ws: &WorkspaceHandle,
        session_id: Option<&str>,
    ) -> WorkspaceResult<Self::Response> {
        let all_hunks = session_tracker(ws, session_id)?.get_all_hunks().await;
        let filtered: Vec<HunkWire> = all_hunks
            .into_iter()
            .filter(|h| {
                if let Some(ref path) = self.path
                    && !h.path.to_string_lossy().contains(path.as_str())
                {
                    return false;
                }
                if let Some(ref source) = self.source {
                    let source_str = format!("{:?}", h.source);
                    if !source_str.to_lowercase().contains(&source.to_lowercase()) {
                        return false;
                    }
                }
                true
            })
            .map(|arc| hunk_to_wire(&arc))
            .collect();
        let total = filtered.len();
        Ok(FilteredHunksResponse {
            hunks: filtered,
            total,
        })
    }
}
#[async_trait]
impl WorkspaceOp for HunkGetFileSummariesReq {
    async fn execute(
        &self,
        ws: &WorkspaceHandle,
        session_id: Option<&str>,
    ) -> WorkspaceResult<Self::Response> {
        let all_hunks = session_tracker(ws, session_id)?.get_all_hunks().await;
        let mut file_map: std::collections::HashMap<String, (usize, bool)> =
            std::collections::HashMap::new();
        for h in &all_hunks {
            let path_str = h.path.to_string_lossy().to_string();
            let is_agent = matches!(
                h.source,
                xai_hunk_tracker::types::HunkSource::AgentEdit { .. }
            );
            let entry = file_map.entry(path_str).or_insert((0, false));
            entry.0 += 1;
            if is_agent {
                entry.1 = true;
            }
        }
        Ok(file_map
            .into_iter()
            .map(|(path, (hunk_count, is_agent_file))| FileSummary {
                path,
                hunk_count,
                is_agent_file,
            })
            .collect())
    }
}
#[async_trait]
impl WorkspaceOp for FuzzyOpenReq {
    async fn execute(
        &self,
        ws: &WorkspaceHandle,
        _session_id: Option<&str>,
    ) -> WorkspaceResult<Self::Response> {
        let search_id = ws
            .fuzzy_open(
                self.root.as_deref(),
                self.request_id.clone(),
                self.hidden,
                self.session_id.clone(),
                self.target_client_id.clone(),
            )
            .await;
        Ok(search_id)
    }
}
#[async_trait]
impl WorkspaceOp for FuzzyChangeReq {
    async fn execute(
        &self,
        ws: &WorkspaceHandle,
        _session_id: Option<&str>,
    ) -> WorkspaceResult<Self::Response> {
        let Some((min_generation, has_query, query_version)) = ws
            .fuzzy_change(&self.search_id, &self.query, self.dirs_only)
            .await
        else {
            return Ok(false);
        };
        let ws = ws.clone();
        let search_id = self.search_id.clone();
        let limit = self.limit.unwrap_or(100);
        tokio::spawn(async move {
            ws.run_fuzzy_notifications(search_id, min_generation, has_query, query_version, limit)
                .await;
        });
        Ok(true)
    }
}
#[async_trait]
impl WorkspaceOp for FuzzyCloseReq {
    async fn execute(
        &self,
        ws: &WorkspaceHandle,
        _session_id: Option<&str>,
    ) -> WorkspaceResult<Self::Response> {
        Ok(ws.fuzzy_close(&self.search_id).await)
    }
}
#[async_trait]
impl WorkspaceOp for ContentSearchRequest {
    async fn execute(
        &self,
        ws: &WorkspaceHandle,
        _session_id: Option<&str>,
    ) -> WorkspaceResult<Self::Response> {
        let cwd = match &self.cwd {
            Some(c) => c.clone(),
            None => ws.root_cwd()?,
        };
        let context_id = self
            .context_id
            .clone()
            .unwrap_or_else(|| "agent".to_string());
        let params: crate::file_system::ContentSearchParams = self.clone().into();
        ws.run_content_search(cwd, context_id, params).await
    }
}
/// The `hooks` map is private, so a serde round-trip stands in for field-by-field construction.
fn hook_registry_to_wire(
    registry: &xai_grok_hooks::discovery::HookRegistry,
) -> WorkspaceResult<HookRegistryWire> {
    let value =
        serde_json::to_value(registry).map_err(|e| WorkspaceError::HubError(e.to_string()))?;
    serde_json::from_value(value).map_err(|e| WorkspaceError::HubError(e.to_string()))
}
/// Inverse of [`hook_registry_to_wire`].
/// Unknown event keys (a newer peer) are dropped so one can't fail the whole decode, and matchers are recompiled fail-closed after decoding.
fn wire_to_hook_registry(
    wire: &HookRegistryWire,
) -> WorkspaceResult<xai_grok_hooks::discovery::HookRegistry> {
    let dropped: Vec<&str> = wire
        .hooks
        .keys()
        .filter_map(|event| match event {
            HookEventNameWire::Unknown(name) => Some(name.as_str()),
            _ => None,
        })
        .collect();
    if !dropped.is_empty() {
        tracing::debug!(
            dropped_count = dropped.len(),
            dropped_events = ?dropped,
            "dropping unknown hook event keys from peer wire registry"
        );
    }
    let known = HookRegistryWire {
        hooks: wire
            .hooks
            .iter()
            .filter(|(event, _)| !matches!(event, HookEventNameWire::Unknown(_)))
            .map(|(event, specs)| (event.clone(), specs.clone()))
            .collect(),
    };
    let value =
        serde_json::to_value(&known).map_err(|e| WorkspaceError::HubError(e.to_string()))?;
    let mut registry: xai_grok_hooks::discovery::HookRegistry =
        serde_json::from_value(value).map_err(|e| WorkspaceError::HubError(e.to_string()))?;
    registry.recompile_matchers();
    Ok(registry)
}
#[async_trait]
impl WorkspaceOp for HookRegistryReq {
    async fn execute(
        &self,
        ws: &WorkspaceHandle,
        _session_id: Option<&str>,
    ) -> WorkspaceResult<Self::Response> {
        hook_registry_to_wire(&ws.hook_registry())
    }
}
#[async_trait]
impl WorkspaceOp for CreateWorktreeRequest {
    async fn execute(
        &self,
        _ws: &WorkspaceHandle,
        _session_id: Option<&str>,
    ) -> WorkspaceResult<Self::Response> {
        let result = crate::worktree::prepare_worktree_creation(self).await;
        match result.response {
            Ok(resp) => {
                serde_json::to_value(resp).map_err(|e| WorkspaceError::HubError(e.to_string()))
            }
            Err(e) => Err(WorkspaceError::HubError(e.to_string())),
        }
    }
}
#[async_trait]
impl WorkspaceOp for RemoveWorktreeRequest {
    async fn execute(
        &self,
        _ws: &WorkspaceHandle,
        _session_id: Option<&str>,
    ) -> WorkspaceResult<Self::Response> {
        let copy_ctx = crate::worktree::BackgroundCopyContext::new();
        let result = crate::worktree::remove_worktree(self, &copy_ctx)
            .await
            .map_err(|e| WorkspaceError::HubError(e.to_string()))?;
        serde_json::to_value(result).map_err(|e| WorkspaceError::HubError(e.to_string()))
    }
}
#[async_trait]
impl WorkspaceOp for ApplyWorktreeRequest {
    async fn execute(
        &self,
        _ws: &WorkspaceHandle,
        _session_id: Option<&str>,
    ) -> WorkspaceResult<Self::Response> {
        let result = crate::worktree::apply_worktree(self)
            .await
            .map_err(|e| WorkspaceError::HubError(e.to_string()))?;
        serde_json::to_value(result).map_err(|e| WorkspaceError::HubError(e.to_string()))
    }
}
#[async_trait]
impl WorkspaceOp for WorktreeListReq {
    async fn execute(
        &self,
        _ws: &WorkspaceHandle,
        _session_id: Option<&str>,
    ) -> WorkspaceResult<Self::Response> {
        let records =
            crate::worktree::list_worktrees(self.repo.as_deref(), &self.types, self.include_all)
                .map_err(|e| WorkspaceError::HubError(e.to_string()))?;
        serde_json::to_value(records).map_err(|e| WorkspaceError::HubError(e.to_string()))
    }
}
#[async_trait]
impl WorkspaceOp for WorktreeShowReq {
    async fn execute(
        &self,
        _ws: &WorkspaceHandle,
        _session_id: Option<&str>,
    ) -> WorkspaceResult<Self::Response> {
        let record = crate::worktree::show_worktree(&self.id_or_path)
            .map_err(|e| WorkspaceError::HubError(e.to_string()))?;
        serde_json::to_value(record).map_err(|e| WorkspaceError::HubError(e.to_string()))
    }
}
#[async_trait]
impl WorkspaceOp for WorktreeGcReq {
    async fn execute(
        &self,
        _ws: &WorkspaceHandle,
        _session_id: Option<&str>,
    ) -> WorkspaceResult<Self::Response> {
        let (dry_run, max_age_secs, force) = (self.dry_run, self.max_age_secs, self.force);
        let span = tracing::Span::current();
        let report = tokio::task::spawn_blocking(move || {
            span.in_scope(|| crate::worktree::gc_worktrees_mgmt(dry_run, max_age_secs, force))
        })
        .await
        .map_err(|e| WorkspaceError::HubError(e.to_string()))?
        .map_err(|e| WorkspaceError::HubError(e.to_string()))?;
        serde_json::to_value(report).map_err(|e| WorkspaceError::HubError(e.to_string()))
    }
}
#[async_trait]
impl WorkspaceOp for WorktreeDbStatsReq {
    async fn execute(
        &self,
        _ws: &WorkspaceHandle,
        _session_id: Option<&str>,
    ) -> WorkspaceResult<Self::Response> {
        let stats = crate::worktree::worktree_db_stats()
            .map_err(|e| WorkspaceError::HubError(e.to_string()))?;
        serde_json::to_value(stats).map_err(|e| WorkspaceError::HubError(e.to_string()))
    }
}
/// Local workspace operations handle wrapping a [`WorkspaceHandle`].
#[derive(Clone)]
pub enum WorkspaceOps {
    /// Local in-process mode: extensions dispatch through the handle, tool calls through the workspace session's toolset.
    Local { handle: WorkspaceHandle },
}
impl WorkspaceOps {
    /// Extensions dispatch through the handle immediately.
    /// Tool calls require a workspace session.
    /// Call [`bind_local_session`](Self::bind_local_session) after building the agent to install the toolset.
    pub fn local(handle: WorkspaceHandle) -> Self {
        Self::Local { handle }
    }
    /// Access the underlying workspace handle.
    pub fn workspace_handle(&self) -> Option<&WorkspaceHandle> {
        let Self::Local { handle } = self;
        Some(handle)
    }
    /// Create the workspace session and bind the agent's toolset for local mode, reusing the agent's hunk tracker so queries do not see a duplicate.
    /// `cwd` and `hunk_tracker` are only used on first create; a re-bind only replaces the toolset. The session's own terminal backend is never adopted, or teardown would SIGKILL one the shell shares.
    /// Last writer wins, so a caller binds only once it owns the id: the shell binds from the installer after
    /// the registry accepts the install, not from the spawning actor, so overlapping installs do not race here;
    /// the actor re-binds only as the owner, on its own rebuild.
    pub fn bind_local_session(
        &self,
        session_id: &str,
        cwd: std::path::PathBuf,
        hunk_tracker: xai_hunk_tracker::HunkTrackerHandle,
        toolset: Arc<xai_grok_tools::registry::types::FinalizedToolset>,
        viewer_ctx: Option<xai_tool_runtime::WorkspaceViewerContext>,
    ) -> WorkspaceResult<bool> {
        let Self::Local { handle } = self;
        for _ in 0..2 {
            if handle.replace_session_toolset_if_mapped(session_id, Arc::clone(&toolset)) {
                return Ok(true);
            }
            match handle.create_session_with_tracker_and_viewer_ctx(
                session_id,
                cwd.clone(),
                hunk_tracker.clone(),
                None,
                crate::capability::CapabilityMode::All,
                viewer_ctx.clone(),
            ) {
                Ok(_) | Err(WorkspaceError::SessionAlreadyExists(_)) => {}
                Err(e) => return Err(e),
            }
        }
        if handle.replace_session_toolset_if_mapped(session_id, toolset) {
            return Ok(true);
        }
        Err(WorkspaceError::SessionNotFound(session_id.to_owned()))
    }
    /// Release the workspace session.
    pub fn end_local_session(&self, session_id: &str) {
        let Self::Local { handle } = self;
        handle.on_session_ended(session_id);
        if let Err(e) = handle.drop_session(session_id, session_id) {
            tracing::debug!(%session_id, error = %e, "end_local_session: drop_session failed (expected if never bound)");
        }
    }
    /// [`Self::end_local_session`] only while `bound` is still the session's toolset; returns whether it released.
    pub fn end_local_session_if_bound(
        &self,
        session_id: &str,
        bound: &Arc<xai_grok_tools::registry::types::FinalizedToolset>,
    ) -> bool {
        let Self::Local { handle } = self;
        handle.drop_session_if_bound(session_id, bound)
    }
    pub async fn on_before_turn(
        &self,
        session_id: &str,
        payload: &xai_tool_protocol::turn_hook::BeforeTurnPayload,
    ) {
        let Self::Local { handle } = self;
        handle.on_before_turn(session_id, payload).await;
    }
    pub async fn on_after_turn(
        &self,
        session_id: &str,
        payload: &xai_tool_protocol::turn_hook::AfterTurnPayload,
    ) {
        let Self::Local { handle } = self;
        handle.on_after_turn(session_id, payload).await;
    }
    /// Dispatch a typed operation locally against the workspace handle.
    pub async fn dispatch<Op: WorkspaceOp>(
        &self,
        op: &Op,
        session_id: Option<&str>,
    ) -> WorkspaceResult<Op::Response> {
        let Self::Local { handle } = self;
        tracing::debug!(method = Op::METHOD, mode = "local", "WorkspaceOps::dispatch");
        op.execute(handle, session_id).await
    }
    /// Own binary version.
    pub fn server_version(&self) -> Option<String> {
        Some(xai_grok_version::VERSION.to_owned())
    }
    /// `GitStatusFormat::Prompt` gives compact JSON string output; `GitStatusFormat::Structured` (default) gives structured `GitStatusData`.
    pub async fn git_status_ext(
        &self,
        req: &GitStatusExtReq,
    ) -> WorkspaceResult<GitStatusExtResponse> {
        self.dispatch(req, None).await
    }
    /// List provisioned repos from the in-sandbox manifest.
    pub async fn repos_list(&self) -> WorkspaceResult<ReposListResponse> {
        self.dispatch(&ReposListReq {}, None).await
    }
    pub async fn hook_registry(&self) -> WorkspaceResult<xai_grok_hooks::discovery::HookRegistry> {
        let wire = self.dispatch(&HookRegistryReq {}, None).await?;
        wire_to_hook_registry(&wire)
    }
    /// Dispatch a tool call through the workspace session's [`FinalizedToolset`](xai_grok_tools::registry::types::FinalizedToolset) (in-process).
    /// Requires `session_id` to look up the session.
    pub async fn call_tool(
        &self,
        name: &str,
        args: Value,
        call_id: &str,
        session_id: Option<&str>,
    ) -> Result<ToolRunResult, xai_tool_runtime::ToolError> {
        let mut ctx = xai_tool_runtime::ToolCallContext::default();
        ctx.call_id = xai_tool_protocol::ToolCallId::new(call_id.to_owned()).unwrap_or(ctx.call_id);
        self.call_tool_with_context(name, args, session_id, ctx)
            .await
    }
    /// Local dispatch keeps the caller's context.
    pub async fn call_tool_with_context(
        &self,
        name: &str,
        args: Value,
        session_id: Option<&str>,
        ctx: xai_tool_runtime::ToolCallContext,
    ) -> Result<ToolRunResult, xai_tool_runtime::ToolError> {
        let Self::Local { handle } = self;
        let session_id = session_id.ok_or_else(|| {
            xai_tool_runtime::ToolError::custom(
                "missing_session",
                "session_id required for local tool dispatch",
            )
        })?;
        let session = handle.session(session_id).ok_or_else(|| {
            xai_tool_runtime::ToolError::custom(
                "session_not_found",
                format!(
                    "workspace session not found: {session_id} \
                     — call bind_local_session() first"
                ),
            )
        })?;
        session.toolset().call_with_context(name, args, ctx).await
    }
}
#[cfg(any(test, feature = "test-support"))]
impl WorkspaceOps {
    /// Test variant backed by a temp dir. Supports extension dispatch (`dispatch()`). Tool calls via `call_tool()` require a workspace session; call `bind_local_session()` with a test toolset first.
    pub fn for_test() -> Self {
        Self::Local {
            handle: WorkspaceHandle::for_test(),
        }
    }
    /// Like [`Self::for_test`] but rooted at `root`.
    pub fn for_test_in(root: &std::path::Path) -> Self {
        Self::Local {
            handle: WorkspaceHandle::for_test_in(root),
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    /// The reported bug: every window's git queries ran against the workspace launch directory.
    /// `git_op_cwd` must return the per-session repo the client sends, and only fall back to the workspace root when none is given.
    #[tokio::test]
    async fn git_op_cwd_uses_explicit_git_root_per_window() {
        let ops = WorkspaceOps::for_test();
        let WorkspaceOps::Local { handle } = &ops;
        let workspace_root = handle.root_cwd().unwrap();
        let window_a = std::path::PathBuf::from("/repos/xai-main");
        let window_b = std::path::PathBuf::from("/repos/xai-main-2");
        assert_eq!(
            git_op_cwd(handle, &Some(window_a.clone())).await.unwrap(),
            window_a
        );
        assert_eq!(
            git_op_cwd(handle, &Some(window_b.clone())).await.unwrap(),
            window_b
        );
        assert_eq!(git_op_cwd(handle, &None).await.unwrap(), workspace_root);
    }
    #[tokio::test]
    async fn repos_list_reads_real_manifest_empty_one_and_many() {
        let tmp = tempfile::tempdir().unwrap();
        let ops = WorkspaceOps::for_test_in(tmp.path());
        let empty = ops.repos_list().await.expect("empty list");
        assert!(empty.repos.is_empty(), "missing manifest → empty list");
        assert_eq!(
            empty.version,
            xai_grok_workspace_types::rpc::repos::REPOS_MANIFEST_VERSION
        );
        let one = RepoManifest::new(vec![ProvisionedRepo {
            name: "app".into(),
            repository: "acme/app".into(),
            mount_path: "/workspace/app".into(),
            base_branch: "main".into(),
            session_branch: "conv/1".into(),
            repo_backend: None,
        }]);
        std::fs::create_dir_all(tmp.path().join(".mlx-agent")).unwrap();
        std::fs::write(
            tmp.path()
                .join(".mlx-agent")
                .join(xai_grok_workspace_types::rpc::repos::REPOS_MANIFEST_FILENAME),
            one.to_json_bytes().unwrap(),
        )
        .unwrap();
        let listed = ops.repos_list().await.expect("one repo");
        assert_eq!(one.repos, listed.repos);
        assert_eq!(one.version, listed.version);
        let many = RepoManifest::new(vec![
            ProvisionedRepo {
                name: "app".into(),
                repository: "acme/app".into(),
                mount_path: "/workspace/app".into(),
                base_branch: "main".into(),
                session_branch: "conv/1".into(),
                repo_backend: None,
            },
            ProvisionedRepo {
                name: "lib".into(),
                repository: "acme/lib".into(),
                mount_path: "/workspace/lib".into(),
                base_branch: "develop".into(),
                session_branch: "feat/x".into(),
                repo_backend: None,
            },
        ]);
        std::fs::write(
            tmp.path()
                .join(".mlx-agent")
                .join(xai_grok_workspace_types::rpc::repos::REPOS_MANIFEST_FILENAME),
            many.to_json_bytes().unwrap(),
        )
        .unwrap();
        let listed = ops.repos_list().await.expect("many repos");
        assert_eq!(many.repos, listed.repos);
        assert_eq!(many.version, listed.version);
    }
    #[tokio::test]
    async fn repos_list_walks_up_from_rewritten_cwd() {
        let tmp = tempfile::tempdir().unwrap();
        let sandbox_ws = tmp.path();
        let agent_cwd = sandbox_ws.join("app");
        std::fs::create_dir_all(&agent_cwd).unwrap();
        let one = RepoManifest::new(vec![ProvisionedRepo {
            name: "app".into(),
            repository: "acme/app".into(),
            mount_path: "/workspace/app".into(),
            base_branch: "".into(),
            session_branch: "conv/1".into(),
            repo_backend: None,
        }]);
        std::fs::create_dir_all(sandbox_ws.join(".mlx-agent")).unwrap();
        std::fs::write(
            sandbox_ws
                .join(".mlx-agent")
                .join(xai_grok_workspace_types::rpc::repos::REPOS_MANIFEST_FILENAME),
            one.to_json_bytes().unwrap(),
        )
        .unwrap();
        let grokmark = RepoManifest::new(vec![ProvisionedRepo {
            name: "grokmark".into(),
            repository: "acme/grokmark".into(),
            mount_path: "/workspace/grokmark".into(),
            base_branch: "".into(),
            session_branch: "conv/1".into(),
            repo_backend: None,
        }]);
        std::fs::create_dir_all(agent_cwd.join(".grok")).unwrap();
        std::fs::write(
            agent_cwd.join(".grok").join("repos.json"),
            grokmark.to_json_bytes().unwrap(),
        )
        .unwrap();
        let ops = WorkspaceOps::for_test_in(&agent_cwd);
        let listed = ops.repos_list().await.expect("walk up to sandbox ws");
        assert_eq!(one.repos, listed.repos, "a .grok/repos.json is never read");
    }
    #[test]
    fn repos_manifest_search_paths_stops_at_sandbox_workspace_root() {
        let _lock = crate::ENV_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let home = tempfile::tempdir().unwrap();
        let _home = crate::TestEnvGuard::set("HOME", home.path());
        let _unset_grok = crate::TestEnvGuard::unset("GROK_HOME");
        let dirs = repos_manifest_search_paths(std::path::Path::new("/workspace/app"));
        assert_eq!(
            dirs,
            vec![
                std::path::PathBuf::from("/workspace/app/.mlx-agent/repos.json"),
                std::path::PathBuf::from("/workspace/.mlx-agent/repos.json"),
            ]
        );
    }
    #[test]
    fn repos_manifest_search_paths_keeps_sandbox_root_when_home_unset() {
        let _lock = crate::ENV_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _home = crate::TestEnvGuard::unset("HOME");
        let _unset_grok = crate::TestEnvGuard::unset("GROK_HOME");
        let dirs = repos_manifest_search_paths(std::path::Path::new("/workspace/app"));
        assert!(
            dirs.contains(&std::path::PathBuf::from(
                "/workspace/app/.mlx-agent/repos.json"
            )),
            "agent cwd must still be probed: {dirs:?}"
        );
        assert!(
            dirs.contains(&std::path::PathBuf::from(
                "/workspace/.mlx-agent/repos.json"
            )),
            "sandbox root manifest must not be treated as user-global when HOME is unset: {dirs:?}"
        );
    }
    #[test]
    fn repos_manifest_search_paths_skips_user_global_grok_home() {
        let _lock = crate::ENV_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let home = tempfile::tempdir().unwrap();
        let _home = crate::TestEnvGuard::set("HOME", home.path());
        let _unset_grok = crate::TestEnvGuard::unset("GROK_HOME");
        let start = home.path().join("src").join("org").join("app");
        let dirs = repos_manifest_search_paths(&start);
        let manifest = |dir: std::path::PathBuf| dir.join(".mlx-agent").join("repos.json");
        assert!(dirs.contains(&manifest(start.clone())));
        assert!(dirs.contains(&manifest(home.path().join("src").join("org"))));
        assert!(dirs.contains(&manifest(home.path().join("src"))));
        assert!(
            !dirs
                .iter()
                .any(|d| d.starts_with(home.path().join(".mlx-agent"))),
            "must not probe the agent home's repos.json: {dirs:?}"
        );
    }
    /// The test is sync and uses `block_on` so `ENV_TEST_LOCK` is not held across `.await` (clippy `await_holding_lock`).
    #[test]
    fn repos_list_does_not_load_user_global_manifest() {
        let _lock = crate::ENV_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let home = tempfile::tempdir().unwrap();
        let _home = crate::TestEnvGuard::set("HOME", home.path());
        let _unset_grok = crate::TestEnvGuard::unset("GROK_HOME");
        let global = RepoManifest::new(vec![ProvisionedRepo {
            name: "global".into(),
            repository: "acme/global".into(),
            mount_path: "/unrelated".into(),
            base_branch: "main".into(),
            session_branch: "x".into(),
            repo_backend: None,
        }]);
        for folder in [".grok", ".mlx-agent"] {
            std::fs::create_dir_all(home.path().join(folder)).unwrap();
            std::fs::write(
                home.path().join(folder).join("repos.json"),
                global.to_json_bytes().unwrap(),
            )
            .unwrap();
        }
        let agent_cwd = home.path().join("src").join("app");
        std::fs::create_dir_all(&agent_cwd).unwrap();
        let ops = WorkspaceOps::for_test_in(&agent_cwd);
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("test runtime");
        let listed = rt.block_on(ops.repos_list()).expect("list");
        assert!(
            listed.repos.is_empty(),
            "missing workspace manifest must not fall back to a home repos.json: {:?}",
            listed.repos
        );
    }
    /// Regression: a long-lived (leader) workspace must reclaim the per-session `FinalizedToolset` when a session ends.
    /// The toolset transitively pins the MCP tools, `McpState`, and the `events.jsonl` `EventWriter`. `bind_local_session` installs the toolset on a leader-level workspace session.
    #[tokio::test]
    async fn end_local_session_drops_bound_toolset() {
        let ops = WorkspaceOps::for_test();
        let WorkspaceOps::Local { handle } = &ops;
        let sid = "sess-teardown";
        let toolset = std::sync::Arc::new(
            xai_grok_tools::registry::types::FinalizedToolset::empty_for_test(),
        );
        let weak = std::sync::Arc::downgrade(&toolset);
        ops.bind_local_session(
            sid,
            handle.root_cwd().unwrap(),
            xai_hunk_tracker::HunkTrackerHandle::noop(),
            toolset,
            None,
        )
        .expect("bind should succeed");
        assert!(handle.session(sid).is_some(), "session must be bound");
        assert!(
            weak.upgrade().is_some(),
            "workspace session must hold the toolset"
        );
        ops.end_local_session(sid);
        assert!(
            handle.session(sid).is_none(),
            "end_local_session must remove the workspace session"
        );
        assert!(
            weak.upgrade().is_none(),
            "end_local_session must drop the toolset (no leaked holder)"
        );
    }
    /// A rolled-back spawn releases the binding it took, never one a later spawn re-bound under the same id.
    #[tokio::test]
    async fn end_local_session_if_bound_releases_only_the_named_toolset() {
        let ops = WorkspaceOps::for_test();
        let WorkspaceOps::Local { handle } = &ops;
        let sid = "sess-owner-checked";
        let bind = |toolset: &Arc<xai_grok_tools::registry::types::FinalizedToolset>| {
            ops.bind_local_session(
                sid,
                handle.root_cwd().unwrap(),
                xai_hunk_tracker::HunkTrackerHandle::noop(),
                Arc::clone(toolset),
                None,
            )
            .expect("bind should succeed");
        };
        let first = Arc::new(xai_grok_tools::registry::types::FinalizedToolset::empty_for_test());
        let second = Arc::new(xai_grok_tools::registry::types::FinalizedToolset::empty_for_test());
        bind(&first);
        bind(&second);
        assert!(
            !ops.end_local_session_if_bound(sid, &first),
            "a superseded toolset must not release the successor's binding"
        );
        let bound = handle.session(sid).expect("successor binding survives");
        assert!(Arc::ptr_eq(&bound.toolset(), &second));
        drop(bound);
        assert!(
            ops.end_local_session_if_bound(sid, &second),
            "the bound toolset releases its own binding"
        );
        assert!(handle.session(sid).is_none());
        assert!(
            !ops.end_local_session_if_bound(sid, &second),
            "an unbound id has nothing to release"
        );
    }
    /// The bind side of the protocol: a rollback that unmaps the id after a bind saw it mapped must
    /// leave the bind creating the session, not failing with `SessionNotFound`.
    #[tokio::test]
    async fn bind_local_session_creates_when_a_rollback_unmapped_the_id() {
        let ops = WorkspaceOps::for_test();
        let WorkspaceOps::Local { handle } = &ops;
        let sid = "sess-bind-after-unmap";
        let first = Arc::new(xai_grok_tools::registry::types::FinalizedToolset::empty_for_test());
        let second = Arc::new(xai_grok_tools::registry::types::FinalizedToolset::empty_for_test());
        assert!(
            !handle.replace_session_toolset_if_mapped(sid, Arc::clone(&first)),
            "an unmapped id has nothing to swap"
        );
        ops.bind_local_session(
            sid,
            handle.root_cwd().unwrap(),
            xai_hunk_tracker::HunkTrackerHandle::noop(),
            Arc::clone(&first),
            None,
        )
        .expect("first bind creates the session");
        assert!(handle.replace_session_toolset_if_mapped(sid, Arc::clone(&second)));
        let bound = handle.session(sid).expect("swap keeps the session mapped");
        assert!(Arc::ptr_eq(&bound.toolset(), &second));
        drop(bound);
        assert!(ops.end_local_session_if_bound(sid, &second));
        assert!(
            !handle.replace_session_toolset_if_mapped(sid, Arc::clone(&second)),
            "the swap half must report the unmapped id instead of failing"
        );
        ops.bind_local_session(
            sid,
            handle.root_cwd().unwrap(),
            xai_hunk_tracker::HunkTrackerHandle::noop(),
            Arc::clone(&second),
            None,
        )
        .expect("a bind after the unmap creates the session again");
        let bound = handle.session(sid).expect("successor's binding exists");
        assert!(Arc::ptr_eq(&bound.toolset(), &second));
        assert_eq!(1, handle.session_count());
    }
    #[test]
    fn hunk_action_response_round_trip() {
        let resp = HunkActionResponse {};
        let json = serde_json::to_value(&resp).unwrap();
        let recovered: HunkActionResponse = serde_json::from_value(json).unwrap();
        assert_eq!(format!("{recovered:?}"), "HunkActionResponse");
    }
    #[test]
    fn bulk_hunk_action_response_round_trip() {
        let resp = BulkHunkActionResponse {
            affected: vec!["hunk-1".into(), "hunk-2".into()],
        };
        let json = serde_json::to_value(&resp).unwrap();
        let recovered: BulkHunkActionResponse = serde_json::from_value(json).unwrap();
        assert_eq!(recovered.affected, vec!["hunk-1", "hunk-2"]);
    }
    #[test]
    fn filtered_hunks_response_round_trip_empty() {
        let resp = FilteredHunksResponse {
            hunks: vec![],
            total: 0,
        };
        let json = serde_json::to_value(&resp).unwrap();
        let recovered: FilteredHunksResponse = serde_json::from_value(json).unwrap();
        assert!(recovered.hunks.is_empty());
        assert_eq!(recovered.total, 0);
    }
    #[test]
    fn file_summary_round_trip() {
        let summary = FileSummary {
            path: "src/main.rs".into(),
            hunk_count: 3,
            is_agent_file: true,
        };
        let json = serde_json::to_value(&summary).unwrap();
        let recovered: FileSummary = serde_json::from_value(json).unwrap();
        assert_eq!(recovered.path, "src/main.rs");
        assert_eq!(recovered.hunk_count, 3);
        assert!(recovered.is_agent_file);
    }
    #[test]
    fn bulk_hunk_action_response_default() {
        let resp = BulkHunkActionResponse::default();
        assert!(resp.affected.is_empty());
    }
    #[test]
    fn filtered_hunks_response_default() {
        let resp = FilteredHunksResponse::default();
        assert!(resp.hunks.is_empty());
        assert_eq!(resp.total, 0);
    }
    /// A `Hunk`'s wire mirror serializes byte-for-byte like the heavy type.
    #[test]
    fn hunk_to_wire_serializes_identically() {
        use xai_hunk_tracker::types::{Hunk, HunkSource};
        let mut hunk = Hunk::file_created(
            std::path::PathBuf::from("/repo/a.rs"),
            "new\n".to_string(),
            HunkSource::AgentEdit { prompt_index: 2 },
        );
        hunk.old_text = Some("old\n".to_string());
        hunk.patch = Some("@@ -1 +1 @@\n".to_string());
        hunk.selected = true;
        assert_eq!(
            serde_json::to_value(&hunk).unwrap(),
            serde_json::to_value(hunk_to_wire(&hunk)).unwrap()
        );
    }
    /// A `FileContentEntry`'s wire mirror serializes identically (including the `skip_serializing_if` handling on absent baseline content).
    #[test]
    fn file_content_entry_to_wire_serializes_identically() {
        use xai_hunk_tracker::FileContentEntry;
        use xai_hunk_tracker::types::FileContentView;
        let entry = FileContentEntry {
            path: std::path::PathBuf::from("/repo/a.rs"),
            baseline: FileContentView::missing(),
            current: FileContentView::full("x\n".to_string()),
            is_agent_file: true,
            staged: false,
        };
        assert_eq!(
            serde_json::to_value(&entry).unwrap(),
            serde_json::to_value(file_content_entry_to_wire(entry)).unwrap()
        );
    }
    /// A `SessionSummary` (with a turn carrying a hunk) mirrors identically.
    #[test]
    fn session_summary_to_wire_serializes_identically() {
        use std::sync::Arc;
        use xai_hunk_tracker::SessionSummary;
        use xai_hunk_tracker::types::{Hunk, HunkSource, TurnSummary};
        let hunk = Hunk::file_created(
            std::path::PathBuf::from("/repo/a.rs"),
            "x\n".to_string(),
            HunkSource::AgentEdit { prompt_index: 1 },
        );
        let summary = SessionSummary {
            files_modified: 2,
            pending_hunks: 1,
            turns: vec![TurnSummary {
                prompt_index: 1,
                files: vec![std::path::PathBuf::from("/repo/a.rs")],
                pending_hunks: vec![Arc::new(hunk)],
                lines_added: 1,
                lines_removed: 0,
            }],
            ..Default::default()
        };
        assert_eq!(
            serde_json::to_value(&summary).unwrap(),
            serde_json::to_value(session_summary_to_wire(summary)).unwrap()
        );
    }
    /// `HookRegistry` round-trips through the wire mirror in both directions (heavy to wire serializes identically; wire to heavy is the inverse).
    #[test]
    fn hook_registry_wire_round_trip_both_directions() {
        let spec = xai_grok_hooks::config::HookSpec {
            name: "global/safety".to_string(),
            event: xai_grok_hooks::event::HookEventName::PreToolUse,
            handler_type: xai_grok_hooks::config::HandlerType::Command,
            configured_matcher: Some("Bash".to_string()),
            matcher: None,
            enabled: true,
            command: Some(std::path::PathBuf::from("/bin/check.sh")),
            command_raw: Some("${X}/check.sh".to_string()),
            url: None,
            url_raw: None,
            timeout_ms: 5000,
            source_dir: std::path::PathBuf::from("/home/u/.grok/hooks"),
            extra_env: std::collections::HashMap::from([("FOO".to_string(), "bar".to_string())]),
            layer: xai_grok_hooks::config::HookProvenance::File,
        };
        let mut registry = xai_grok_hooks::discovery::HookRegistry::default();
        registry.append_specs(vec![spec]);
        let wire = hook_registry_to_wire(&registry).expect("heavy → wire");
        assert_eq!(
            serde_json::to_value(&registry).unwrap(),
            serde_json::to_value(&wire).unwrap()
        );
        let back = wire_to_hook_registry(&wire).expect("wire → heavy");
        assert_eq!(
            serde_json::to_value(&back).unwrap(),
            serde_json::to_value(&registry).unwrap()
        );
    }
    /// Compile-time drift guard: the lean `HookEventNameWire` can't depend on upstream `HookEventName`. `hook_registry_to_wire`/`wire_to_hook_registry` only couple them at runtime.
    #[test]
    fn hook_event_name_wire_covers_all_upstream_variants() {
        use xai_grok_hooks::event::HookEventName as E;
        fn to_wire(e: E) -> HookEventNameWire {
            match e {
                E::SessionStart => HookEventNameWire::SessionStart,
                E::SessionEnd => HookEventNameWire::SessionEnd,
                E::Stop => HookEventNameWire::Stop,
                E::StopFailure => HookEventNameWire::StopFailure,
                E::StopCancelled => HookEventNameWire::StopCancelled,
                E::PreToolUse => HookEventNameWire::PreToolUse,
                E::PostToolUse => HookEventNameWire::PostToolUse,
                E::PostToolUseFailure => HookEventNameWire::PostToolUseFailure,
                E::PermissionDenied => HookEventNameWire::PermissionDenied,
                E::UserPromptSubmit => HookEventNameWire::UserPromptSubmit,
                E::Notification => HookEventNameWire::Notification,
                E::SubagentStart => HookEventNameWire::SubagentStart,
                E::SubagentStop => HookEventNameWire::SubagentStop,
                E::SubagentEnd => HookEventNameWire::SubagentEnd,
                E::PreCompact => HookEventNameWire::PreCompact,
                E::PostCompact => HookEventNameWire::PostCompact,
            }
        }
        for e in [
            E::SessionStart,
            E::SessionEnd,
            E::Stop,
            E::StopFailure,
            E::StopCancelled,
            E::PreToolUse,
            E::PostToolUse,
            E::PostToolUseFailure,
            E::PermissionDenied,
            E::UserPromptSubmit,
            E::Notification,
            E::SubagentStart,
            E::SubagentStop,
            E::SubagentEnd,
            E::PreCompact,
            E::PostCompact,
        ] {
            assert_eq!(
                serde_json::to_value(e).unwrap(),
                serde_json::to_value(to_wire(e)).unwrap(),
                "wire key drifted for {e:?}"
            );
        }
    }
    /// Compile-time drift guard for `HookSpecWire`, the struct analog of `hook_event_name_wire_covers_all_upstream_variants`.
    /// The lean types crate can't depend on `xai-grok-hooks`, and `hook_registry_to_wire` only couples the two via a serde round-trip.
    /// A new serialized field on upstream `HookSpec` would otherwise be dropped on the wire silently.
    #[test]
    fn hook_spec_wire_covers_all_upstream_fields() {
        use xai_grok_hooks::config::HookSpec;
        fn to_wire(spec: HookSpec) -> HookSpecWire {
            let HookSpec {
                name,
                event,
                handler_type,
                configured_matcher,
                matcher: _,
                enabled,
                command,
                command_raw,
                url,
                url_raw,
                timeout_ms,
                source_dir,
                extra_env,
                layer,
            } = spec;
            let event = serde_json::from_value(serde_json::to_value(event).unwrap()).unwrap();
            HookSpecWire {
                name,
                event,
                handler_type: handler_type.as_ref().to_string(),
                configured_matcher,
                enabled,
                command,
                command_raw,
                url,
                url_raw,
                timeout_ms,
                source_dir,
                extra_env,
                layer: layer.as_ref().to_string(),
            }
        }
        let spec = HookSpec {
            name: "global/safety".to_string(),
            event: xai_grok_hooks::event::HookEventName::PreToolUse,
            handler_type: xai_grok_hooks::config::HandlerType::Command,
            configured_matcher: Some("Bash".to_string()),
            matcher: None,
            enabled: true,
            command: Some(std::path::PathBuf::from("/bin/check.sh")),
            command_raw: Some("${X}/check.sh".to_string()),
            url: None,
            url_raw: None,
            timeout_ms: 5000,
            source_dir: std::path::PathBuf::from("/home/u/.grok/hooks"),
            extra_env: std::collections::HashMap::from([("FOO".to_string(), "bar".to_string())]),
            layer: xai_grok_hooks::config::HookProvenance::Managed,
        };
        assert_eq!(
            serde_json::to_value(&spec).unwrap(),
            serde_json::to_value(to_wire(spec.clone())).unwrap(),
            "HookSpecWire serde shape drifted from upstream HookSpec"
        );
    }
    /// The worktree-fork request projects onto / rebuilds from its wire mirror; `#[serde(skip)]` runtime fields are never serialized.
    #[test]
    fn create_worktree_from_worktree_request_wire_round_trip() {
        let req = crate::worktree::CreateWorktreeFromWorktreeRequest {
            source_worktree_path: "/src".to_string(),
            new_session_id: "s2".to_string(),
            copy_mode: crate::worktree::WorktreeCopyMode::Dirty,
            git_ref: Some("main".to_string()),
            worktree_type: Some(crate::worktree::WorktreeType::Linked),
            label: None,
            grove_worktree: None,
            grove_gate_source: None,
            cancellation_token: None,
            resolved_dest_path: None,
            resolved_source_git_root: None,
        };
        assert_eq!(
            serde_json::to_value(&req).unwrap(),
            serde_json::to_value(req.clone().into_wire()).unwrap()
        );
        let back: crate::worktree::CreateWorktreeFromWorktreeRequest = req.into_wire().into();
        assert_eq!(back.source_worktree_path, "/src");
        assert!(back.cancellation_token.is_none());
        assert!(back.resolved_dest_path.is_none());
        assert!(back.resolved_source_git_root.is_none());
    }
    use crate::handle::tests::make_handle;
    #[tokio::test]
    async fn execute_hunk_get_all_file_contents_returns_empty_for_fresh_tracker() {
        let handle = make_handle();
        let op_result = HunkGetAllFileContentsReq {}
            .execute(&handle, Some("main"))
            .await
            .expect("execute should succeed");
        assert!(op_result.is_empty());
    }
    #[tokio::test]
    async fn execute_hunk_get_session_summary_returns_value() {
        let handle = make_handle();
        let op_result = HunkGetSessionSummaryReq {}
            .execute(&handle, Some("main"))
            .await
            .expect("execute should succeed");
        let json = serde_json::to_value(&op_result).unwrap();
        assert!(json.is_object() || json.is_null());
    }
    #[tokio::test]
    async fn execute_hunk_get_all_hunks_returns_empty_for_fresh_tracker() {
        let handle = make_handle();
        let op_result = HunkGetAllHunksReq {}
            .execute(&handle, Some("main"))
            .await
            .expect("execute should succeed");
        assert!(op_result.is_empty());
    }
    #[tokio::test]
    async fn execute_hunk_get_staged_files_returns_empty_for_fresh_tracker() {
        let handle = make_handle();
        let op_result = HunkGetStagedFilesReq {}
            .execute(&handle, Some("main"))
            .await
            .expect("execute should succeed");
        assert!(op_result.is_empty());
    }
    #[tokio::test]
    async fn execute_hunk_get_filtered_hunks_returns_empty_for_fresh_tracker() {
        let handle = make_handle();
        let op_result = HunkGetFilteredHunksReq::default()
            .execute(&handle, Some("main"))
            .await
            .expect("execute should succeed");
        assert!(op_result.hunks.is_empty());
        assert_eq!(op_result.total, 0);
    }
    #[tokio::test]
    async fn execute_hunk_get_file_summaries_returns_empty_for_fresh_tracker() {
        let handle = make_handle();
        let op_result = HunkGetFileSummariesReq {}
            .execute(&handle, Some("main"))
            .await
            .expect("execute should succeed");
        assert!(op_result.is_empty());
    }
    fn test_fuzzy_open_req() -> FuzzyOpenReq {
        FuzzyOpenReq {
            root: None,
            request_id: None,
            hidden: false,
            session_id: None,
            target_client_id: crate::file_system::TargetClientId::None,
        }
    }
    #[tokio::test]
    async fn execute_fuzzy_open_returns_search_id() {
        let handle = make_handle();
        let search_id = test_fuzzy_open_req()
            .execute(&handle, None)
            .await
            .expect("execute should succeed");
        assert!(!search_id.is_empty());
    }
    #[tokio::test]
    async fn execute_fuzzy_close_nonexistent_returns_false() {
        let handle = make_handle();
        let closed = FuzzyCloseReq {
            search_id: "nonexistent".into(),
        }
        .execute(&handle, None)
        .await
        .expect("execute should succeed");
        assert!(!closed);
    }
    #[tokio::test]
    async fn execute_fuzzy_open_close_parity() {
        let handle = make_handle();
        let search_id = test_fuzzy_open_req()
            .execute(&handle, None)
            .await
            .expect("open");
        let closed = FuzzyCloseReq {
            search_id: search_id.clone(),
        }
        .execute(&handle, None)
        .await
        .expect("close");
        assert!(closed, "search we just opened should close");
        let closed_again = FuzzyCloseReq { search_id }
            .execute(&handle, None)
            .await
            .expect("close2");
        assert!(!closed_again, "second close should return false");
    }
    #[tokio::test]
    async fn execute_fuzzy_change_nonexistent_returns_false() {
        let handle = make_handle();
        let found = FuzzyChangeReq {
            search_id: "nonexistent".into(),
            query: "test".into(),
            dirs_only: false,
            limit: None,
        }
        .execute(&handle, None)
        .await
        .expect("execute should succeed");
        assert!(!found);
    }
}
