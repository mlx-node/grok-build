use crate::app::actions::Action;
use crate::slash::command::{CommandExecCtx, CommandResult, SlashCommand, slash_meta};
use crate::slash::{ModeSupport, Remedy};

pub struct JumpCommand;

impl SlashCommand for JumpCommand {
    slash_meta! {
        name: "jump",
        description: "Jump to a turn in the conversation",
        usage: "/jump",
        session_scoped: true,
        mode_support: ModeSupport::FullscreenOnly(Remedy::SwitchMode {
            why: "minimal scrolls with your terminal's native scrollback",
        }),
    }

    fn run(&self, _ctx: &mut CommandExecCtx, _args: &str) -> CommandResult {
        CommandResult::Action(Action::JumpShowPicker)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::model_state::ModelState;
    use crate::settings::PagerLocalSnapshot;


    #[test]
    fn jump_returns_show_picker_action() {
        let models = ModelState::default();
        let mut ctx = CommandExecCtx {
            models: &models,
            session_id: None,
            screen_mode: crate::app::ScreenMode::Fullscreen,
            billing_surface_visible: true,
            usage_command_visible: true,
            pager_state: PagerLocalSnapshot::default(),
        };
        let result = JumpCommand.run(&mut ctx, "");
        assert!(matches!(
            result,
            CommandResult::Action(Action::JumpShowPicker)
        ));
    }
}
