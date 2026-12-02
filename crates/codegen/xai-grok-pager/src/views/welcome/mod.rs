//! Welcome screen: the first thing users see.
//!
//! Layout (top to bottom):
//! - Top margin row (always preserved)
//! - Top bar: `{branch} worktree {cwd}` from [`location_parts`](crate::views::location::location_parts)
//! - Vertically centered content: logo, gap, menu, gap, prompt
//! - Bottom margin

use ratatui::buffer::Buffer;
use ratatui::layout::{Alignment, Constraint, Flex, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Widget};

use crate::app::app_view::{SessionPickerEntry, TrustState};
use crate::startup::StartupWarning;
use crate::theme::Theme;
use crate::views::prompt_widget::{PromptFlag, PromptInfo, PromptWidget};
use crate::views::session_picker_surface::{
    SessionPickerRenderCtx, SessionPickerRenderMode, render_session_picker,
};
mod hero_box;
pub(crate) mod logo;
mod menu;
mod prompt;
mod toast;
mod top_bar;
#[cfg(feature = "local-workspace")]
pub(crate) mod workspace_mode;

/// Compact welcome/session/waiting/dock share this one-col left gutter.
pub(crate) const PROMPT_GUTTER: u16 = 1;

pub(crate) use logo::shimmer_frame;
use logo::{LogoTier, render_logo_tier};
use menu::render_menu;
pub(crate) use toast::paint_welcome_toast;
use top_bar::render_top_bar;
#[cfg(feature = "local-workspace")]
pub use workspace_mode::{
    WelcomeWorkspaceMode, WorkspaceModeHitRects, hit_test_workspace_mode,
    render_workspace_mode_picker,
};

/// True for VS Code and xterm.js embeds (VS Code-family IDEs and Zed) where quit is `Ctrl+D` (canonical: [`TerminalName::is_vscode_family`]).
fn welcome_in_vscode_family() -> bool {
    crate::terminal::terminal_context().brand.is_vscode_family()
}

/// Takes the version badge's row on screens with no shortcuts bar.
pub(super) fn render_pending_hint(
    area: Rect,
    buf: &mut Buffer,
    theme: &Theme,
    pending: &crate::views::shortcuts_bar::PendingHint,
) {
    let key_style = Style::default()
        .fg(theme.text_primary)
        .add_modifier(Modifier::BOLD);
    let action_style = Style::default().fg(theme.gray);
    let line = Line::from(vec![
        Span::styled(format!("  {}", pending.shortcut.display()), key_style),
        Span::styled(":", action_style),
        Span::styled(format!("press again to {}", pending.label), action_style),
    ]);
    buf.set_line(area.x, area.y, &line, area.width);
}

/// Horizontal margin (left and right) in normal mode.
const H_MARGIN: u16 = 2;
/// Horizontal margin in compact mode.
const H_MARGIN_COMPACT: u16 = 1;

/// Minimum width for the menu and changelog sections so they don't resize when the import row toggles.
/// Derivation: "[ " (2) + import-claude label (22) + gap (4) + "ctrl+i  [x]" (11) + " ]" (2) = 41.
/// The extra 10 columns leave breathing room.
const MENU_MIN_WIDTH: u16 = 51;

/// Whether the welcome prompt is currently focused (accepting text input).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WelcomePromptFocus {
    #[default]
    Unfocused,
    Focused,
}

/// Result of rendering the welcome screen.
#[derive(Default)]
pub struct WelcomeRenderResult {
    /// Cursor position (if the prompt wants a visible cursor).
    pub cursor_pos: Option<(u16, u16)>,
    /// Terminal image/cursor escapes paired with their ownership transition.
    pub post_flush_escapes: Option<crate::terminal::overlay::PostFlush>,
    /// Hit-test rects for each menu item (for click/hover).
    pub menu_rects: Vec<Rect>,
    /// Hit-test rect for the prompt input area (for click to start session).
    pub prompt_rect: Option<Rect>,
    /// Hit-test rect for the import-claude banner (for click to open import modal).
    pub import_banner_rect: Option<Rect>,
    /// Hit areas from the session picker (for mouse hit-testing).
    pub session_picker_hit_areas: Option<crate::views::picker::PickerHitAreas>,
    /// Hit-test rects for the chat workspace-mode segmented control.
    #[cfg(feature = "local-workspace")]
    pub workspace_mode_rects: WorkspaceModeHitRects,
}

use hero_box::HERO_BOX_MIN_WIDTH;

/// Prompt input height for a one-line draft (shared across hero and stacked layout paths).
const PROMPT_HEIGHT: u16 = 3;

/// Half the content area, as in the session view, but never more than the logo-less stacked column leaves beside the menu, tip, and version rows.
fn prompt_max_height(input: &WelcomeLayoutInput) -> u16 {
    let content_height = input.content_area.height;
    let column = StackedColumn::new(input, 0);
    let column_fit = content_height.saturating_sub(
        column.fixed_above(LogoTier::Hidden) + input.menu_height + 1 + column.fixed_below,
    );
    (content_height / 2).min(column_fit).max(PROMPT_HEIGHT)
}

/// The stacked column's rows around the logo, for one prompt height.
struct StackedColumn {
    content_height: u16,
    gap_after_logo: u16,
    error_height: u16,
    menu_height: u16,
    fixed_below: u16,
}

impl StackedColumn {
    fn new(input: &WelcomeLayoutInput, prompt_height: u16) -> Self {
        Self {
            content_height: input.content_area.height,
            gap_after_logo: if input.error_height > 0 { 1 } else { 0 },
            error_height: input.error_height,
            menu_height: input.menu_height,
            fixed_below: WelcomeLayout::fixed_below(input.tip_height, prompt_height),
        }
    }

    /// Logo rows, the gap after them, and the error block.
    fn fixed_above(&self, tier: LogoTier) -> u16 {
        tier.rows() + 1 + self.gap_after_logo + self.error_height
    }

    /// Whether the column fits with this tier beside `reserved` info rows (slot + gap) and a one-row flex gap.
    fn fits(&self, tier: LogoTier, reserved: u16) -> bool {
        self.fixed_above(tier) + self.menu_height + reserved + 1 + self.fixed_below
            <= self.content_height
    }

    /// The tier the terminal height allows, stepped down only while the column would overflow beside the draft and the reserved rows.
    fn logo_tier(&self, reserved: u16) -> LogoTier {
        let mut tier = LogoTier::for_height(self.content_height);
        while !self.fits(tier, reserved) {
            match tier.step_down() {
                Some(smaller) => tier = smaller,
                None => break,
            }
        }
        tier
    }
}
/// Gap between prompt and version line.
const VERSION_GAP: u16 = 1;

/// Computed areas for the welcome screen vertical layout.
pub(super) struct WelcomeLayout {
    pub(super) logo: Rect,
    pub(super) error: Rect,
    pub(super) menu: Rect,
    pub(super) tip: Rect,
    pub(super) prompt: Rect,
    pub(super) version: Rect,
    // Hero box sub-rects (all zero when hero box is inactive).
    pub(super) hero_box: Rect,
    pub(super) hero_logo: Rect,
    pub(super) hero_version: Rect,
    pub(super) hero_subtitle: Rect,
    pub(super) hero_menu: Rect,
    /// The art the stacked `logo` rows were reserved for; paint it with [`render_logo_tier`].
    pub(super) logo_tier: LogoTier,
}

/// Inputs to [`WelcomeLayout::compute`] / [`WelcomeLayout::compute_stacked`].
///
/// Bundled (and `Default`-able) so call sites name each field; in particular the two distinct compaction flags can't be silently transposed.
#[derive(Default)]
struct WelcomeLayoutInput {
    content_area: Rect,
    /// Error/warning row height; 0 when there's nothing to show.
    error_height: u16,
    menu_height: u16,
    tip_height: u16,
    /// Vertical compaction (session picker visible): skip the logo.
    compact: bool,
    /// Horizontal-inset compaction (appearance setting) for the stacked slot.
    prompt_compact: bool,
    /// Rows reserved for the prompt box.
    /// `None` keeps the default; blocking screens that paint no prompt pass 0 to give the rows back to their message.
    prompt_height: Option<u16>,
}

impl WelcomeLayout {
    /// Whether the hero box (side-by-side logo and menu inside a border) is active.
    pub(super) fn has_hero_box(&self) -> bool {
        self.hero_box.width > 0 && self.hero_box.height > 0
    }

    pub(super) fn fixed_below(tip_height: u16, prompt_height: u16) -> u16 {
        let tip_gap = if tip_height > 0 { 1u16 } else { 0 };
        tip_height + tip_gap + prompt_height + VERSION_GAP + 1
    }

    /// Compute the welcome screen layout, allowing the wide hero-box variant.
    fn compute(input: WelcomeLayoutInput) -> Self {
        Self::compute_inner(input, true)
    }

    /// That renderer only paints the stacked `logo`/`menu` rects. The
    /// hero-box layout zeroes those, so the trust screen must stay stacked regardless of terminal size.
    fn compute_stacked(input: WelcomeLayoutInput) -> Self {
        Self::compute_inner(input, false)
    }

