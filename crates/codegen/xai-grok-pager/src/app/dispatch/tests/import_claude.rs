//! The Claude import confirm: the import writes config files and opens the credential store, so
//! dispatch hands it to an effect and reports when its result comes back. The report marks the
//! import done in the process's agent home (the test env's temp home).

use super::*;
use crate::startup::WarningSeverity;
use crate::views::import_claude_modal::ImportClaudeModalState;
use xai_grok_external_agent_migration::{ImportPlan, ImportResult, ImportableItem};

fn plan() -> ImportPlan {
    ImportPlan {
        global_items: vec![
            ImportableItem::EnvVar {
                key: "RUST_LOG".into(),
                value: "debug".into(),
            },
            ImportableItem::EnvVar {
                key: "API_TOKEN".into(),
                value: "import-sentinel-token".into(),
            },
        ],
        project_items: vec![],
    }
}

fn app_with_import_modal(cwd: &std::path::Path) -> AppView {
    let mut app = test_app();
    app.has_claude_import = true;
    app.import_claude_modal = Some(ImportClaudeModalState::new(plan(), cwd.to_path_buf()));
    app
}

/// The import, the store work in it included, runs as an effect: dispatch only closes the modal.
#[test]
fn confirming_an_import_leaves_the_import_to_an_effect() {
    let cwd = tempfile::tempdir().unwrap();
    let mut app = app_with_import_modal(cwd.path());
    let warnings_before = app.startup_warnings.len();

    let effects = dispatch(Action::ImportClaudeConfirm, &mut app);

    let [
        Effect::ApplyClaudeImport {
            plan,
            cwd: import_cwd,
            total_in_modal,
            ..
        },
    ] = effects.as_slice()
    else {
        panic!("expected one ApplyClaudeImport effect, got {effects:?}");
    };
    assert_eq!(plan.total_items(), 2);
    assert_eq!(import_cwd, cwd.path());
    assert_eq!(*total_in_modal, 2);
    assert!(app.import_claude_modal.is_none());
    assert!(app.has_claude_import, "the import has not finished yet");
    assert_eq!(app.startup_warnings.len(), warnings_before);
}

#[test]
#[serial_test::serial(GROK_HOME)]
fn a_finished_import_reports_what_it_wrote() {
    let cwd = tempfile::tempdir().unwrap();
    let mut app = app_with_import_modal(cwd.path());
    let effects = dispatch(Action::ImportClaudeConfirm, &mut app);
    let Some(Effect::ApplyClaudeImport {
        cwd,
        summary,
        total_in_modal,
        ..
    }) = effects.into_iter().next()
    else {
        panic!("expected ApplyClaudeImport");
    };

    dispatch_task_result(
        TaskResult::ClaudeImportApplied {
            cwd,
            summary,
            total_in_modal,
            result: Ok(ImportResult {
                global_count: 2,
                project_count: 0,
                modified_files: vec!["~/.mlx-agent/config.toml".into()],
            }),
        },
        &mut app,
    );

    let report = app.startup_warnings.last().expect("a report");
    assert!(matches!(report.severity, WarningSeverity::Info));
    assert!(
        report
            .message
            .starts_with("Found Claude settings to import:"),
        "{}",
        report.message
    );
    assert!(
        report
            .message
            .ends_with("\nImported 2 of 2 setting(s).\n  Updated: ~/.mlx-agent/config.toml"),
        "{}",
        report.message
    );
    assert!(!app.has_claude_import);
}

#[test]
fn a_failed_import_reports_the_failure_and_keeps_the_import_offered() {
    let cwd = tempfile::tempdir().unwrap();
    let mut app = test_app();
    app.has_claude_import = true;

    dispatch_task_result(
        TaskResult::ClaudeImportApplied {
            cwd: cwd.path().to_path_buf(),
            summary: "Found Claude settings to import:".into(),
            total_in_modal: 2,
            result: Err("credential store is locked".into()),
        },
        &mut app,
    );

    let report = app.startup_warnings.last().expect("a report");
    assert!(matches!(report.severity, WarningSeverity::Warning));
    assert_eq!(
        report.message,
        "Failed to import Claude settings: credential store is locked"
    );
    assert!(app.has_claude_import);
}
