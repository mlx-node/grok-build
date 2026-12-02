//! Mermaid diagram detection and the on-screen affordance row.
//!
//! The markdown renderer draws ` ```mermaid ` blocks inline as Unicode box-drawing art.
//! This module detects those blocks in an agent message via the generic [`CodeBlockSpan`](xai_grok_markdown::CodeBlockSpan) API.
//! It exposes each diagram's clean source so `[Copy Source]` can copy it on click.
//! For `auto`/`on` a clickable affordance row (`◇ mermaid   [Copy Source]`) is placed beneath the inline art.
//! For `off` only the inline art is shown.

use std::ops::Range;

use ratatui::text::Line;
use unicode_width::UnicodeWidthStr;
use xai_grok_markdown::MarkdownRenderView;

use crate::appearance::RenderMermaid;
use crate::scrollback::types::{BlockLine, BlockOutput};

/// Fence info string identifying a Mermaid diagram.
pub const MERMAID_INFO: &str = "mermaid";

/// Subtle `◇ mermaid` marker: the leading (dim, non-clickable) label on the affordance row.
const MERMAID_LABEL: &str = "\u{25c7} mermaid";

/// Affordance-row button label: copy the diagram's Mermaid source.
const AFFORDANCE_COPY_SOURCE: &str = "[Copy Source]";

/// Display-column gap between the leading label and the affordance-row button.
const AFFORDANCE_GAP: u16 = 3;

/// A detected Mermaid block within a rendered agent message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MermaidBlock {
    /// The clean diagram source: the fence body with container markers (blockquote `>`, list indentation) stripped and CRLF normalized.
    /// Taken from [`CodeBlockSpan::body`](xai_grok_markdown::CodeBlockSpan::body).
    /// For a blockquoted or list-nested diagram this is the de-prefixed code, not the raw source slice.
    pub source: String,
    /// Range of pre-wrap rendered body lines this diagram occupies, as indices into [`MarkdownRenderView::lines`].
    /// Mirrors [`CodeBlockSpan::output_line_range`](xai_grok_markdown::CodeBlockSpan::output_line_range).
    pub prewrap_line_range: Range<usize>,
}

/// Whether a fence info string identifies a Mermaid diagram: its first whitespace-delimited token equals `mermaid` (case-insensitive).
/// ` ```mermaid `, ` ```Mermaid `, and ` ```mermaid theme=base ` all match while a code block in another language does not.
fn is_mermaid_info(info: &str) -> bool {
    info.split_whitespace()
        .next()
        .is_some_and(|token| token.eq_ignore_ascii_case(MERMAID_INFO))
}

/// The view's code-block spans that are Mermaid fences, in document order.
fn mermaid_spans<'a>(
    view: &'a MarkdownRenderView,
) -> impl Iterator<Item = &'a xai_grok_markdown::CodeBlockSpan> {
    view.code_blocks
        .iter()
        .filter(|span| is_mermaid_info(&span.info))
}

/// Filter a rendered view's code-block spans down to Mermaid fences.
/// Returns one [`MermaidBlock`] per closed ` ```mermaid ` fence, in document order, carrying the clean de-prefixed diagram source.
/// Allocates a `source` String per block; for the per-frame render path that only needs line positions use [`mermaid_block_ranges`] instead.
pub fn mermaid_blocks(view: &MarkdownRenderView) -> Vec<MermaidBlock> {
    mermaid_spans(view)
        .map(|span| MermaidBlock {
            source: span.body.clone(),
            prewrap_line_range: span.output_line_range.clone(),
        })
        .collect()
}

/// Pre-wrap line ranges of the view's Mermaid fences, in document order.
///
/// The allocation-free counterpart of [`mermaid_blocks`] for the render hot path (caption placement needs only line positions, never the source).
pub fn mermaid_block_ranges(view: &MarkdownRenderView) -> Vec<Range<usize>> {
    mermaid_spans(view)
        .map(|span| span.output_line_range.clone())
        .collect()
}

/// Detected Mermaid diagrams for one agent message. Records detection results and exposes
/// each diagram's clean source for `[Copy Source]`. Constructed once at message
/// construction/finish (never per streaming chunk), like the image/video references.
#[derive(Debug, Clone, Default)]
pub struct MermaidContent {
    blocks: Vec<MermaidBlock>,
}

impl MermaidContent {
    /// Detect Mermaid blocks in a finished render view.
    pub fn from_view(view: &MarkdownRenderView) -> Self {
        Self {
            blocks: mermaid_blocks(view),
        }
    }