    /// Width depends only on content size, so the two phases cannot disagree. `allow_hero_box` gates
    /// the wide variant; stacked-only callers pass `false`.
    fn compute_inner(input: WelcomeLayoutInput, allow_hero_box: bool) -> Self {
        if allow_hero_box
            && !input.compact
            && input.content_area.width >= HERO_BOX_MIN_WIDTH
            && input.menu_height > 0
            && let Some(layout) = hero_box::compute_hero_box(&input)
        {
            return layout;
        }

        let WelcomeLayoutInput {
            content_area,
            error_height,
            menu_height,
            tip_height,
            compact,
            prompt_height,
            ..
        } = input;
        let zero = Rect::default();
        let prompt_height = prompt_height.unwrap_or(PROMPT_HEIGHT);
        // Centering sees the one-line box, so a growing draft does not shift the column.
        let one_line_prompt = prompt_height.min(PROMPT_HEIGHT);

        let gap_after_logo = if error_height > 0 { 1 } else { 0 };
        let tip_gap = if tip_height > 0 { 1u16 } else { 0 };
        let fixed_below = Self::fixed_below(tip_height, prompt_height);
        let column = StackedColumn::new(&input, prompt_height);

        // Stacked layout: skip the logo in compact mode (the session picker needs the space); otherwise the height picks the tier and only an overflowing column steps it down
        let logo_tier = if compact {
            LogoTier::Hidden
        } else {
            column.logo_tier(0)
        };
        let fixed_above = column.fixed_above(logo_tier);

        let logo_gap = 1u16;
        let flex_gap = 1u16;
        // Compute top_pad using the *default* menu height (4 items) and the one-line prompt so the logo position stays constant regardless of picker/focus state or draft length
        let top_pad = if compact {
            0
        } else {
            let default_menu_height = 4u16;
            let remaining = content_area.height.saturating_sub(fixed_above);
            let centered = remaining
                .saturating_sub(default_menu_height)
                .saturating_sub(Self::fixed_below(tip_height, one_line_prompt))
                / 3;
            // A growing draft consumes the flex gap before the padding
            centered.min(
                content_area
                    .height
                    .saturating_sub(fixed_above + menu_height + flex_gap + fixed_below),
            )
        };
        let [
            _,
            logo,
            _,
            _,
            error,
            menu,
            _,
            tip,
            _,
            prompt,
            _,
            version,
        ] = Layout::vertical([
            Constraint::Length(top_pad),
            Constraint::Length(logo_tier.rows()),
            Constraint::Length(logo_gap), // gap after logo
            Constraint::Length(gap_after_logo),
            Constraint::Length(error_height),
            Constraint::Length(menu_height),
            Constraint::Min(flex_gap),
            Constraint::Length(tip_height),
            Constraint::Length(tip_gap),
            Constraint::Length(prompt_height),
            Constraint::Length(VERSION_GAP),
            Constraint::Length(1), // version
        ])
        .areas(content_area);
        Self {
            logo,
            error,
            menu,
            tip,
            prompt,
            version,
            hero_box: zero,
            hero_logo: zero,
            hero_version: zero,
            hero_subtitle: zero,
            hero_menu: zero,
            logo_tier,
        }
    }
}

/// Controls what the version badge renders.
pub(super) enum VersionBadgeMode {
    /// Full badge: team | api_key | **MLX Agent** VERSION+channel (right-aligned).
    Full,
    /// Hero footer: team | api_key | channel (right-aligned, gray).
    HeroFooter,
    /// Hero inline: **MLX Agent**  VERSION (left-aligned).
    HeroInline,
}

pub(super) fn render_version_badge(
    version_rect: Rect,
    buf: &mut Buffer,
    theme: &Theme,
    team_name: Option<&str>,
    h_margin: u16,
    is_api_key_auth: bool,
    mode: VersionBadgeMode,
) {
    let version_area = Rect {
        width: version_rect.width.saturating_sub(h_margin),
        ..version_rect
    };
    const SEP: &str = "  \u{2502}  ";
    let sep = Span::styled(
        SEP,
        Style::default().fg(theme.gray).add_modifier(Modifier::DIM),
    );
    let mut spans = Vec::new();

    let (show_team, show_api_key, align) = match &mode {
        VersionBadgeMode::Full => (true, true, Alignment::Right),
        VersionBadgeMode::HeroFooter => (true, true, Alignment::Right),
        VersionBadgeMode::HeroInline => (false, false, Alignment::Left),
    };

    if show_team && let Some(team) = team_name {
        spans.push(Span::styled(team, Style::default().fg(theme.gray)));
        spans.push(sep.clone());
    }
    if show_api_key && is_api_key_auth {
        // mlx-node fork: the auth is always the local server stub, so say so.
        spans.push(Span::styled("Local", Style::default().fg(theme.gray)));
        spans.push(sep);
    }

    let channel = "";
    match &mode {
        VersionBadgeMode::Full => {
            // mlx-node fork: product name + upstream credit (dim, zero extra rows).
            spans.push(Span::styled(
                "MLX Agent  ",
                Style::default()
                    .fg(theme.text_primary)
                    .add_modifier(Modifier::BOLD),
            ));
            spans.push(Span::styled(
                format!("{}{}", xai_grok_version::VERSION, channel),
                Style::default().fg(theme.gray),
            ));
            spans.push(Span::styled(
                "   ·   forked from Grok Build",
                Style::default().fg(theme.gray_dim),
            ));
        }
        VersionBadgeMode::HeroFooter => {
            if !channel.is_empty() {
                spans.push(Span::styled(
                    channel.trim(),
                    Style::default().fg(theme.gray),
                ));
            }
        }
        VersionBadgeMode::HeroInline => {
            // mlx-node fork: product name + upstream credit on one line —
            // costs no extra row, survives the tight-layout info slot.
            spans.push(Span::styled(
                "MLX Agent  ",
                Style::default()
                    .fg(theme.text_primary)
                    .add_modifier(Modifier::BOLD),
            ));
            spans.push(Span::styled(
                xai_grok_version::VERSION,
                Style::default().fg(theme.gray),
            ));
            spans.push(Span::styled(
                "   ·   forked from Grok Build",
                Style::default().fg(theme.gray_dim),
            ));
        }
    }

    // Only alpha and beta builds print a channel, so on stable the spans can end on a separator.
    if spans.last().is_some_and(|s| s.content == SEP) {
        spans.pop();
    }

    let version_line = Line::from(spans).alignment(align);
    Paragraph::new(version_line).render(version_area, buf);
}

/// Render the prompt box and version line (shared across welcome states). When `skip_version` is
/// true the version badge is not rendered (it was already drawn inside the hero box).
#[allow(clippy::too_many_arguments)]
fn render_prompt_and_version(
    layout: &WelcomeLayout,
    content_width: u16,
    buf: &mut Buffer,
    theme: &Theme,
    focus: WelcomePromptFocus,
    prompt: &mut PromptWidget,
    info: &PromptInfo<'_>,
    tip: Option<&str>,
    team_name: Option<&str>,
    h_margin: u16,
    compact: bool,
    pending_hint: Option<crate::views::shortcuts_bar::PendingHint>,
    is_api_key_auth: bool,
    skip_version: bool,
) -> (
    Option<(u16, u16)>,
    Option<crate::terminal::overlay::PostFlush>,
) {
    let [_, prompt_centered, _] = Layout::horizontal([
        Constraint::Min(0),
        Constraint::Length(content_width),
        Constraint::Min(0),
    ])
    .flex(Flex::Center)
    .areas(layout.prompt);

    if let Some(tip_text) = tip
        && layout.tip.height > 0
    {
        let [_, tip_centered, _] = Layout::horizontal([
            Constraint::Min(0),
            Constraint::Length(content_width),
            Constraint::Min(0),
        ])
        .flex(Flex::Center)
        .areas(layout.tip);
        let inset = prompt::prompt_inset(compact);
        let tip_inset = Rect {
            x: tip_centered.x + inset,
            y: tip_centered.y,
            width: tip_centered.width.saturating_sub(inset * 2),
            height: tip_centered.height,
        };
        crate::tips::render::render_tip(tip_inset, buf, tip_text, crate::tips::render::HINT_INSET);
    }
    let prompt_result = prompt::render_prompt(prompt_centered, buf, focus, prompt, info, compact);

    if let Some(pending) = &pending_hint {
        render_pending_hint(layout.version, buf, theme, pending);
    } else if !skip_version {
        render_version_badge(
            layout.version,
            buf,
            theme,
            team_name,
            h_margin,
            is_api_key_auth,
            VersionBadgeMode::Full,
        );
    } else {
        render_version_badge(
            layout.version,
            buf,
            theme,
            team_name,
            h_margin,
            is_api_key_auth,
            VersionBadgeMode::HeroFooter,
        );
    }

    prompt_result
}

/// All display state for rendering the welcome screen.
pub struct WelcomeRenderParams<'a> {
    pub prompt_focus: WelcomePromptFocus,
    /// Folder-trust state.
    /// When `Pending`, the welcome screen renders the trust question instead of the normal prompt.
    pub trust_state: &'a TrustState,
    pub tip: Option<&'a str>,
    pub model_name: &'a str,
    /// The current model's notice, painted directly above the prompt.
    pub model_notice: Option<&'a xai_grok_shell::sampling::types::ModelNotice>,
    pub flags: &'a [PromptFlag<'a>],
    pub selected: Option<usize>,
    pub team_name: Option<&'a str>,
    pub has_claude_import: bool,
    pub mouse_pos: Option<(u16, u16)>,
    pub session_picker: Option<&'a [SessionPickerEntry]>,
    pub session_picker_loading: bool,
    pub compact: bool,
    pub pending_hint: Option<crate::views::shortcuts_bar::PendingHint>,
    pub startup_warnings: &'a [StartupWarning],
    /// Recent foreign session offered on ctrl+u.
    pub foreign_resume_hint: Option<&'a xai_grok_foreign_sessions::RecentForeignSession>,
    pub is_api_key_auth: bool,
    pub session_picker_content_results:
        Option<&'a [xai_grok_shell::extensions::session_search::SearchSessionHit]>,
    pub session_picker_content_loading: bool,
    /// The query the picker entries were server-fetched with (see [`crate::views::session_picker::effective_filter_query`]).
    pub session_picker_entries_query: Option<&'a str>,
    pub welcome_tick: u64,
    pub session_picker_grouped: bool,
    /// Source filter for the session picker.
    pub session_picker_source_filter: crate::views::session_picker::SourceFilter,
    pub session_picker_pending_delete: bool,
    /// Process-wide `--chat`: the picker lists backend conversations only, so the source filter and local deep search are hidden.
    pub chat_mode: bool,
    /// Live working directory (tracks `Effect::SetWorkingDir`), used to pin the current repo's session group to the top of the picker.
    pub cwd: &'a std::path::Path,
    /// Chat-mode workspace picker selection (`local-workspace` feature).
    #[cfg(feature = "local-workspace")]
    pub workspace_mode: WelcomeWorkspaceMode,
    /// CLI/env already stamped the local workspace, so the picker is display-only.
    #[cfg(feature = "local-workspace")]
    pub workspace_mode_startup_locked: bool,
    /// In-TUI ACK confirm pending for Local.
    #[cfg(feature = "local-workspace")]
    pub workspace_mode_ack_pending: bool,
}

