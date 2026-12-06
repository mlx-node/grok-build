use crate::app::actions::Effect;
use crate::app::app_view::AppView;

/// Open the interactive Claude-import modal on the welcome screen.
///
/// When the scan finds nothing importable, records the dismissal and shows an info warning instead of the modal.
pub(super) fn dispatch_import_claude(app: &mut AppView) -> Vec<Effect> {
    let cwd = app.cwd.clone();
    let plan = xai_grok_shell::claude_import::scan_importable_settings(&cwd);

    if plan.is_empty() {
        xai_grok_shell::claude_import_state::mark_dismissed(&cwd);
        // Always write the [claude_compat] imported = true marker so the user's opt-in is recorded even on an empty plan
        if let Err(e) = xai_grok_shell::claude_import::mark_claude_imported() {
            tracing::warn!(error = %e, "Failed to write Claude import marker");
        }
        app.has_claude_import = false;
        app.startup_warnings
            .retain(|w| !w.message.contains("Claude settings"));
        app.startup_warnings.push(crate::startup::StartupWarning {
            severity: crate::startup::WarningSeverity::Info,
            message: "No Claude settings found to import.".into(),
            action: None,
        });
        return vec![];
    }

    app.import_claude_modal =
        Some(crate::views::import_claude_modal::ImportClaudeModalState::new(plan, cwd));
    vec![]
}

/// Close the import modal and hand the user's selection to [`Effect::ApplyClaudeImport`]: the
/// import writes config files and opens the credential store, which can wait on the keychain.
pub(super) fn dispatch_import_claude_confirm(app: &mut AppView) -> Vec<Effect> {
    let Some(modal) = app.import_claude_modal.take() else {
        return vec![];
    };
    let cwd = modal.cwd.clone();
    let total_in_modal = modal.total_count();
    let filtered = modal.filtered_plan();
    if filtered.is_empty() {
        finish_import(app, &cwd, "No items selected.".to_string());
        return vec![];
    }
    let summary = filtered.summary(&cwd).trim_end().to_string();
    vec![Effect::ApplyClaudeImport {
        plan: Box::new(filtered),
        cwd,
        summary,
        total_in_modal,
    }]
}

/// Report the import an [`Effect::ApplyClaudeImport`] ran.
pub(super) fn dispatch_claude_import_applied(
    app: &mut AppView,
    cwd: &std::path::Path,
    mut summary: String,
    total_in_modal: usize,
    result: Result<xai_grok_external_agent_migration::ImportResult, String>,
) -> Vec<Effect> {
    match result {
        Ok(result) => {
            summary.push_str(&format!(
                "\nImported {} of {} setting(s).",
                result.total(),
                total_in_modal
            ));
            for path in &result.modified_files {
                summary.push_str(&format!("\n  Updated: {}", path));
            }
            finish_import(app, cwd, summary);
        }
        Err(e) => {
            app.startup_warnings.push(crate::startup::StartupWarning {
                severity: crate::startup::WarningSeverity::Warning,
                message: format!("Failed to import Claude settings: {}", e),
                action: None,
            });
        }
    }
    vec![]
}

fn finish_import(app: &mut AppView, cwd: &std::path::Path, summary: String) {
    // Mark the current Claude state as seen so the startup warning won't re-fire for the same content
    // Skipped items remain importable via re-running the slash command
    xai_grok_shell::claude_import_state::mark_imported(cwd);
    if let Err(e) = xai_grok_shell::claude_import::mark_claude_imported() {
        tracing::warn!(error = %e, "Failed to write Claude import marker");
    }
    app.has_claude_import = false;
    app.startup_warnings
        .retain(|w| !w.message.contains("Claude settings"));
    app.startup_warnings.push(crate::startup::StartupWarning {
        severity: crate::startup::WarningSeverity::Info,
        message: summary,
        action: None,
    });
}

pub(super) fn dispatch_import_claude_cancel(app: &mut AppView) -> Vec<Effect> {
    app.import_claude_modal = None;
    vec![]
}

/// Hide the Claude-import menu row by recording the current `.claude/` content hash.
/// The startup detection compares the saved hash on the next launch; if it matches (no new Claude content), the menu stays hidden.
pub(super) fn dispatch_dismiss_claude_import(app: &mut AppView) -> Vec<Effect> {
    let cwd = app.cwd.clone();
    xai_grok_shell::claude_import_state::mark_dismissed(&cwd);
    // The imported = true marker also stops the runtime fallbacks (perms, env, MCP servers, hooks, plugins) reading .claude/ and ~/.claude.json
    // Dismiss means "I've decided I want nothing from .claude/", so don't keep silently reading it at runtime
    if let Err(e) = xai_grok_shell::claude_import::mark_claude_imported() {
        tracing::warn!(error = %e, "Failed to write Claude import marker on dismiss");
    }
    app.has_claude_import = false;
    // Reset the welcome menu selection: removing a row shifts indices
    // A stale selection (e.g. `Worktree mode` highlighted at index 1) would now point to a different row.
    app.welcome_menu_index = None;
    app.startup_warnings
        .retain(|w| !w.message.contains("Claude settings"));
    vec![]
}