    /// Whether the message contains any Mermaid diagrams.
    pub fn is_empty(&self) -> bool {
        self.blocks.is_empty()
    }

    /// Number of detected diagrams.
    pub fn len(&self) -> usize {
        self.blocks.len()
    }

    /// Diagram source at `idx`, if it exists.
    pub fn source(&self, idx: usize) -> Option<&str> {
        self.blocks.get(idx).map(|b| b.source.as_str())
    }
}

/// How a detected Mermaid block's affordance row is presented.
/// The diagram itself is always drawn inline as Unicode art by the markdown renderer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MermaidDisplay {
    /// The inline diagram art alone, with no affordance row (`render_mermaid = off`).
    SourceOnly,
    /// The inline diagram art plus the clickable affordance row (`◇ mermaid   [Copy Source]`): `auto`/`on`.
    Affordances,
}

/// Terminal graphics capability is intentionally not consulted: the affordance row is plain text
/// plus a mouse hit-rect, so it works identically in every terminal.
pub fn mermaid_display(setting: RenderMermaid) -> MermaidDisplay {
    match setting {
        RenderMermaid::Off => MermaidDisplay::SourceOnly,
        RenderMermaid::Auto | RenderMermaid::On => MermaidDisplay::Affordances,
    }
}

/// The clickable affordance row is painted by the interactive draw loop, which minimal never runs. It would commit
/// as a blank reserved line and its button would be inert. Suppressing it keeps the inline diagram art (the source
/// stays natively selectable) without the dead row.
pub fn mermaid_display_static(setting: RenderMermaid, static_commit: bool) -> MermaidDisplay {
    if static_commit {
        MermaidDisplay::SourceOnly
    } else {
        mermaid_display(setting)
    }
}

/// Which click action an affordance-row button triggers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AffordanceKind {
    /// Copy the diagram's Mermaid source.
    CopySource,
}

/// One button in a diagram's affordance row, with its start column so the painted label and the click hit-rect can't drift.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AffordanceButton {
    /// Display label, e.g. `[Copy Source]`.
    pub label: &'static str,
    /// The click action this button triggers.
    pub kind: AffordanceKind,
    /// Start column, in display cells from the affordance row's left edge.
    pub col: u16,
}

/// The full affordance-row layout: the leading `◇ mermaid` label and the `[Copy Source]` button (with its column).
/// The painter and the click hit-rect draw from one source of truth and can't drift.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AffordanceRow {
    /// `(start_col, text)` of the leading dim, non-clickable `◇ mermaid` label.
    pub label: (u16, &'static str),
    /// `[Copy Source]` with its start column (shifted right past the leading label).
    pub buttons: [AffordanceButton; 1],
}

/// The affordance row's button laid out starting at `start_col` (which leaves room for the leading `◇ mermaid` label).
fn affordance_buttons(start_col: u16) -> [AffordanceButton; 1] {
    [AffordanceButton {
        label: AFFORDANCE_COPY_SOURCE,
        kind: AffordanceKind::CopySource,
        col: start_col,
    }]
}

/// The whole affordance-row layout for a diagram: the leading `◇ mermaid` label and the `[Copy Source]` button shifted past it.
/// One source of truth shared by the painter and hit-testing, so the painted column and click hit-rect align.
pub(crate) fn affordance_row() -> AffordanceRow {
    let buttons_start = UnicodeWidthStr::width(MERMAID_LABEL) as u16 + AFFORDANCE_GAP;
    let buttons = affordance_buttons(buttons_start);
    AffordanceRow {
        label: (0, MERMAID_LABEL),
        buttons,
    }
}

/// A diagram's clickable affordance row, anchored within a block's output.
/// Carries only the row position plus the diagram source that `[Copy Source]` copies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiagramAffordance {
    /// Post-wrap, block-relative row offset of the affordance row (its index in the block's `output()` lines).
    pub row_offset: u16,
    /// Diagram source (the fence body); copied when `[Copy Source]` is clicked.
    pub source: String,
}

/// Post-wrap end row of every pre-wrap line, indexed by pre-wrap line number. It can't drift from the media-row /
/// hyperlink mappings.
fn prewrap_end_rows(lines: &[BlockLine]) -> Vec<usize> {
    let mut ends = Vec::new();
    for (row, prewrap) in crate::scrollback::types::prewrap_index_per_row(lines)
        .into_iter()
        .enumerate()
    {
        if let Some(slot) = ends.get_mut(prewrap) {
            *slot = row + 1;
        } else {
            ends.push(row + 1);
        }
    }
    ends
}