/// Render the welcome screen.
pub fn render_welcome(
    area: Rect,
    buf: &mut Buffer,
    params: &WelcomeRenderParams<'_>,
    prompt: &mut PromptWidget,
    session_picker_state: &mut crate::views::picker::PickerState,
) -> WelcomeRenderResult {
    let theme = Theme::current();
    let h_margin = if params.compact {
        H_MARGIN_COMPACT
    } else {
        H_MARGIN
    };
    let v_margin = 1u16;

    buf.set_style(area, Style::default().bg(theme.bg_base));

    let [_, top_bar_area, content_area, _] = Layout::vertical([
        Constraint::Length(v_margin),
        Constraint::Length(1),
        Constraint::Min(10),
        Constraint::Length(v_margin),
    ])
    .areas(area);

    let top_bar_inner = Rect {
        x: top_bar_area.x + h_margin,
        y: top_bar_area.y,
        width: top_bar_area.width.saturating_sub(h_margin * 2),
        height: 1,
    };
    render_top_bar(top_bar_inner, buf, &theme);

    let mut result = if let TrustState::Pending { workspace } = params.trust_state {
        render_welcome_trust(
            content_area,
            buf,
            &theme,
            workspace,
            params.selected,
            h_margin,
            params.compact,
        )
    } else {
        render_welcome_done(
            content_area,
            buf,
            &theme,
            params,
            prompt,
            session_picker_state,
            h_margin,
        )
    };
    if result.post_flush_escapes.is_none() {
        result.post_flush_escapes = crate::terminal::overlay::clear().map(Into::into);
    }
    result
}

/// The y/N answer is handled by the welcome input interceptor, so this only paints; `menu_rects`
/// are returned for parity with the other welcome arms.
fn render_welcome_trust(
    content_area: Rect,
    buf: &mut Buffer,
    theme: &Theme,
    workspace: &std::path::Path,
    selected: Option<usize>,
    h_margin: u16,
    compact: bool,
) -> WelcomeRenderResult {
    let menu_items = [("y", "Yes, proceed"), ("n", "No, quit")];
    let lines = vec![
        Line::from(Span::styled(
            "Do you trust the contents of this directory?",
            Style::default().fg(theme.gray_bright),
        ))
        .alignment(Alignment::Center),
        Line::from(Span::styled(
            workspace.display().to_string(),
            Style::default().fg(theme.accent_user),
        ))
        .alignment(Alignment::Center),
        Line::default(),
        // Two lines so the warning never clips at narrow / compact widths (a single ~78-char line would truncate "...posing security risks")
        Line::from(Span::styled(
            "MLX Agent may run or modify contents in this directory,",
            Style::default().fg(theme.gray),
        ))
        .alignment(Alignment::Center),
        Line::from(Span::styled(
            "posing security risks.",
            Style::default().fg(theme.gray),
        ))
        .alignment(Alignment::Center),
        // Spacer between the warning and the y/n menu.
        Line::default(),
    ];

    let msg_height = lines.len() as u16;
    let menu_height = menu_items.len() as u16;
    let layout = WelcomeLayout::compute_stacked(WelcomeLayoutInput {
        content_area,
        error_height: msg_height,
        menu_height,
        compact,
        prompt_compact: compact,
        ..Default::default()
    });

    render_logo_tier(layout.logo, buf, theme, layout.logo_tier);
    Paragraph::new(lines).render(layout.error, buf);

    let menu_area = inset_horizontal(layout.menu, prompt::prompt_inset(compact));
    let menu_rects = render_menu(menu_area, buf, theme, &menu_items, selected, None, 0);

    render_version_badge(
        layout.version,
        buf,
        theme,
        None,
        h_margin,
        false,
        VersionBadgeMode::Full,
    );

    WelcomeRenderResult {
        menu_rects,
        ..Default::default()
    }
}

/// Shrink a rect by `inset` columns on the left and right (clamped at 0).
fn inset_horizontal(rect: Rect, inset: u16) -> Rect {
    Rect {
        x: rect.x + inset,
        width: rect.width.saturating_sub(inset * 2),
        ..rect
    }
}

/// Render the normal welcome screen.
fn render_welcome_done(
    content_area: Rect,
    buf: &mut Buffer,
    theme: &Theme,
    p: &WelcomeRenderParams<'_>,
    prompt: &mut PromptWidget,
    session_picker_state: &mut crate::views::picker::PickerState,
    h_margin: u16,
) -> WelcomeRenderResult {
    let show_picker = p.session_picker.is_some() || p.session_picker_loading;
    // Only use compact layout when the session picker is visible; it needs the logo/centering space for its list
    // Plain compact mode keeps the normal welcome layout
    let welcome_compact = show_picker;
    let in_vscode_family = welcome_in_vscode_family();

    // Startup-warning hint height (multi-line aware). It must pick the same entry `render_startup_warnings` draws; see `startup::banner_warning`.
    let hint_height = crate::startup::banner_warning(p.startup_warnings).map_or(0u16, |w| {
        let msg_lines = w.message.lines().count() as u16;
        let action_line = if w.action.is_some() { 1 } else { 0 };
        msg_lines + action_line + 1 // +1 for buffer spacing
    });
    let has_resume_tip = p.foreign_resume_hint.is_some();
    // Tip slot precedence: resume hint, then random tip
    let tip_height = if !show_picker {
        if has_resume_tip {
            1u16
        } else if let Some(tip_text) = p.tip {
            let inset = prompt::prompt_inset(welcome_compact);
            let tip_width = content_area.width.saturating_sub(inset * 2);
            crate::tips::render::tip_height(tip_width, tip_text)
        } else {
            0
        }
    } else {
        0
    };

    let (key_w, key_resume, key_q, key_i_with_x) = (
        "ctrl+w",
        "ctrl+r",
        if in_vscode_family { "ctrl+d" } else { "ctrl+q" },
        "ctrl+i  [x]",
    );
    // Insert the import row at the top when there are pending `.claude/` settings to import; it's the most actionable item right now
    let mut owned_menu: Vec<(&str, &str)> = Vec::with_capacity(4);
    if p.has_claude_import {
        // The trailing "[x]" is a clickable dismiss control
        // The welcome screen mouse handler treats clicks on the rightmost 3 cells of this row as dismiss instead of open. Keyboard: ctrl-shift-i.
        // The key string is right-aligned by render_menu, so [x] sits at the very end of the row
        owned_menu.push((key_i_with_x, "Import Claude settings"));
    }
    owned_menu.push((key_w, "New worktree"));
    owned_menu.push((key_resume, "Resume session"));
    owned_menu.push((key_q, "Quit"));
    let menu_items: &[(&str, &str)] = owned_menu.as_slice();

    #[cfg(feature = "local-workspace")]
    // Keep the segmented control (and ACK y/N) visible when history is open if first-run Local ACK is pending
    // Otherwise the confirm is unpainted while the ACK handler still swallows keys
    let show_workspace_picker = p.chat_mode && (!show_picker || p.workspace_mode_ack_pending);
    #[cfg(feature = "local-workspace")]
    let workspace_picker_rows = if show_workspace_picker {
        workspace_mode::WORKSPACE_MODE_MENU_ROWS
    } else {
        0
    };
    #[cfg(not(feature = "local-workspace"))]
    let workspace_picker_rows = 0u16;

    let menu_height = if show_picker {
        0
    } else {
        menu_items.len() as u16 + workspace_picker_rows
    };

    // Session picker height: 1 row per entry (no dividers), scrollable.
    let picker_count = p.session_picker.map_or(0, |s| s.len());
    let picker_height = if show_picker {
        if p.session_picker_loading {
            1
        } else {
            // Reserve a row for the pinned hidden-external hint when shown.
            let hint_row = u16::from(
                !p.chat_mode
                    && crate::views::session_picker::hidden_external_hint(
                        p.session_picker,
                        p.session_picker_source_filter,
                    )
                    .is_some(),
            );
            (picker_count as u16).min(15) + 3 + hint_row // +3 for title + search + gap
        }
    } else {
        0
    };
    let content_height = menu_height + picker_height;
    let mut layout_input = WelcomeLayoutInput {
        content_area,
        error_height: hint_height,
        menu_height: content_height,
        tip_height,
        compact: welcome_compact,
        prompt_compact: p.compact,
        prompt_height: None,
    };
    let notice_inset = prompt::prompt_inset(p.compact);
    let notice_rows = p
        .model_notice
        .filter(|_| !show_picker)
        .map_or(0, |notice| {
            let width = content_area.width.saturating_sub(notice_inset * 2);
            crate::views::model_notice_banner::height(notice, width)
        });
    // The picker paints no composer; the model notice paints in the top rows of the prompt slot
    if !show_picker {
        layout_input.prompt_height = Some(
            prompt::desired_prompt_height(
                prompt,
                content_area.width,
                p.compact,
                prompt_max_height(&layout_input),
            ) + notice_rows,
        );
    }
    let mut layout = WelcomeLayout::compute(layout_input);
    let notice_area = Rect {
        height: notice_rows.min(layout.prompt.height),
        ..layout.prompt
    };
    layout.prompt.y += notice_area.height;
    layout.prompt.height -= notice_area.height;

    let import_banner_rect = render_startup_warnings(layout.error, buf, theme, p.startup_warnings);

    #[cfg(feature = "local-workspace")]
    let mut workspace_mode_rects = WorkspaceModeHitRects::default();
    let (menu_rects, picker_close_button) = if show_picker {
        // Use the full area since logo/menu are hidden and shortcuts are now rendered inside the picker content area
        let picker_area = Rect {
            x: content_area.x,
            y: content_area.y,
            width: content_area.width,
            height: content_area.height,
        };
        let hit_areas = render_session_picker(
            picker_area,
            buf,
            theme,
            SessionPickerRenderMode::Fullscreen,
            &mut SessionPickerRenderCtx {
                state: session_picker_state,
                sessions: p.session_picker,
                loading: p.session_picker_loading,
                pending_hint: p.pending_hint,
                shortcuts_area: None,
                content_results: p.session_picker_content_results,
                content_loading: p.session_picker_content_loading,
                entries_query: p.session_picker_entries_query,
                tick: p.welcome_tick,
                grouped: p.session_picker_grouped,
                source_filter: p.session_picker_source_filter,
                pending_delete: p.session_picker_pending_delete,
                chat_mode: p.chat_mode,
                cwd: p.cwd,
            },
        );
        (vec![], Some(hit_areas))
    } else if layout.has_hero_box() {
        // Wide layout: render the bordered hero box with the logo left, version and menu right
        let rects = hero_box::render_hero_box(
            &layout,
            buf,
            theme,
            menu_items,
            p.selected,
            p.mouse_pos,
            #[cfg(feature = "local-workspace")]
            show_workspace_picker.then_some((
                p.workspace_mode,
                p.workspace_mode_startup_locked,
                p.workspace_mode_ack_pending,
            )),
        );
        #[cfg(feature = "local-workspace")]
        {
            workspace_mode_rects = rects.workspace_mode_rects;
        }
        (rects.menu_rects, None)
    } else {
        // Narrow layout: stacked logo above, menu below
        // Inset the menu the same as the input bar (`prompt_inset`) so it keeps side spacing instead of touching the window edge on narrow terminals
        render_logo_tier(layout.logo, buf, theme, layout.logo_tier);
        let menu_area = inset_horizontal(layout.menu, prompt::prompt_inset(p.compact));
        #[cfg(feature = "local-workspace")]
        let menu_area = if show_workspace_picker {
            let picker_rect = workspace_mode::picker_area(menu_area);
            workspace_mode_rects = render_workspace_mode_picker(
                picker_rect,
                buf,
                theme,
                p.workspace_mode,
                p.mouse_pos,
                p.workspace_mode_startup_locked,
                p.workspace_mode_ack_pending,
            );
            Rect {
                y: menu_area.y + workspace_mode::WORKSPACE_MODE_MENU_ROWS,
                height: menu_area
                    .height
                    .saturating_sub(workspace_mode::WORKSPACE_MODE_MENU_ROWS),
                ..menu_area
            }
        } else {
            menu_area
        };
        (
            render_menu(
                menu_area,
                buf,
                theme,
                menu_items,
                p.selected,
                p.mouse_pos,
                MENU_MIN_WIDTH,
            ),
            None,
        )
    };

    // Skip the prompt input when picker is visible to save space; shortcuts are rendered inside the picker content area
    let (cursor_pos, post_flush_escapes) = if show_picker {
        (None, None)
    } else {
        // Recent foreign session: offer a one-click resume in the tip area
        if let Some(hint) = p.foreign_resume_hint
            && layout.tip.height > 0
        {
            let [_, tip_centered, _] = Layout::horizontal([
                Constraint::Min(0),
                Constraint::Length(content_area.width),
                Constraint::Min(0),
            ])
            .flex(Flex::Center)
            .areas(layout.tip);
            let inset = prompt::prompt_inset(p.compact);
            let tip_inset = Rect {
                x: tip_centered.x + inset,
                y: tip_centered.y,
                width: tip_centered.width.saturating_sub(inset * 2),
                height: tip_centered.height,
            };
            let mins = hint.age.as_secs() / 60;
            let when = if mins == 0 {
                "moments ago".to_string()
            } else {
                format!("{mins}m ago")
            };
            let accent = Style::default().fg(theme.accent_user);
            let accent_bold = accent.add_modifier(Modifier::BOLD);
            let tool = crate::app::foreign_tool_display_label(hint.tool);
            let line = Line::from(vec![
                Span::styled("Coming from ", accent),
                Span::styled(tool, accent_bold),
                Span::styled(format!("? Resume your session from {when} using "), accent),
                Span::styled("ctrl+u", accent_bold),
            ]);
            Paragraph::new(line)
                .style(Style::default().bg(theme.bg_base))
                .render(tip_inset, buf);
        }

        let usage_info = PromptInfo {
            model_name: p.model_name,
            flags: p.flags,
            multiline: false,
            usage_warning: None,
            usage_warning_critical: false,
        };

        if let Some(notice) = p.model_notice {
            crate::views::model_notice_banner::render(
                inset_horizontal(notice_area, notice_inset),
                buf,
                notice,
            );
        }
        render_prompt_and_version(
            &layout,
            content_area.width,
            buf,
            theme,
            p.prompt_focus,
            prompt,
            &usage_info,
            if p.foreign_resume_hint.is_some() {
                // Resume tip already rendered above with custom styling.
                None
            } else {
                p.tip
            },
            p.team_name,
            h_margin,
            p.compact,
            p.pending_hint,
            p.is_api_key_auth,
            layout.has_hero_box(),
        )
    };

    WelcomeRenderResult {
        cursor_pos,
        post_flush_escapes,
        menu_rects,
        prompt_rect: if show_picker {
            None
        } else {
            Some(layout.prompt)
        },
        session_picker_hit_areas: picker_close_button,
        import_banner_rect,
        #[cfg(feature = "local-workspace")]
        workspace_mode_rects,
    }
}

