//! `/workflows`: browse the workflow catalog in the extensions modal.

use crate::app::actions::Action;
use crate::slash::command::{CommandExecCtx, CommandResult, SlashCommand, slash_meta};
use crate::views::extensions_modal::ExtensionsTab;

/// Open the extensions modal on the Workflows catalog tab.
pub struct WorkflowsCommand;

impl SlashCommand for WorkflowsCommand {
    slash_meta! {
        name: "workflows",
        description: "Browse installed workflows",
        usage: "/workflows",
    }

    fn run(&self, _ctx: &mut CommandExecCtx, _args: &str) -> CommandResult {
        CommandResult::Action(Action::OpenExtensionsModal {
            tab: ExtensionsTab::Workflows,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::model_state::ModelState;
    use crate::settings::PagerLocalSnapshot;
    use crate::slash::ModeSupport;


    #[test]
    fn visibility_is_defensive_during_catalog_reload() {
        let models = ModelState::default();
        for available in [false, true] {
            let ctx = crate::slash::command::AppCtx {
                models: &models,
                cwd: std::path::Path::new("."),
                billing_surface_visible: true,
                usage_command_visible: true,
                workflows_available: available,
                saved_workflows: &[],
                workflow_runs: &[],
                screen_mode: crate::app::ScreenMode::Fullscreen,
                current_title: None,
            };
            assert!(WorkflowsCommand.visible(&ctx));
        }
    }

    #[test]
    fn workflows_opens_catalog_tab_in_both_modes() {
        let models = ModelState::default();
        let mut ctx = CommandExecCtx {
            models: &models,
            session_id: None,
            screen_mode: crate::app::ScreenMode::Minimal,
            billing_surface_visible: true,
            usage_command_visible: true,
            pager_state: PagerLocalSnapshot::default(),
        };
        assert!(matches!(
            WorkflowsCommand.run(&mut ctx, ""),
            CommandResult::Action(Action::OpenExtensionsModal {
                tab: ExtensionsTab::Workflows,
            })
        ));
        // Parity with /skills: the modal renders in minimal mode too.
        assert!(matches!(WorkflowsCommand.mode_support(), ModeSupport::Both));
    }
}