/// Row in `lines` at which a continuation row sits right after each non-empty pre-wrap range's last body row.
/// Callers insert back-to-front without invalidating earlier positions.
fn diagram_insert_rows(lines: &[BlockLine], ranges: &[Range<usize>]) -> Vec<(usize, usize)> {
    let ends = prewrap_end_rows(lines);
    ranges
        .iter()
        .enumerate()
        .filter(|(_, range)| !range.is_empty())
        .filter_map(|(idx, range)| ends.get(range.end - 1).map(|&insert_at| (insert_at, idx)))
        .collect()
}

/// A non-selectable continuation row inserted beneath a diagram.
/// `separator` means not selectable (excluded from copy).
/// The empty joiner marks it a continuation of the diagram's last logical line, so the pre-wrap to post-wrap walk for hyperlinks is unaffected.
fn continuation_row(line: Line<'static>) -> BlockLine {
    BlockLine::separator(line).with_joiner(Some(String::new()))
}

/// Insert a blank, non-selectable affordance row beneath each detected diagram and return one [`DiagramAffordance`]
/// per inserted row (document order). So it neither shifts pre-wrap line indices nor reaches the clipboard.
pub(crate) fn apply_affordance_rows(
    output: &mut BlockOutput,
    prewrap_ranges: &[Range<usize>],
    mut source_for: impl FnMut(usize) -> String,
) -> Vec<DiagramAffordance> {
    let inserts = diagram_insert_rows(&output.lines, prewrap_ranges);
    let affordances: Vec<DiagramAffordance> = inserts
        .iter()
        .enumerate()
        .map(|(k, &(insert_at, idx))| DiagramAffordance {
            row_offset: (insert_at + k) as u16,
            source: source_for(idx),
        })
        .collect();
    for &(insert_at, _) in inserts.iter().rev() {
        output
            .lines
            .insert(insert_at, continuation_row(Line::from(String::new())));
    }
    affordances
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scrollback::types::Selectable;
    use crate::syntax::get_syntect;
    use crate::theme::md_style;
    use xai_grok_markdown::StreamingMarkdownRenderer;

    /// Render markdown to a view and collect the detected mermaid blocks.
    fn detect(src: &str, pretty: bool) -> Vec<MermaidBlock> {
        let mut renderer = StreamingMarkdownRenderer::new(md_style::style(), pretty);
        renderer.push(src);
        let view = renderer.finish(Some(get_syntect()));
        mermaid_blocks(&view)
    }

    #[test]
    fn detects_mermaid_and_ignores_other_fences() {
        let src =
            "intro\n\n```rust\nfn a() {}\n```\n\n```mermaid\nflowchart TD\n  A --> B\n```\n\nbye\n";
        for pretty in [true, false] {
            let blocks = detect(src, pretty);
            assert_eq!(blocks.len(), 1, "pretty={pretty}");
            let Some(block) = blocks.first() else {
                panic!("expected one mermaid block");
            };
            // `source` is the clean fence body (trailing newline included).
            assert_eq!(block.source, "flowchart TD\n  A --> B\n");
            assert!(!block.prewrap_line_range.is_empty());
        }
    }

    #[test]
    fn detects_multiple_mermaid_blocks_in_order() {
        let src = "```mermaid\nA-->B\n```\n\ntext\n\n```mermaid\nC-->D\n```\n";
        let blocks = detect(src, true);
        assert_eq!(blocks.len(), 2);
        let [b0, b1] = blocks.as_slice() else {
            panic!("expected two mermaid blocks: {blocks:?}");
        };
        assert_eq!(b0.source, "A-->B\n");
        assert_eq!(b1.source, "C-->D\n");
        assert!(b0.prewrap_line_range.end <= b1.prewrap_line_range.start);
    }

    #[test]
    fn detect_blockquote_fence_yields_clean_source() {
        // The blockquote case: the closing fence is "> ```" and the source must come out de-prefixed (no leaked "> "/"│ "), in both modes
        let src = "> ```mermaid\n> flowchart TD\n>   A --> B\n> ```\n";
        for pretty in [true, false] {
            let blocks = detect(src, pretty);
            assert_eq!(blocks.len(), 1, "pretty={pretty}");
            assert_eq!(
                blocks.first().map(|b| b.source.as_str()),
                Some("flowchart TD\n  A --> B\n"),
                "pretty={pretty}"
            );
        }
    }

    #[test]
    fn detect_list_nested_fence_yields_clean_source() {
        let src = "- item\n  ```mermaid\n  flowchart TD\n    A --> B\n  ```\n";
        for pretty in [true, false] {
            let blocks = detect(src, pretty);
            assert_eq!(blocks.len(), 1, "pretty={pretty}");
            assert_eq!(
                blocks.first().map(|b| b.source.as_str()),
                Some("flowchart TD\n  A --> B\n"),
                "pretty={pretty}"
            );
        }
    }

    #[test]
    fn detect_matches_info_first_token_case_insensitively() {
        // `mermaid theme=base`, `Mermaid` and `MERMAID` all detect; a different first token does not
        for info in ["mermaid theme=base", "Mermaid", "MERMAID"] {
            let src = format!("```{info}\nA-->B\n```\n");
            assert_eq!(detect(&src, true).len(), 1, "info={info:?}");
        }
        assert!(detect("```mermaidx\nA-->B\n```\n", true).is_empty());
        assert!(detect("```rust\nlet a = 1;\n```\n", true).is_empty());
    }

    #[test]
    fn block_ranges_match_block_spans() {
        let mut renderer = StreamingMarkdownRenderer::new(md_style::style(), true);
        renderer.push("```mermaid\nA-->B\n```\n\ntext\n\n```mermaid\nC-->D\n```\n");
        let view = renderer.finish(Some(get_syntect()));
        let from_blocks: Vec<Range<usize>> = mermaid_blocks(&view)
            .into_iter()
            .map(|b| b.prewrap_line_range)
            .collect();
        assert_eq!(mermaid_block_ranges(&view), from_blocks);
    }

    #[test]
    fn no_blocks_for_non_mermaid_or_empty() {
        assert!(detect("just prose, no fences\n", true).is_empty());
        assert!(detect("```python\nprint(1)\n```\n", true).is_empty());
    }

    #[test]
    fn open_fence_during_stream_is_not_detected() {
        // Detection is meaningful only on a closed fence; an unterminated fence in the streamed tail yields no block until it closes
        let mut renderer = StreamingMarkdownRenderer::new(md_style::style(), true);
        renderer.push_and_render("```mermaid\nflowchart TD\n", Some(get_syntect()));
        assert!(mermaid_blocks(&renderer.view()).is_empty());
        renderer.push_and_render("A --> B\n```\n", Some(get_syntect()));
        let view = renderer.finish(Some(get_syntect()));
        assert_eq!(mermaid_blocks(&view).len(), 1);
    }

    #[test]
    fn mermaid_content_skeleton_detects_source_without_render_state() {
        let mut renderer = StreamingMarkdownRenderer::new(md_style::style(), true);
        renderer.push("```mermaid\nA-->B\n```\n");
        let view = renderer.finish(Some(get_syntect()));
        let content = MermaidContent::from_view(&view);
        assert_eq!(content.len(), 1);
        assert!(!content.is_empty());
        assert_eq!(content.source(0), Some("A-->B\n"));
        assert_eq!(content.source(1), None);
    }

    #[test]
    fn display_selection_matrix() {
        // Off: inline art only; Auto/On: inline art and the clickable affordance row (no capability input)
        assert_eq!(
            mermaid_display(RenderMermaid::Off),
            MermaidDisplay::SourceOnly
        );
        for setting in [RenderMermaid::Auto, RenderMermaid::On] {
            assert_eq!(
                mermaid_display(setting),
                MermaidDisplay::Affordances,
                "setting={setting:?}",
            );
        }
    }

    #[test]
    fn static_commit_forces_source_only() {
        // Minimal (static commit) suppresses the affordance row for every setting; non-static keeps the normal per-setting behavior
        for setting in [RenderMermaid::Off, RenderMermaid::Auto, RenderMermaid::On] {
            assert_eq!(
                mermaid_display_static(setting, true),
                MermaidDisplay::SourceOnly,
                "static_commit must force SourceOnly (setting={setting:?})",
            );
            assert_eq!(
                mermaid_display_static(setting, false),
                mermaid_display(setting),
                "non-static must match mermaid_display (setting={setting:?})",
            );
        }
    }

    #[test]
    fn affordance_buttons_start_after_the_label_with_a_fixed_gap() {
        // The button starts at `start_col` (leaving room for the leading `◇ mermaid` label plus gap).
        let start = UnicodeWidthStr::width(MERMAID_LABEL) as u16 + AFFORDANCE_GAP;
        let buttons = affordance_buttons(start);
        assert_eq!(
            buttons.map(|b| (b.label, b.kind)),
            [("[Copy Source]", AffordanceKind::CopySource)],
        );
        assert_eq!(buttons[0].col, start);
    }

    #[test]
    fn affordance_row_has_label_and_copy_source_button() {
        // Display widths: `◇ mermaid` (9) + gap (3), so `[Copy Source]` starts at col 12.
        let start = UnicodeWidthStr::width(MERMAID_LABEL) as u16 + AFFORDANCE_GAP;
        let row = affordance_row();
        assert_eq!(row.label, (0, MERMAID_LABEL));
        assert_eq!(row.buttons.map(|b| b.col), [start]);
        assert_eq!(row.buttons.map(|b| b.label), ["[Copy Source]"]);
    }

    /// Build a `BlockOutput` whose joiners describe the given pre-wrap to row layout.
    /// `wraps[i]` is the number of post-wrap rows pre-wrap line `i` occupies (at least 1).
    fn output_with_wraps(wraps: &[usize]) -> BlockOutput {
        let mut lines = Vec::new();
        for (pre, &rows) in wraps.iter().enumerate() {
            for row in 0..rows {
                let joiner = if row == 0 { None } else { Some(String::new()) };
                lines.push(BlockLine::text(format!("pre{pre}-row{row}")).with_joiner(joiner));
            }
        }
        BlockOutput { lines }
    }

    fn caption_text(line: &BlockLine) -> String {
        line.content
            .spans
            .iter()
            .map(|s| s.content.as_ref())
            .collect()
    }

    /// One-element range slice (a bound value, so it sidesteps the `single_range_in_vec_init` lint that a `&[a..b]` literal trips).
    fn one(range: Range<usize>) -> Vec<Range<usize>> {
        vec![range]
    }

    #[test]
    fn prewrap_end_rows_handles_wrapping() {
        // pre0: 1 row, pre1: 2 rows, pre2: 1 row, so the rows are [0],[1,2],[3]
        let out = output_with_wraps(&[1, 2, 1]);
        assert_eq!(prewrap_end_rows(&out.lines), vec![1, 3, 4]);
    }

    #[test]
    fn apply_affordance_rows_inserts_blank_rows_and_reports_source() {
        // Two diagrams at pre-wrap 0..1 and 2..3 in a 4-line output; each affordance row carries its own diagram's source (document order)
        let mut out = output_with_wraps(&[1, 1, 1, 1]);
        let sources = ["A-->B\n", "C-->D\n"];
        let mut iter = sources.into_iter();
        let affs = apply_affordance_rows(&mut out, &[0..1, 2..3], |_| {
            iter.next().unwrap().to_string()
        });

        // One blank, non-selectable continuation row inserted per diagram.
        assert_eq!(out.lines.len(), 6);
        let blanks: Vec<usize> = out
            .lines
            .iter()
            .enumerate()
            .filter(|(_, l)| matches!(l.selectable, Selectable::None))
            .map(|(i, _)| i)
            .collect();
        assert_eq!(blanks, vec![1, 4], "affordance rows after each diagram");

        // The reported offsets point at the inserted rows in the FINAL output.
        assert_eq!(affs.len(), 2);
        let [a0, a1] = affs.as_slice() else {
            panic!("expected two affordances: {affs:?}");
        };
        assert_eq!(a0.row_offset, 1);
        assert_eq!(a1.row_offset, 4);
        assert!(matches!(
            out.lines.get(1).map(|l| &l.selectable),
            Some(&Selectable::None)
        ));
        assert!(matches!(
            out.lines.get(4).map(|l| &l.selectable),
            Some(&Selectable::None)
        ));
        assert_eq!(a0.source, "A-->B\n");
        assert_eq!(a1.source, "C-->D\n");
    }

    #[test]
    fn apply_affordance_rows_offset_follows_wrapped_body() {
        // The diagram's single body pre-wrap line (index 1) wraps to two rows [1,2]; the affordance row must land after the LAST wrapped row (3)
        let mut out = output_with_wraps(&[1, 2, 1]);
        let affs = apply_affordance_rows(&mut out, &one(1..2), |_| "A-->B\n".to_string());
        assert_eq!(affs.len(), 1);
        assert_eq!(affs.first().map(|a| a.row_offset), Some(3));
        assert!(matches!(
            out.lines.get(3).map(|l| &l.selectable),
            Some(&Selectable::None)
        ));
        // The trailing pre2 row is pushed down, not overwritten.
        let Some(line) = out.lines.get(4) else {
            panic!("expected trailing pre2 row: {out:?}");
        };
        assert_eq!(caption_text(line), "pre2-row0");
    }
}