pub(crate) fn render_session_picker_body(
    area: Rect,
    buf: &mut Buffer,
    theme: &Theme,
    ctx: &mut SessionPickerRenderCtx<'_>,
) -> crate::views::picker::PickerHitAreas {
    use crate::views::picker::{self, PickerConfig, PickerEntry, PickerField, PickerRow};
    use crate::views::session_picker::{
        SessionEntryData, build_grouped_picker_entries, build_session_entry_data,
    };

    let entries_data = match ctx.sessions {
        Some(s) => s,
        None => &[],
    };

    // Filter entries by query and source (shared helper)
    // The same effective query must drive filtering AND the content header/rows gates below
    // Otherwise this render disagrees with `handle_welcome_input`'s `build_entry_map` (which receives the effective query) on row indices
    let filter_query =
        crate::views::session_picker::effective_filter_query(ctx.state.query(), ctx.entries_query);
    let filtered_indices =
        crate::app::app_view::filter_session_entries(ctx.sessions, filter_query, ctx.source_filter);

    let content_width = area.width; // approximate for truncation
    let built = build_session_entry_data(entries_data, &filtered_indices, ctx.state, content_width);

    // Build PickerEntry refs that borrow from `built`.
    let fields_vecs: Vec<Vec<PickerField>> = built
        .iter()
        .map(|b| {
            b.field_data
                .iter()
                .map(|(l, v)| PickerField { label: l, value: v })
                .collect()
        })
        .collect();

    // Build picker entries, optionally grouped by repo_name.
    let (mut picker_entries, non_selectable_indices) = if ctx.grouped {
        let current_repo =
            crate::views::session_picker::repo_name_from_cwd(&ctx.cwd.to_string_lossy());
        build_grouped_picker_entries(
            entries_data,
            &filtered_indices,
            &built,
            &fields_vecs,
            ctx.state,
            Some(current_repo.as_str()),
        )
    } else {
        let entries: Vec<PickerEntry> = built
            .iter()
            .zip(fields_vecs.iter())
            .map(|(b, fields)| {
                PickerEntry::Row(PickerRow {
                    label: &b.summary,
                    right_label: &b.right_text,
                    selected: b.is_selected,
                    expanded: b.is_expanded,
                    fields,
                    description_lines: &[],
                    summary_lines: &[],
                    dimmed: false,
                    indent: 0,
                    badge: b.badge,
                    badge_color: None,
                    collapsible: b.collapsible,
                    underline_last_desc: false,
                })
            })
            .collect();
        (entries, Vec::new())
    };

    // Append content search result rows (shared helper handles dedup).
    use crate::views::session_picker::{build_content_entry_data, build_content_header_label};
    // Content rows will start after fuzzy rows + 1 header row.
    let content_start = picker_entries.len() + 1;
    let content_entry_data: Vec<SessionEntryData> = if let Some(hits) = ctx.content_results
        && !ctx.source_filter.is_content_search_disabled()
        && !filter_query.is_empty()
    {
        build_content_entry_data(
            hits,
            entries_data,
            &filtered_indices,
            ctx.state,
            content_start,
        )
    } else {
        Vec::new()
    };

    // Show header only if there are actual deduped content rows to display.
    let has_content_rows = !content_entry_data.is_empty();
    let content_loading = ctx.content_loading && !ctx.source_filter.is_content_search_disabled();
    let spinner_label = build_content_header_label(content_loading, has_content_rows, ctx.tick);
    // Only show the header when content results exist or when content search is in progress with a
    // non-empty query. This must match the header condition inside `build_entry_map` as called from
    // `handle_welcome_input` (app_view.rs).
    let show_content_header =
        has_content_rows || (content_loading && !filter_query.trim().is_empty());
    if show_content_header {
        picker_entries.push(PickerEntry::Header {
            label: &spinner_label,
        });
    }

    let content_fields: Vec<Vec<PickerField>> = content_entry_data
        .iter()
        .map(|b| {
            b.field_data
                .iter()
                .map(|(l, v)| PickerField { label: l, value: v })
                .collect()
        })
        .collect();

    let content_snippets: Vec<[&str; 1]> = content_entry_data
        .iter()
        .map(|b| [b.snippet_preview.as_deref().unwrap_or("")])
        .collect();

    for (i, (b, fields)) in content_entry_data
        .iter()
        .zip(content_fields.iter())
        .enumerate()
    {
        let has_snippet = b.snippet_preview.is_some();
        picker_entries.push(PickerEntry::Row(PickerRow {
            label: &b.summary,
            right_label: &b.right_text,
            selected: b.is_selected,
            expanded: b.is_expanded,
            fields,
            description_lines: if has_snippet {
                content_snippets.get(i).map(|s| s.as_slice()).unwrap_or(&[])
            } else {
                &[]
            },
            summary_lines: &[],
            dimmed: false,
            indent: 1,
            badge: if has_snippet { "match" } else { "" },
            badge_color: Some(theme.accent_user),
            collapsible: true,
            underline_last_desc: false,
        }));
    }

    let controls_hidden = ctx.chat_mode;
    let hidden_hint = if controls_hidden {
        None
    } else {
        crate::views::session_picker::hidden_external_hint(ctx.sessions, ctx.source_filter)
    };

    // Build shortcuts for fullscreen mode. Chat mode drops the worktree / deep-search / filter hints (local-Build-row actions).
    let worktree_shortcut: &'static str = "ctrl+w";
    use crate::views::shortcuts_bar::HintItem;
    let mut default_shortcuts: Vec<HintItem> = vec![
        HintItem::new(crate::key!(Esc), "back"),
        HintItem::new(crate::key!(Enter), "select"),
    ];
    if !controls_hidden {
        default_shortcuts.push(HintItem {
            keys: vec![],
            label: "worktree".into(),
            custom_display: Some(worktree_shortcut),
            description: None,
            pinned: false,
        });
    }
    default_shortcuts.push(HintItem {
        keys: vec![],
        label: "navigate".into(),
        custom_display: Some("\u{2191}\u{2193}"),
        description: None,
        pinned: false,
    });
    if ctx.pending_delete {
        default_shortcuts.clear();
        default_shortcuts.push(HintItem {
            keys: vec![],
            label: "confirm delete".into(),
            custom_display: Some("y"),
            description: None,
            pinned: false,
        });
        default_shortcuts.push(HintItem {
            keys: vec![],
            label: "cancel".into(),
            custom_display: Some("n"),
            description: None,
            pinned: false,
        });
    } else if !controls_hidden {
        default_shortcuts.push(HintItem {
            keys: vec![],
            label: "filter".into(),
            custom_display: Some("f"),
            description: None,
            pinned: false,
        });
        default_shortcuts.push(HintItem {
            keys: vec![],
            label: "delete".into(),
            custom_display: Some("d"),
            description: None,
            pinned: false,
        });
    }

    let config = PickerConfig {
        title: Some("Resume session"),
        show_search_hint: true,
        expandable: true,
        esc_clears_query: true,
        shortcuts: Some(&default_shortcuts),
        pending_hint: ctx.pending_hint,
        non_selectable: &non_selectable_indices,
        non_selectable_clickable: &[],
        shortcuts_area: ctx.shortcuts_area,
        tabs: None,
        active_tab: 0,
        filter_label: (!controls_hidden).then(|| ctx.source_filter.label()),
        filter_key_hint: (!controls_hidden).then_some("f"),
        filter_active: !controls_hidden && ctx.source_filter.is_active(),
        header_note: hidden_hint.as_deref(),
        action_keys: if controls_hidden || ctx.pending_delete {
            &[]
        } else {
            &[('d', "delete")]
        },
        disable_search: false,
        compact_bottom_bar: false,
        search_only_on_slash: false,
        vim_normal_first: crate::appearance::cache::load_vim_mode(),
    };

    picker::render_picker(
        buf,
        area,
        theme,
        ctx.state,
        &picker_entries,
        &config,
        ctx.loading,
        ctx.tick,
    )
}

/// Only one is rendered: the severity-aware pick from `startup::banner_warning`, so a
/// runtime-pushed Warning displaces an earlier Info entry.
fn render_startup_warnings(
    area: Rect,
    buf: &mut Buffer,
    theme: &Theme,
    warnings: &[StartupWarning],
) -> Option<Rect> {
    let w = crate::startup::banner_warning(warnings)?;

    // Skip the import-claude startup warning entirely
    // The import row in the menu carries the call-to-action with the same visual weight as every other welcome menu item
    // Showing the warning text in addition to the menu row would be redundant
    if w.message.starts_with("Import Claude settings")
        || w.message.starts_with("Claude settings detected")
    {
        return None;
    }
    let color = match w.severity {
        crate::startup::WarningSeverity::Warning => theme.warning,
        crate::startup::WarningSeverity::Info => theme.gray_dim,
    };
    let style = Style::default().fg(color);

    let mut lines: Vec<Line<'_>> = w
        .message
        .lines()
        .map(|l| Line::from(Span::styled(l, style)).alignment(Alignment::Center))
        .collect();
    if let Some(ref action) = w.action {
        lines.push(Line::from(Span::styled(action.as_str(), style)).alignment(Alignment::Center));
    }

    Paragraph::new(lines).render(area, buf);
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::app_view::SessionPickerEntry;
    use crate::views::picker::PickerState;
    use crate::views::session_picker::{build_grouped_picker_entries, build_session_entry_data};

    fn badge_text(mode: VersionBadgeMode, team: Option<&str>) -> String {
        let area = Rect::new(0, 0, 80, 1);
        let mut buf = Buffer::empty(area);
        render_version_badge(area, &mut buf, &Theme::current(), team, 0, false, mode);
        (0..area.width)
            .map(|x| buf.cell((x, 0)).map_or(" ", |c| c.symbol()).to_string())
            .collect::<String>()
            .trim()
            .to_string()
    }

    /// The badge carries the product name, the version, and the channel, and never a release label.
    /// The hero footer prints a channel only on alpha and beta builds, so on stable it must not end on a separator.
    #[test]
    fn version_badge_carries_no_release_label() {
        let full = badge_text(VersionBadgeMode::Full, Some("acme"));
        let inline = badge_text(VersionBadgeMode::HeroInline, None);
        let footer = badge_text(VersionBadgeMode::HeroFooter, Some("acme"));

        for rendered in [&full, &inline, &footer] {
            assert!(
                !rendered.contains("Beta"),
                "badge must not label the product: {rendered:?}"
            );
        }
        assert!(full.contains("MLX Agent"), "full badge: {full:?}");
        assert!(inline.contains("MLX Agent"), "inline badge: {inline:?}");
        assert!(footer.contains("acme"), "footer keeps the team: {footer:?}");
        assert!(
            !footer.ends_with('\u{2502}'),
            "footer must not end on a separator: {footer:?}"
        );
    }

    fn make_entry(id: &str, summary: &str, repo_name: &str) -> SessionPickerEntry {
        SessionPickerEntry {
            id: id.into(),
            summary: summary.into(),
            updated_at: chrono::Utc::now(),
            created_at: chrono::Utc::now(),
            cwd: format!("/home/user/{repo_name}"),
            hostname: None,
            source: "local".into(),
            model_id: None,
            num_messages: 1,
            last_active_at: None,
            branch: None,
            repo_name: repo_name.into(),
            worktree_label: None,
            last_turn_summary: None,
            last_recap: None,
            session_kind: None,
            card_detail: None,
        }
    }

    fn render_params<'a>(
        trust_state: &'a TrustState,
        session_picker: Option<&'a [SessionPickerEntry]>,
    ) -> WelcomeRenderParams<'a> {
        WelcomeRenderParams {
            prompt_focus: WelcomePromptFocus::Unfocused,
            trust_state,
            tip: None,
            model_name: "test",
            model_notice: None,
            flags: &[],
            selected: None,
            team_name: None,
            has_claude_import: false,
            mouse_pos: None,
            session_picker,
            session_picker_loading: false,
            compact: false,
            pending_hint: None,
            startup_warnings: &[],
            foreign_resume_hint: None,
            is_api_key_auth: false,
            session_picker_content_results: None,
            session_picker_content_loading: false,
            session_picker_entries_query: None,
            welcome_tick: 0,
            session_picker_grouped: false,
            session_picker_source_filter: crate::views::session_picker::SourceFilter::default(),
            session_picker_pending_delete: false,
            chat_mode: false,
            cwd: std::path::Path::new("/repo"),
            #[cfg(feature = "local-workspace")]
            workspace_mode: WelcomeWorkspaceMode::Sandbox,
            #[cfg(feature = "local-workspace")]
            workspace_mode_startup_locked: false,
            #[cfg(feature = "local-workspace")]
            workspace_mode_ack_pending: false,
        }
    }

    fn render_done_text(params: &WelcomeRenderParams<'_>) -> String {
        let area = Rect::new(0, 0, 100, 40);
        let mut buf = Buffer::empty(area);
        let mut prompt = PromptWidget::new();
        let mut picker = PickerState::default();
        render_welcome(area, &mut buf, params, &mut prompt, &mut picker);
        buffer_text(&buf)
    }

    #[test]
    fn foreign_resume_tip_names_each_tool_and_age() {
        use xai_grok_foreign_sessions::ForeignSessionTool;

        let trust = TrustState::Done;
        for (tool, label) in [
            (ForeignSessionTool::Claude, "Claude Code"),
            (ForeignSessionTool::Codex, "Codex"),
            (ForeignSessionTool::Cursor, "Cursor"),
        ] {
            let hint = xai_grok_foreign_sessions::RecentForeignSession {
                tool,
                native_id: "native-id".into(),
                age: std::time::Duration::from_secs(125),
            };
            let mut params = render_params(&trust, None);
            params.foreign_resume_hint = Some(&hint);
            let text = render_done_text(&params);
            assert!(text.contains(&format!("Coming from {label}?")), "{text}");
            assert!(text.contains("2m ago"), "{text}");
            assert!(text.contains("ctrl+u"), "{text}");
        }
    }

    fn png() -> [u8; 8] {
        [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n']
    }

    fn seed_static_owner(owner_id: u64) {
        let _ = crate::terminal::overlay::static_image(&png(), 20, 10, 0, 0, owner_id)
            .unwrap()
            .commit();
    }

    fn assert_promptless_clear(result: WelcomeRenderResult, owner_id: u64) {
        let post_flush = result
            .post_flush_escapes
            .expect("promptless welcome must clear ID 1");
        assert!(post_flush.as_str().contains("a=d"));
        let before_write =
            crate::terminal::overlay::static_image(&png(), 20, 10, 0, 0, owner_id).unwrap();
        assert!(
            !before_write.as_str().contains("a=T"),
            "constructing the clear must not commit ownership"
        );
        post_flush.write_to(&mut Vec::new()).unwrap();
        let after_write =
            crate::terminal::overlay::static_image(&png(), 20, 10, 0, 0, owner_id).unwrap();
        assert!(
            after_write.as_str().contains("a=T"),
            "writing the clear must commit ownership"
        );
    }

    #[test]
    fn picker_welcome_returns_paired_overlay_clear() {
        let _guard = crate::terminal::image::set_protocol_for_test(
            crate::terminal::image::GraphicsProtocol::Kitty,
        );
        crate::terminal::overlay::reset_owner();
        seed_static_owner(82);
        let trust_state = TrustState::Done;
        let sessions = [make_entry("session-1", "summary", "repo")];
        let params = render_params(&trust_state, Some(&sessions));
        let area = Rect::new(0, 0, 100, 40);
        let mut buf = Buffer::empty(area);
        let mut prompt = PromptWidget::new();
        let mut picker = PickerState::default();

        let result = render_welcome(area, &mut buf, &params, &mut prompt, &mut picker);
        assert_promptless_clear(result, 82);
    }

    /// RENDER half of the header-gate invariant (the input half is
    /// `session_picker::tests::grouped_entry_map_empty_query_with_loading_has_no_header`). A
    /// render-only header row shifts arrow-key row indices.
    #[test]
    fn render_header_gate_uses_effective_query() {
        use ratatui::buffer::Buffer;
        use ratatui::layout::Rect;

        let theme = crate::theme::Theme::default();
        let area = Rect::new(0, 0, 80, 20);
        // Content-only hit: title shares nothing with the query "hit".
        let entries = vec![make_entry("conv-1", "Quarterly roadmap notes", "repo")];

        let render = |entries_query: Option<&str>| -> String {
            let mut buf = Buffer::empty(area);
            let mut state = PickerState::default();
            state.set_query("hit");
            render_session_picker(
                area,
                &mut buf,
                &theme,
                SessionPickerRenderMode::Fullscreen,
                &mut SessionPickerRenderCtx {
                    state: &mut state,
                    sessions: Some(&entries),
                    cwd: std::path::Path::new("/repo"),
                    loading: false,
                    pending_hint: None,
                    shortcuts_area: None,
                    content_results: None,
                    content_loading: true,
                    entries_query,
                    tick: 0,
                    grouped: false,
                    source_filter: crate::views::session_picker::SourceFilter::default(),
                    pending_delete: false,
                    chat_mode: true,
                },
            );
            (0..area.height)
                .map(|y| {
                    (0..area.width)
                        .map(|x| {
                            buf.cell((x, y))
                                .map_or(' ', |c| c.symbol().chars().next().unwrap_or(' '))
                        })
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n")
        };

        let stamped = render(Some("hit"));
        assert!(
            !stamped.contains("Searching session content"),
            "stamp==live must not render the search header:\n{stamped}"
        );
        assert!(
            stamped.contains("Quarterly roadmap notes"),
            "stamped server hit must render:\n{stamped}"
        );

        let unstamped = render(None);
        assert!(
            unstamped.contains("Searching session content"),
            "in-flight search without the stamp must render the header:\n{unstamped}"
        );
    }

    #[test]
    fn headless_hidden_external_hint_pins_above_list() {
        use ratatui::buffer::Buffer;
        use ratatui::layout::Rect;

        let theme = crate::theme::Theme::default();
        let area = Rect::new(0, 0, 80, 24);
        let mut entries: Vec<SessionPickerEntry> = (0..20)
            .map(|i| {
                let mut entry =
                    make_entry(&format!("s{i}"), &format!("native session {i}"), "repo");
                entry.session_kind = Some("headless".into());
                entry
            })
            .collect();
        let mut foreign = make_entry("f1", "Claude work", "repo");
        foreign.source = "claude".into();
        entries.push(foreign);

        let mut buf = Buffer::empty(area);
        let mut state = PickerState::default();
        render_session_picker(
            area,
            &mut buf,
            &theme,
            SessionPickerRenderMode::Fullscreen,
            &mut SessionPickerRenderCtx {
                state: &mut state,
                sessions: Some(&entries),
                cwd: std::path::Path::new("/repo"),
                loading: false,
                pending_hint: None,
                shortcuts_area: None,
                content_results: None,
                content_loading: false,
                entries_query: None,
                tick: 0,
                grouped: false,
                source_filter: crate::views::session_picker::SourceFilter::Headless,
                pending_delete: false,
                chat_mode: false,
            },
        );
        let screen = (0..area.height)
            .map(|y| {
                (0..area.width)
                    .map(|x| {
                        buf.cell((x, y))
                            .map_or(' ', |c| c.symbol().chars().next().unwrap_or(' '))
                    })
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        let hint = screen.find("external session");
        let first_row = screen.find("native session 0");
        assert!(
            hint.is_some(),
            "Headless page must show the hidden-external hint:\n{screen}"
        );
        assert!(
            first_row.is_none() || hint.unwrap() < first_row.unwrap(),
            "hint must stay pinned above the first list row:\n{screen}"
        );
    }

    #[test]
    fn grouped_entries_insert_headers() {
        let entries = vec![
            make_entry("s1", "Fix auth", "xai"),
            make_entry("s2", "Add streaming", "xai"),
            make_entry("s3", "Nuke tables", "fw-1"),
        ];
        let indices: Vec<usize> = (0..entries.len()).collect();
        let state = PickerState::default();
        let built = build_session_entry_data(&entries, &indices, &state, 80);
        let fields_vecs: Vec<Vec<crate::views::picker::PickerField>> =
            built.iter().map(|_| Vec::new()).collect();

        let (result, non_sel) =
            build_grouped_picker_entries(&entries, &indices, &built, &fields_vecs, &state, None);

        // Two headers and three rows make five entries
        assert_eq!(result.len(), 5);
        // Groups are sorted alphabetically: fw-1 before xai.
        // Header positions: 0 (fw-1), 2 (xai)
        assert_eq!(non_sel.len(), 5);
        assert_eq!(
            non_sel,
            vec![true, false, true, false, false],
            "header/row selectability: {non_sel:?}"
        );

        // Verify headers
        assert!(
            matches!(result.first(), Some(crate::views::picker::PickerEntry::Header { label }) if label == &"fw-1")
        );
        assert!(
            matches!(result.get(2), Some(crate::views::picker::PickerEntry::Header { label }) if label == &"xai")
        );
    }

    #[test]
    fn grouped_entries_pin_current_repo_first() {
        // The render path (build_grouped_picker_entries) must pin the current working directory's repo group ahead of the alphabetical rest
        // That matches build_entry_map's index ordering
        let entries = vec![
            make_entry("s1", "Fix auth", "aaa"),
            make_entry("s2", "Add streaming", "zzz"),
        ];
        let indices: Vec<usize> = (0..entries.len()).collect();
        let state = PickerState::default();
        let built = build_session_entry_data(&entries, &indices, &state, 80);
        let fields_vecs: Vec<Vec<crate::views::picker::PickerField>> =
            built.iter().map(|_| Vec::new()).collect();

        // Pin "zzz": it leads despite sorting last alphabetically.
        let (result, _) = build_grouped_picker_entries(
            &entries,
            &indices,
            &built,
            &fields_vecs,
            &state,
            Some("zzz"),
        );
        assert!(
            matches!(result.first(), Some(crate::views::picker::PickerEntry::Header { label }) if label == &"zzz"),
            "current repo group pinned first"
        );
        assert!(
            matches!(result.get(2), Some(crate::views::picker::PickerEntry::Header { label }) if label == &"aaa"),
            "remaining group follows alphabetically"
        );
    }

    #[test]
    fn grouped_entries_single_group_has_one_header() {
        let entries = vec![
            make_entry("s1", "Fix auth", "xai"),
            make_entry("s2", "Add streaming", "xai"),
        ];
        let indices: Vec<usize> = (0..entries.len()).collect();
        let state = PickerState::default();
        let built = build_session_entry_data(&entries, &indices, &state, 80);
        let fields_vecs: Vec<Vec<crate::views::picker::PickerField>> =
            built.iter().map(|_| Vec::new()).collect();

        let (result, non_sel) =
            build_grouped_picker_entries(&entries, &indices, &built, &fields_vecs, &state, None);

        assert_eq!(result.len(), 3); // one header and two rows
        assert_eq!(non_sel, vec![true, false, false]);
    }

    #[test]
    fn grouped_entries_empty_input() {
        let entries: Vec<SessionPickerEntry> = vec![];
        let indices: Vec<usize> = vec![];
        let state = PickerState::default();
        let built = build_session_entry_data(&entries, &indices, &state, 80);
        let fields_vecs: Vec<Vec<crate::views::picker::PickerField>> = vec![];

        let (result, non_sel) =
            build_grouped_picker_entries(&entries, &indices, &built, &fields_vecs, &state, None);

        assert!(result.is_empty());
        assert!(non_sel.is_empty());
    }

    #[test]
    fn grouped_entries_rows_are_indented() {
        let entries = vec![make_entry("s1", "Fix auth", "xai")];
        let indices: Vec<usize> = vec![0];
        let state = PickerState::default();
        let built = build_session_entry_data(&entries, &indices, &state, 80);
        let fields_vecs: Vec<Vec<crate::views::picker::PickerField>> =
            built.iter().map(|_| Vec::new()).collect();

        let (result, _) =
            build_grouped_picker_entries(&entries, &indices, &built, &fields_vecs, &state, None);

        // Grouped rows are indented one column under their header
        if let Some(crate::views::picker::PickerEntry::Row(row)) = result.get(1) {
            assert_eq!(row.indent, 1);
        } else {
            panic!("expected Row, got Header");
        }
    }

    fn resume_picker_config() -> crate::views::picker::PickerConfig<'static> {
        crate::views::picker::PickerConfig {
            title: Some("Resume session"),
            show_search_hint: true,
            expandable: true,
            esc_clears_query: true,
            shortcuts: None,
            pending_hint: None,
            non_selectable: &[],
            non_selectable_clickable: &[],
            shortcuts_area: None,
            tabs: None,
            active_tab: 0,
            filter_label: None,
            filter_key_hint: None,
            filter_active: false,
            header_note: None,
            action_keys: &[],
            disable_search: false,
            compact_bottom_bar: false,
            search_only_on_slash: false,
            vim_normal_first: false,
        }
    }

    #[test]
    fn e_key_expands_selected_entry_in_resume_picker() {
        use crate::views::picker::{PickerOutcome, handle_picker_input};
        use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};

        let mut state = PickerState::default();
        let config = resume_picker_config();
        let ev = Event::Key(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::NONE));
        let outcome = handle_picker_input(&ev, &mut state, 3, &config);
        assert!(matches!(outcome, PickerOutcome::Expand(0)));
    }

    #[test]
    fn e_key_routes_to_search_when_active() {
        use crate::views::picker::{PickerOutcome, handle_picker_input};
        use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};

        let mut state = PickerState::input_active();
        let config = resume_picker_config();
        let ev = Event::Key(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::NONE));
        let outcome = handle_picker_input(&ev, &mut state, 3, &config);
        assert!(matches!(outcome, PickerOutcome::QueryChanged));
        assert_eq!(state.query(), "e");
    }

    #[test]
    fn hero_box_active_on_wide_tall_terminal() {
        // 90 cols, 50 rows: meets the minimum for the hero box.
        let area = Rect::new(0, 0, 90, 50);
        let layout = WelcomeLayout::compute(WelcomeLayoutInput {
            content_area: area,
            menu_height: 4,
            ..Default::default()
        });
        assert!(layout.has_hero_box(), "hero box should be active at 90x50");
        assert!(layout.hero_box.width > 0);
        assert!(layout.hero_box.height > 0);
        // Logo and menu slots are zero in hero box mode (content is inside the box).
        assert_eq!(layout.logo.width, 0);
        assert_eq!(layout.menu.width, 0);
        // Sub-rects inside the hero box are valid; the logo slot collapses because the MLX fork hides the mark.
        assert_eq!(layout.hero_logo.height, 0);
        assert!(layout.hero_menu.height > 0);
        assert_eq!(layout.hero_version.height, 1);
    }

    /// Every reserved `Length` row kept its requested height; ratatui shrinks over-committed rows instead of placing them outside the area.
    fn places_every_row(layout: &WelcomeLayout, input: &WelcomeLayoutInput) -> bool {
        let prompt_height = input.prompt_height.unwrap_or(PROMPT_HEIGHT);
        let stacked_rows =
            layout.menu.height == input.menu_height && layout.error.height == input.error_height;
        (layout.has_hero_box() || stacked_rows)
            && layout.tip.height == input.tip_height
            && layout.prompt.height == prompt_height
            && layout.version.height == 1
    }

    fn assert_places_every_row(layout: &WelcomeLayout, input: &WelcomeLayoutInput) {
        assert!(
            places_every_row(layout, input),
            "a row lost height: menu {} tip {} prompt {} version {} for prompt {:?} in {:?}",
            layout.menu.height,
            layout.tip.height,
            layout.prompt.height,
            layout.version.height,
            input.prompt_height,
            input.content_area
        );
    }

    #[test]
    fn hero_box_prompt_grows_into_the_flex_gap_and_holds_the_box_still() {
        let area = Rect::new(0, 0, 90, 50);
        let input = |prompt_height| WelcomeLayoutInput {
            content_area: area,
            menu_height: 4,
            prompt_height,
            ..Default::default()
        };
        let one_line = WelcomeLayout::compute(input(None));
        let five_lines = WelcomeLayout::compute(input(Some(PROMPT_HEIGHT + 4)));
        assert!(one_line.has_hero_box() && five_lines.has_hero_box());
        assert_eq!(one_line.prompt.height, PROMPT_HEIGHT);
        assert_eq!(five_lines.prompt.height, PROMPT_HEIGHT + 4);
        assert_eq!(five_lines.version, one_line.version);
        assert_eq!(five_lines.prompt.bottom(), one_line.prompt.bottom());
        assert_eq!(
            five_lines.hero_box, one_line.hero_box,
            "a taller draft eats the flex gap before moving the hero box"
        );
        assert_places_every_row(&five_lines, &input(Some(PROMPT_HEIGHT + 4)));
    }

    #[test]
    fn hero_box_moves_up_only_once_the_flex_gap_is_gone() {
        // 90x26: an 11-row box, a one-row flex gap and an 11-row prompt fit exactly (min_content_height 25)
        let area = Rect::new(0, 0, 90, 26);
        let input = |prompt_height| WelcomeLayoutInput {
            content_area: area,
            menu_height: 4,
            prompt_height,
            ..Default::default()
        };
        let one_line = WelcomeLayout::compute(input(None));
        let tall = WelcomeLayout::compute(input(Some(PROMPT_HEIGHT + 8)));
        assert!(one_line.has_hero_box() && tall.has_hero_box());
        assert_eq!(one_line.hero_box.y, 3, "centered with the one-line prompt");
        assert_eq!(tall.hero_box.y, 1, "clamped to the real slack");
        assert_eq!(tall.hero_box.height, one_line.hero_box.height);
        assert_places_every_row(&tall, &input(Some(PROMPT_HEIGHT + 8)));
    }

    #[test]
    fn hero_box_yields_to_stacked_when_the_draft_needs_its_rows() {
        // 26 rows fit the 11-row box beside a one-line prompt, not beside a 13-row draft
        let area = Rect::new(0, 0, 90, 26);
        let input = |prompt_height| WelcomeLayoutInput {
            content_area: area,
            menu_height: 4,
            prompt_height,
            ..Default::default()
        };
        assert!(WelcomeLayout::compute(input(None)).has_hero_box());
        let max = prompt_max_height(&input(None));
        assert_eq!(max, 13);
        let tall = WelcomeLayout::compute(input(Some(max)));
        assert!(!tall.has_hero_box());
        // No logo rows (hidden) + menu 4 + flex + prompt 13 + version 2 fits under 26
        assert_eq!(tall.logo_tier, LogoTier::Hidden);
        assert_places_every_row(&tall, &input(Some(max)));
    }

    /// The MLX fork always hides the logo: no draft height ever reserves logo rows.
    #[test]
    fn stacked_logo_is_hidden_at_every_draft_height() {
        let area = Rect::new(0, 0, 80, 22);
        let input = |prompt_height| WelcomeLayoutInput {
            content_area: area,
            menu_height: 4,
            prompt_height,
            ..Default::default()
        };
        let max = prompt_max_height(&input(None));
        for prompt_height in PROMPT_HEIGHT..=max {
            let layout = WelcomeLayout::compute(input(Some(prompt_height)));
            assert_eq!(layout.logo_tier, LogoTier::Hidden, "prompt {prompt_height}");
            assert_eq!(layout.logo.height, 0, "prompt {prompt_height}");
            assert_places_every_row(&layout, &input(Some(prompt_height)));
        }
    }

    /// The cap must leave room for every other stacked row: default tip, privacy banner (2), a startup warning, the import menu row.
    /// Where even the one-line box is squeezed on main (under ~14 rows), the cap must simply refuse to grow.
    #[test]
    fn stacked_prompt_grows_and_keeps_rows_inside_short_terminals() {
        for height in [12u16, 14, 16, 18, 20, 22, 25, 30] {
            for (error_height, menu_height, tip_height) in [
                (0u16, 4u16, 0u16),
                (0, 4, 1),
                (0, 4, 2),
                (2, 5, 1),
                (3, 5, 2),
            ] {
                let area = Rect::new(0, 0, 60, height);
                let case = format!(
                    "height {height} error {error_height} menu {menu_height} tip {tip_height}"
                );
                let input = |prompt_height| WelcomeLayoutInput {
                    content_area: area,
                    error_height,
                    menu_height,
                    tip_height,
                    prompt_height: Some(prompt_height),
                    ..Default::default()
                };
                let max = prompt_max_height(&input(PROMPT_HEIGHT));
                let one_line = WelcomeLayout::compute(input(PROMPT_HEIGHT));
                if places_every_row(&one_line, &input(PROMPT_HEIGHT)) {
                    let tall = WelcomeLayout::compute(input(max));
                    assert!(
                        places_every_row(&tall, &input(max)),
                        "{case}: tall draft squeezed a row"
                    );
                } else {
                    assert_eq!(max, PROMPT_HEIGHT, "{case}: no room to grow");
                }
            }
        }
    }

    /// The reserved logo rows and the painted art stay in lock-step; in the MLX fork both are zero.
    #[test]
    fn stacked_logo_art_matches_the_rows_reserved_for_a_tall_draft() {
        let area = Rect::new(0, 0, 60, 26);
        let input = |prompt_height| WelcomeLayoutInput {
            content_area: area,
            menu_height: 4,
            prompt_height,
            ..Default::default()
        };
        let one_line = WelcomeLayout::compute(input(None));
        assert_eq!(one_line.logo_tier, LogoTier::Hidden);
        assert_eq!(one_line.logo.height, one_line.logo_tier.rows());

        let tall = WelcomeLayout::compute(input(Some(13)));
        assert_eq!(tall.logo_tier, LogoTier::Hidden);
        assert_eq!(tall.logo.height, tall.logo_tier.rows());
        assert_places_every_row(&tall, &input(Some(13)));
    }

    #[test]
    fn prompt_max_height_is_half_the_area_unless_the_column_needs_the_rows() {
        let cap = |content_height, tip_height| {
            prompt_max_height(&WelcomeLayoutInput {
                content_area: Rect::new(0, 0, 60, content_height),
                menu_height: 4,
                tip_height,
                ..Default::default()
            })
        };
        assert_eq!(cap(4, 0), PROMPT_HEIGHT);
        assert_eq!(cap(50, 1), 25);
        // 18 rows with the default tip: gap 1 + menu 4 + flex 1 + tip 2 + version 2 leaves 8, not 9
        assert_eq!(cap(18, 1), 8);
        assert_eq!(cap(18, 0), 9);
    }

    /// The consent screen passes 0 prompt rows and must sit exactly where it did before the composer could grow.
    #[test]
    fn zero_row_prompt_is_not_charged_for_a_one_line_box_when_centering() {
        // 80x28, a 9-row body, a 2-row menu: hidden logo 0 + gap 1 + gap 1 + body 9 leaves room
        // and the zero-row prompt must not be charged phantom rows when centering
        let area = Rect::new(0, 0, 80, 28);
        let layout = WelcomeLayout::compute_stacked(WelcomeLayoutInput {
            content_area: area,
            error_height: 9,
            menu_height: 2,
            prompt_height: Some(0),
            ..Default::default()
        });
        assert_eq!(layout.logo_tier, LogoTier::Hidden);
        assert_eq!(layout.prompt.height, 0);
    }

    /// End to end: the draft measured in `render_welcome` is what sizes the box, not a hand-fed `prompt_height`.
    #[test]
    fn render_welcome_sizes_the_composer_from_the_draft() {
        let trust = TrustState::Done;
        let params = render_params(&trust, None);
        let area = Rect::new(0, 0, 100, 40);
        let mut picker = PickerState::default();

        let mut prompt = PromptWidget::new();
        let mut buf = Buffer::empty(area);
        let empty = render_welcome(area, &mut buf, &params, &mut prompt, &mut picker);
        assert_eq!(empty.prompt_rect.map(|r| r.height), Some(PROMPT_HEIGHT));

        prompt.set_text("a\nb\nc");
        let mut buf = Buffer::empty(area);
        let three_lines = render_welcome(area, &mut buf, &params, &mut prompt, &mut picker);
        assert_eq!(
            three_lines.prompt_rect.map(|r| r.height),
            Some(PROMPT_HEIGHT + 2)
        );
        assert_eq!(
            three_lines.prompt_rect.map(|r| r.bottom()),
            empty.prompt_rect.map(|r| r.bottom()),
            "the box grows upward from its anchored bottom"
        );
    }

    /// Rows of the painted buffer that hold braille logo art.
    fn painted_logo_rows(buf: &Buffer) -> u16 {
        let area = buf.area;
        (area.top()..area.bottom())
            .filter(|&y| {
                (area.left()..area.right()).any(|x| {
                    buf.cell((x, y))
                        .map(|c| c.symbol())
                        .unwrap_or("")
                        .chars()
                        .any(|c| ('\u{2800}'..='\u{28FF}').contains(&c))
                })
            })
            .count() as u16
    }

    /// End to end: a draft that steps the logo tier down paints the compact art, not the full art clipped into fewer rows.
    #[test]
    fn render_welcome_paints_the_logo_tier_the_draft_leaves_room_for() {
        let trust = TrustState::Done;
        let params = render_params(&trust, None);
        // 60 cols keeps the stacked layout; the top bar and margins take 3 rows, so 29 rows give the 26-row content area
        // whose full logo fits beside an 11-row draft but not the 13-row cap
        let area = Rect::new(0, 0, 60, 29);
        let mut picker = PickerState::default();
        let mut prompt = PromptWidget::new();

        let mut buf = Buffer::empty(area);
        let _ = render_welcome(area, &mut buf, &params, &mut prompt, &mut picker);
        assert_eq!(painted_logo_rows(&buf), logo::full_logo_line_count());

        prompt.set_text(&["line"; 30].join("\n"));
        let mut buf = Buffer::empty(area);
        let tall = render_welcome(area, &mut buf, &params, &mut prompt, &mut picker);
        assert_eq!(tall.prompt_rect.map(|r| r.height), Some(13));
        assert_eq!(painted_logo_rows(&buf), logo::compact_logo_line_count());
    }

    #[test]
    fn hero_box_inactive_on_narrow_terminal() {
        // 80 cols is below the 90-col threshold.
        let area = Rect::new(0, 0, 80, 50);
        let layout = WelcomeLayout::compute(WelcomeLayoutInput {
            content_area: area,
            menu_height: 4,
            ..Default::default()
        });
        assert!(
            !layout.has_hero_box(),
            "hero box should be inactive at 80x50"
        );
        assert_eq!(layout.hero_box.width, 0);
    }

    #[test]
    fn hero_box_boundary_at_min_width() {
        let just_below = Rect::new(0, 0, 89, 50);
        let layout = WelcomeLayout::compute(WelcomeLayoutInput {
            content_area: just_below,
            menu_height: 4,
            ..Default::default()
        });
        assert!(
            !layout.has_hero_box(),
            "hero box should be inactive at 89 cols"
        );

        let at_threshold = Rect::new(0, 0, 90, 50);
        let layout = WelcomeLayout::compute(WelcomeLayoutInput {
            content_area: at_threshold,
            menu_height: 4,
            ..Default::default()
        });
        assert!(
            layout.has_hero_box(),
            "hero box should be active at 90 cols"
        );
    }

    #[test]
    fn hero_box_inactive_when_compact() {
        // Compact mode (session picker visible) never uses the hero box.
        let area = Rect::new(0, 0, 120, 50);
        let layout = WelcomeLayout::compute(WelcomeLayoutInput {
            content_area: area,
            menu_height: 4,
            compact: true,
            prompt_compact: true,
            ..Default::default()
        });
        assert!(
            !layout.has_hero_box(),
            "hero box should be inactive in compact mode"
        );
        assert_eq!(layout.hero_box.width, 0);
    }

    #[test]
    fn hero_box_inactive_on_short_terminal() {
        // 16 rows is one short of the 17 the box needs (11 box + 1 flex gap + 5 fixed-below), so it falls back to the stacked layout
        let area = Rect::new(0, 0, 90, 16);
        let layout = WelcomeLayout::compute(WelcomeLayoutInput {
            content_area: area,
            menu_height: 4,
            ..Default::default()
        });
        assert!(
            !layout.has_hero_box(),
            "hero box should be inactive at 90x16 (needs 17 rows)"
        );
    }

    #[test]
    fn hero_box_inactive_when_warning_would_overflow() {
        // Regression: the hidden logo leaves a 10-row box (right column wins), so even a 3-item menu
        // needs error 2 + gap 1 + box 10 + flex 1 + fixed_below 5 = 19 rows.
        // A startup warning on an 18-row terminal pushes past that and the gate must fall back
        // to the stacked layout instead of overflowing by a row
        let area = Rect::new(0, 0, 90, 18);
        let with_warning = WelcomeLayout::compute(WelcomeLayoutInput {
            content_area: area,
            error_height: 2,
            menu_height: 3,
            ..Default::default()
        });
        assert!(!with_warning.has_hero_box());
        // The same terminal fits the box once the warning is gone.
        let no_warning = WelcomeLayout::compute(WelcomeLayoutInput {
            content_area: area,
            menu_height: 3,
            ..Default::default()
        });
        assert!(no_warning.has_hero_box());
    }

    #[test]
    fn blocked_layout_stays_stacked_on_wide_terminal() {
        // The login / ZDR screens render through render_welcome_blocked, which only paints the stacked logo/menu rects
        // compute_stacked must never hand them a hero-box layout (which zeroes those rects)
        // That holds even on a wide, tall terminal where the normal path picks the hero box
        let area = Rect::new(0, 0, 120, 40);
        assert!(
            WelcomeLayout::compute(WelcomeLayoutInput {
                content_area: area,
                menu_height: 2,
                ..Default::default()
            })
            .has_hero_box(),
            "sanity: the normal path should pick the hero box at 120x40"
        );
        let blocked = WelcomeLayout::compute_stacked(WelcomeLayoutInput {
            content_area: area,
            menu_height: 2,
            ..Default::default()
        });
        assert!(!blocked.has_hero_box());
        // The MLX fork hides the mark, so no logo rows are reserved on the login screen.
        assert_eq!(blocked.logo.height, 0);
        assert!(
            blocked.menu.height > 0,
            "menu must be painted on the login screen"
        );
    }

    #[test]
    fn hero_box_does_not_overflow_with_tall_menu() {
        // A 6-item menu makes the box 2 rows taller than the default-4 box. The centering pad (derived
        // from the default box) must be clamped. Otherwise the box gets pushed down and the version row
        // clips at exactly min_content_height.
        let area = Rect::new(0, 0, 100, 19);
        let layout = WelcomeLayout::compute(WelcomeLayoutInput {
            content_area: area,
            menu_height: 6,
            ..Default::default()
        });
        assert!(
            layout.has_hero_box(),
            "hero box should be active at the boundary"
        );
        // top_pad must clamp to 0, so the box sits at the top, not pushed down.
        assert_eq!(
            layout.hero_box.y, area.y,
            "box pushed down by unclamped pad"
        );
        assert!(
            layout.version.y + layout.version.height <= area.y + area.height,
            "version row (y={}, h={}) overflows content height {}",
            layout.version.y,
            layout.version.height,
            area.height,
        );
    }

    #[test]
    fn hero_box_height_accounts_for_borders_and_padding() {
        // The logo is hidden, so the right column alone sizes the inner height. With menu_height=3:
        // right_col = version 1 + subtitle 1 + gap 1 + menu 3 = 6, inner = max(0, 6) = 6.
        // hero_box_height = 2 (borders) + 2 (v_pad) + 6 = 10.
        let area = Rect::new(0, 0, 100, 50);
        let layout = WelcomeLayout::compute(WelcomeLayoutInput {
            content_area: area,
            menu_height: 3,
            ..Default::default()
        });
        assert!(layout.has_hero_box());
        assert_eq!(layout.hero_box.height, 10);
    }

    #[test]
    fn hero_box_logo_top_aligned() {
        let area = Rect::new(0, 0, 100, 50);
        let layout = WelcomeLayout::compute(WelcomeLayoutInput {
            content_area: area,
            menu_height: 3,
            ..Default::default()
        });
        // Logo y should be at hero_box.y + 1 (border) + 1 (v_pad).
        assert_eq!(layout.hero_logo.y, layout.hero_box.y + 2);
    }

    #[test]
    fn hero_box_keeps_one_bottom_pad_below_actions() {
        let area = Rect::new(0, 0, 100, 50);
        let layout = WelcomeLayout::compute(WelcomeLayoutInput {
            content_area: area,
            menu_height: 4,
            ..Default::default()
        });
        assert_eq!(layout.hero_subtitle.height, 1);
        let menu_bottom = layout.hero_menu.y + layout.hero_menu.height;
        let border_bottom = layout.hero_box.y + layout.hero_box.height - 1;
        assert_eq!(
            border_bottom - menu_bottom,
            1,
            "one pad row below the actions"
        );
    }

    /// Flatten a rendered buffer into one string for substring assertions.
    fn buffer_text(buf: &Buffer) -> String {
        let area = *buf.area();
        let mut out = String::new();
        for y in area.y..area.y + area.height {
            for x in area.x..area.x + area.width {
                if let Some(cell) = buf.cell((x, y)) {
                    out.push_str(cell.symbol());
                }
            }
            out.push('\n');
        }
        out
    }
}
