//! Readonly, virtualized patch display inspired by Diffs from Pierre.
//! Parse an externally supplied patch into [`DiffFile`]s, retain one
//! [`DiffState`] for all of them in the owner, and build [`Diff`] during rendering.
mod conflict;
mod decoration;
mod document;
mod mark;
mod parser;
#[cfg(test)]
mod parser_tests;
mod presentation;
mod selection;
mod special_chars;
mod state;

pub use conflict::{DiffConflict, DiffConflictResolution};
pub use decoration::{DiffDecoration, DiffGutterMarker, DiffSpanHighlight};
pub use document::{
    DiffFile, DiffFileStatus, DiffLinePosition, DiffLineRange, DiffSide, DiffTextPosition,
};
pub use mark::DiffMark;
pub use parser::{DiffParseError, DiffParseOptions};
pub use presentation::{DiffInlineUnit, inline_changes_between};
pub use state::{
    DiffEvent, DiffFoldMemory, DiffLineEdit, DiffScrollAnchor, DiffState, DiffVisibleFold,
};

use std::{collections::HashMap, rc::Rc, sync::Arc};

use gpui::{
    AnyElement, App, Axis, ClickEvent, ClipboardItem, Context, ElementId, Entity, EntityId,
    Focusable as _, HighlightStyle, Hsla, InteractiveElement as _, IntoElement, KeyBinding,
    ListOffset, MouseButton, ParentElement as _, Pixels, RenderOnce, SharedString,
    StatefulInteractiveElement as _, StyleRefinement, Styled, TextRun, Window, div, list, point,
    prelude::FluentBuilder as _, px,
};
use gpui_base::TestSupportExt as _;
#[cfg(feature = "test-support")]
use gpui_base::TestTextExt as _;
use rust_i18n::t;

use crate::{
    ActiveTheme as _, Icon, IconName, Side, Sizable as _, StyledExt as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Copy, SelectAll},
    scroll::{ScrollableMask, Scrollbar},
    tooltip::{ManagedTooltipExt as _, Tooltip},
    v_flex,
};
use actions::*;
use conflict::ConflictPart;
use decoration::{Decorations, GutterMarkers, SpanHighlights};
use presentation::FilePresentation;
use selection::{CodeText, SelectionLayer};
use state::{DisplayRow, FoldExpansion, LayoutKey, SelectedLines};

// Private: bindings serve the focused code body only.
mod actions {
    gpui::actions!(
        diff,
        [
            ScrollUp,
            ScrollDown,
            ScrollLeft,
            ScrollRight,
            PageUp,
            PageDown,
            First,
            Last,
            ExtendUp,
            ExtendDown
        ]
    );
}

pub(crate) fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("up", ScrollUp, Some("Diff")),
        KeyBinding::new("down", ScrollDown, Some("Diff")),
        KeyBinding::new("left", ScrollLeft, Some("Diff")),
        KeyBinding::new("right", ScrollRight, Some("Diff")),
        KeyBinding::new("pageup", PageUp, Some("Diff")),
        KeyBinding::new("pagedown", PageDown, Some("Diff")),
        KeyBinding::new("home", First, Some("Diff")),
        KeyBinding::new("end", Last, Some("Diff")),
        KeyBinding::new("shift-up", ExtendUp, Some("Diff")),
        KeyBinding::new("shift-down", ExtendDown, Some("Diff")),
        KeyBinding::new(
            if cx.platform_info().is_mac() {
                "cmd-c"
            } else {
                "ctrl-c"
            },
            Copy,
            Some("Diff"),
        ),
        KeyBinding::new(
            if cx.platform_info().is_mac() {
                "cmd-a"
            } else {
                "ctrl-a"
            },
            SelectAll,
            Some("Diff"),
        ),
    ]);
}

/// How a [`Diff`] presents the two sides of each file.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum DiffMode {
    /// The original and modified source side by side.
    Split,
    /// One column, with deleted lines before added lines.
    #[default]
    Unified,
}

/// Which part of a row is emphasized while the pointer is over it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum DiffHoverHighlight {
    #[default]
    None,
    /// The whole line.
    Line,
    /// The line-number gutter.
    LineNumber,
    /// The line and its line number.
    Both,
}

/// How the start of each hunk is marked.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum DiffHunkSeparator {
    /// The `@@` header, including the enclosing scope Git reports.
    #[default]
    Metadata,
    /// The count of lines the patch does not supply before the hunk.
    LineInfo,
    /// A thin divider.
    Simple,
}

/// How changed lines are marked beside the code.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum DiffChangeIndicator {
    /// `+` and `−` signs.
    #[default]
    Signs,
    /// A colored bar.
    Bars,
    /// No marker.
    None,
}

/// Application-owned content attached to a source line or to a whole file.
///
/// The stable ID belongs to the annotation itself, while the target uses the
/// file path and, for a line, its side and one-based source line, independent
/// of folding.
#[derive(Clone)]
pub struct DiffAnnotation {
    id: ElementId,
    path: SharedString,
    position: Option<DiffLinePosition>,
}

impl DiffAnnotation {
    /// Attaches content beneath a source line.
    pub fn line(id: impl Into<ElementId>, position: DiffLinePosition) -> Self {
        Self {
            id: id.into(),
            path: position.path().clone(),
            position: Some(position),
        }
    }
    /// Attaches content beneath the header of the file at `path`.
    pub fn file(id: impl Into<ElementId>, path: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            path: path.into(),
            position: None,
        }
    }
    pub fn id(&self) -> &ElementId {
        &self.id
    }
    /// The [`DiffFile::path`] of the annotated file.
    pub fn path(&self) -> &SharedString {
        &self.path
    }
    /// The annotated line, or `None` for a file annotation.
    pub fn position(&self) -> Option<&DiffLinePosition> {
        self.position.as_ref()
    }
}

type FileRenderer = Rc<dyn Fn(&DiffFile, &mut Window, &mut App) -> AnyElement>;
type AnnotationRenderer = Rc<dyn Fn(&DiffAnnotation, &mut Window, &mut App) -> AnyElement>;
type MarkerRenderer = Rc<dyn Fn(&DiffGutterMarker, &mut Window, &mut App) -> AnyElement>;
type RangeHandler = Rc<dyn Fn(&DiffLineRange, &mut Window, &mut App)>;
type ClickHandler = Rc<dyn Fn(&DiffLinePosition, &ClickEvent, &mut Window, &mut App)>;
type HoverHandler = Rc<dyn Fn(Option<&DiffLinePosition>, &mut Window, &mut App)>;
type TextHoverHandler =
    Rc<dyn Fn(Option<&DiffTextPosition>, gpui::Modifiers, &mut Window, &mut App)>;
type TextClickHandler = Rc<dyn Fn(&DiffTextPosition, &ClickEvent, &mut Window, &mut App) -> bool>;

#[derive(Default)]
struct HeaderSlots {
    content: Option<FileRenderer>,
    prefix: Option<FileRenderer>,
    title_suffix: Option<FileRenderer>,
    suffix: Option<FileRenderer>,
}

#[derive(Default)]
struct Annotations {
    items: Vec<DiffAnnotation>,
    lines: HashMap<DiffLinePosition, Vec<usize>>,
    files: HashMap<SharedString, Vec<usize>>,
}

/// A themed readonly code-review surface in split or unified mode.
///
/// All files of the supplied state share one virtualized list, each introduced
/// by its header. The component owns its scrolling, so give it a bounded
/// height. Long lines scroll horizontally unless [`Diff::soft_wrap`] is set;
/// file headers and review annotations are explicit slots, and application
/// commands remain owned by the application.
#[derive(IntoElement)]
pub struct Diff {
    state: Entity<DiffState>,
    style: StyleRefinement,
    line_number: bool,
    syntax_highlight: bool,
    header_visible: bool,
    hover_highlight: DiffHoverHighlight,
    hunk_separator: DiffHunkSeparator,
    change_indicator: DiffChangeIndicator,
    change_background: bool,
    soft_wrap: bool,
    split_ratio: f32,
    scrollbar_side: Side,
    line_number_side: Side,
    header: HeaderSlots,
    annotations: Rc<Annotations>,
    annotation_content: Option<AnnotationRenderer>,
    decorations: Rc<Decorations>,
    span_highlights: Rc<SpanHighlights>,
    gutter_markers: Rc<GutterMarkers>,
    gutter_marker_content: Option<MarkerRenderer>,
    gutter_marker_columns: usize,
    divider_markers: Rc<GutterMarkers>,
    divider_marker_content: Option<MarkerRenderer>,
    on_add_annotation: Option<RangeHandler>,
    on_line_click: Option<ClickHandler>,
    on_line_hover: Option<HoverHandler>,
    on_text_hover: Option<TextHoverHandler>,
    on_text_click: Option<TextClickHandler>,
    text_cursor: Option<gpui::CursorStyle>,
}

fn file_renderer<F, E>(render: F) -> FileRenderer
where
    F: Fn(&DiffFile, &mut Window, &mut App) -> E + 'static,
    E: IntoElement,
{
    Rc::new(move |file, window, cx| render(file, window, cx).into_any_element())
}

impl Diff {
    pub fn new(state: &Entity<DiffState>) -> Self {
        Self {
            state: state.clone(),
            style: StyleRefinement::default(),
            line_number: true,
            syntax_highlight: true,
            header_visible: true,
            hover_highlight: DiffHoverHighlight::default(),
            hunk_separator: DiffHunkSeparator::default(),
            change_indicator: DiffChangeIndicator::default(),
            change_background: true,
            soft_wrap: false,
            split_ratio: 0.5,
            scrollbar_side: Side::Right,
            line_number_side: Side::Left,
            header: HeaderSlots::default(),
            annotations: Rc::default(),
            annotation_content: None,
            decorations: Rc::default(),
            span_highlights: Rc::default(),
            gutter_markers: Rc::default(),
            gutter_marker_content: None,
            gutter_marker_columns: 1,
            divider_markers: Rc::default(),
            divider_marker_content: None,
            on_add_annotation: None,
            on_line_click: None,
            on_line_hover: None,
            on_text_hover: None,
            on_text_click: None,
            text_cursor: None,
        }
    }
    /// Shows the original and modified line-number lanes. Default is true.
    pub fn line_number(mut self, value: bool) -> Self {
        self.line_number = value;
        self
    }
    /// Emphasizes syntax once the state has prepared it. Default is true.
    pub fn syntax_highlight(mut self, value: bool) -> Self {
        self.syntax_highlight = value;
        self
    }
    /// Places the vertical scrollbar along the left or right edge. Default
    /// is [`Side::Right`], over the code; on the left it takes a lane of its
    /// own beside the code, so the line numbers stay uncovered.
    pub fn scrollbar_side(mut self, side: Side) -> Self {
        self.scrollbar_side = side;
        self
    }
    /// Places the line numbers before or after the code. Default is
    /// [`Side::Left`]. On the right they follow the code and its markers, and
    /// stay along the right edge while the code scrolls sideways beneath
    /// them. Only single-column rows, those of [`DiffMode::Unified`] and of
    /// files shown in one column, place them on the right; the two sides of a
    /// split row keep them before their code.
    pub fn line_number_side(mut self, side: Side) -> Self {
        self.line_number_side = side;
        self
    }
    /// Shows a header above each file. Default is true.
    pub fn header_visible(mut self, visible: bool) -> Self {
        self.header_visible = visible;
        self
    }
    /// Emphasizes the line, its number, or both under the pointer. Default is none.
    pub fn hover_highlight(mut self, highlight: DiffHoverHighlight) -> Self {
        self.hover_highlight = highlight;
        self
    }
    /// Marks the start of each hunk. Default is [`DiffHunkSeparator::Metadata`].
    pub fn hunk_separator(mut self, separator: DiffHunkSeparator) -> Self {
        self.hunk_separator = separator;
        self
    }
    /// Marks changed lines beside the code. Default is [`DiffChangeIndicator::Signs`].
    pub fn change_indicator(mut self, indicator: DiffChangeIndicator) -> Self {
        self.change_indicator = indicator;
        self
    }
    /// Tints changed lines. Default is true. Inline changes stay emphasized.
    pub fn change_background(mut self, value: bool) -> Self {
        self.change_background = value;
        self
    }
    /// Wraps long lines at the column width instead of scrolling horizontally.
    /// Default is false.
    pub fn soft_wrap(mut self, value: bool) -> Self {
        self.soft_wrap = value;
        self
    }
    /// Gives the original column this share of the width in split mode,
    /// clamped to 0.1..=0.9. Default is 0.5. Without soft wrap, each column
    /// keeps its share and clips its long lines, and the code of both columns
    /// scrolls horizontally together.
    pub fn split_ratio(mut self, ratio: f32) -> Self {
        self.split_ratio = if ratio.is_finite() {
            ratio.clamp(0.1, 0.9)
        } else {
            0.5
        };
        self
    }
    /// Supplies annotations with stable identities and targets.
    ///
    /// Rows re-measure when annotations are added, removed or replaced, and
    /// whenever they are visible, so annotation content may change height freely.
    pub fn annotations(mut self, annotations: impl IntoIterator<Item = DiffAnnotation>) -> Self {
        let mut index = Annotations {
            items: annotations.into_iter().collect(),
            ..Annotations::default()
        };
        for (ix, annotation) in index.items.iter().enumerate() {
            match &annotation.position {
                Some(position) => index.lines.entry(position.clone()).or_default().push(ix),
                None => index
                    .files
                    .entry(annotation.path.clone())
                    .or_default()
                    .push(ix),
            }
        }
        self.annotations = Rc::new(index);
        self
    }
    /// Renders each supplied annotation. Application state and commands stay with the owner.
    pub fn render_annotation<F, E>(mut self, render: F) -> Self
    where
        F: Fn(&DiffAnnotation, &mut Window, &mut App) -> E + 'static,
        E: IntoElement,
    {
        self.annotation_content = Some(Rc::new(move |annotation, window, cx| {
            render(annotation, window, cx).into_any_element()
        }));
        self
    }
    /// Supplies line backgrounds that mark source ranges, such as diagnostics or
    /// references, without changing the selection.
    pub fn decorations(mut self, decorations: impl IntoIterator<Item = DiffDecoration>) -> Self {
        self.decorations = Rc::new(Decorations::new(decorations));
        self
    }
    /// Emphasizes character spans inside lines, such as search matches, over
    /// decorations and inline emphasis.
    pub fn span_highlights(
        mut self,
        highlights: impl IntoIterator<Item = DiffSpanHighlight>,
    ) -> Self {
        self.span_highlights = Rc::new(SpanHighlights::new(highlights));
        self
    }
    /// Supplies markers for the marker lane, shown once both markers and
    /// [`Self::render_gutter_marker`] are set.
    ///
    /// The lane holds one marker per line; when several target the same line,
    /// the first supplied is shown.
    pub fn gutter_markers(mut self, markers: impl IntoIterator<Item = DiffGutterMarker>) -> Self {
        self.gutter_markers = Rc::new(GutterMarkers::new(markers));
        self
    }
    /// Widens the marker lane to `columns` squares one row high, for markers
    /// that hold several controls side by side. Default is one; zero counts
    /// as one.
    pub fn gutter_marker_columns(mut self, columns: usize) -> Self {
        self.gutter_marker_columns = columns.max(1);
        self
    }
    /// Renders each gutter marker within a lane one row high and as wide as
    /// [`Self::gutter_marker_columns`] squares.
    ///
    /// Return a focusable control such as a small ghost button labeled with
    /// [`DiffGutterMarker::label`], so the marker works with the pointer and
    /// keyboard. Presses inside the lane do not start a selection.
    pub fn render_gutter_marker<F, E>(mut self, render: F) -> Self
    where
        F: Fn(&DiffGutterMarker, &mut Window, &mut App) -> E + 'static,
        E: IntoElement,
    {
        self.gutter_marker_content = Some(Rc::new(move |marker, window, cx| {
            render(marker, window, cx).into_any_element()
        }));
        self
    }
    /// Supplies markers for the column between the two sides of a split view,
    /// shown in [`DiffMode::Split`] once both markers and
    /// [`Self::render_divider_marker`] are set; unified views ignore them.
    ///
    /// A marker on either side's line of a row shows in that row, so a row
    /// that only deletes or only adds can carry one. The column holds one
    /// marker per row; when several match, the first supplied is shown, and
    /// the original side's line is looked up first.
    pub fn divider_markers(mut self, markers: impl IntoIterator<Item = DiffGutterMarker>) -> Self {
        self.divider_markers = Rc::new(GutterMarkers::new(markers));
        self
    }
    /// Renders each divider marker within a column one row high and wide,
    /// at the top of its row. Presses inside the column do not start a
    /// selection.
    pub fn render_divider_marker<F, E>(mut self, render: F) -> Self
    where
        F: Fn(&DiffGutterMarker, &mut Window, &mut App) -> E + 'static,
        E: IntoElement,
    {
        self.divider_marker_content = Some(Rc::new(move |marker, window, cx| {
            render(marker, window, cx).into_any_element()
        }));
        self
    }
    /// Replaces the content of each file header, keeping its shell, separator
    /// and collapse control.
    pub fn render_header<F, E>(mut self, render: F) -> Self
    where
        F: Fn(&DiffFile, &mut Window, &mut App) -> E + 'static,
        E: IntoElement,
    {
        self.header.content = Some(file_renderer(render));
        self
    }
    /// Inserts content before the path in the default header.
    pub fn render_header_prefix<F, E>(mut self, render: F) -> Self
    where
        F: Fn(&DiffFile, &mut Window, &mut App) -> E + 'static,
        E: IntoElement,
    {
        self.header.prefix = Some(file_renderer(render));
        self
    }
    /// Inserts compact content immediately after the path in the default header.
    pub fn render_header_title_suffix<F, E>(mut self, render: F) -> Self
    where
        F: Fn(&DiffFile, &mut Window, &mut App) -> E + 'static,
        E: IntoElement,
    {
        self.header.title_suffix = Some(file_renderer(render));
        self
    }
    /// Inserts trailing content after the change statistics in the default header.
    pub fn render_header_suffix<F, E>(mut self, render: F) -> Self
    where
        F: Fn(&DiffFile, &mut Window, &mut App) -> E + 'static,
        E: IntoElement,
    {
        self.header.suffix = Some(file_renderer(render));
        self
    }
    /// Compatibility alias for [`Self::render_annotation`].
    pub fn annotation_content<F, E>(self, render: F) -> Self
    where
        F: Fn(&DiffAnnotation, &mut Window, &mut App) -> E + 'static,
        E: IntoElement,
    {
        self.render_annotation(render)
    }

    /// Compatibility alias for [`Self::render_header`].
    pub fn header<F, E>(self, render: F) -> Self
    where
        F: Fn(&DiffFile, &mut Window, &mut App) -> E + 'static,
        E: IntoElement,
    {
        self.render_header(render)
    }

    /// Compatibility alias for [`Self::render_header_prefix`].
    pub fn header_prefix<F, E>(self, render: F) -> Self
    where
        F: Fn(&DiffFile, &mut Window, &mut App) -> E + 'static,
        E: IntoElement,
    {
        self.render_header_prefix(render)
    }

    /// Compatibility alias for [`Self::render_header_title_suffix`].
    pub fn header_title_suffix<F, E>(self, render: F) -> Self
    where
        F: Fn(&DiffFile, &mut Window, &mut App) -> E + 'static,
        E: IntoElement,
    {
        self.render_header_title_suffix(render)
    }

    /// Compatibility alias for [`Self::render_header_suffix`].
    pub fn header_suffix<F, E>(self, render: F) -> Self
    where
        F: Fn(&DiffFile, &mut Window, &mut App) -> E + 'static,
        E: IntoElement,
    {
        self.render_header_suffix(render)
    }

    /// Shows an add button beside the hovered line and at the end of the
    /// selected lines. The handler receives the selected range when the line
    /// is part of it, or that line alone.
    pub fn on_add_annotation<F>(mut self, handler: F) -> Self
    where
        F: Fn(&DiffLineRange, &mut Window, &mut App) + 'static,
    {
        self.on_add_annotation = Some(Rc::new(handler));
        self
    }
    /// Handles a click on a line's code, outside a text-selection drag.
    /// A click that [`Self::on_text_click`] claims does not reach this
    /// handler.
    pub fn on_line_click<F>(mut self, handler: F) -> Self
    where
        F: Fn(&DiffLinePosition, &ClickEvent, &mut Window, &mut App) + 'static,
    {
        self.on_line_click = Some(Rc::new(handler));
        self
    }
    /// Reports the line under the pointer, or `None` when the pointer leaves it.
    /// A right press on a line reports it again, from the frame it lands on.
    pub fn on_line_hover<F>(mut self, handler: F) -> Self
    where
        F: Fn(Option<&DiffLinePosition>, &mut Window, &mut App) + 'static,
    {
        self.on_line_hover = Some(Rc::new(handler));
        self
    }
    /// Reports the character under the pointer and the held modifiers, or
    /// `None` when the pointer is over no source text. Fires as the pointer
    /// moves and, while the diff has focus, when a modifier goes down or up
    /// with the pointer at rest - so a link can light up on the key alone.
    pub fn on_text_hover<F>(mut self, handler: F) -> Self
    where
        F: Fn(Option<&DiffTextPosition>, gpui::Modifiers, &mut Window, &mut App) + 'static,
    {
        self.on_text_hover = Some(Rc::new(handler));
        self
    }
    /// Handles a click on a character of source text, outside a
    /// text-selection drag. The text handler runs first and its return
    /// value decides who wins: true claims the click and
    /// [`Self::on_line_click`] is not called for it; false lets the click
    /// fall through to the line handler. A click that lands on no
    /// character goes to the line handler directly.
    pub fn on_text_click<F>(mut self, handler: F) -> Self
    where
        F: Fn(&DiffTextPosition, &ClickEvent, &mut Window, &mut App) -> bool + 'static,
    {
        self.on_text_click = Some(Rc::new(handler));
        self
    }
    /// The pointer shown over source text, such as a pointing hand while
    /// the hovered span is a link.
    pub fn text_cursor(mut self, cursor: gpui::CursorStyle) -> Self {
        self.text_cursor = Some(cursor);
        self
    }
}
impl Styled for Diff {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

impl RenderOnce for Diff {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let state = self.state.clone();
        state.update(cx, |state, cx| render_diff(self, state, window, cx))
    }
}

fn render_diff(
    props: Diff,
    state: &mut DiffState,
    window: &mut Window,
    cx: &mut Context<DiffState>,
) -> AnyElement {
    state.set_window(window.window_handle().window_id());
    state.ensure_presentation(cx);
    let rem = window.rem_size();
    let font_size = rem * (f32::from(cx.theme().mono_font_size) / 16.);
    let font_family = cx.theme().mono_font_family.clone();
    let digits = state
        .files()
        .iter()
        .map(|file| file.line_number_digits())
        .max()
        .unwrap_or(1);
    // Whole device pixels: the list lays each row out on the pixel grid, so
    // a fractional height would leave unmeasured rows shorter than measured
    // ones and the patch would grow as it scrolls.
    let scale = window.scale_factor();
    let row_height = (font_size * 1.6 * scale).round() / scale;
    // Nested folds keep a lane before the line numbers for the anchor that
    // folds an expanded level again.
    let fold_lane = if props.line_number && state.nested_folds() {
        row_height
    } else {
        px(0.)
    };
    let gutter_width = if props.line_number {
        font_size * 0.7 * digits as f32 + rem + fold_lane
    } else {
        px(0.)
    };
    let mode = state.mode();
    let soft_wrap = props.soft_wrap;
    let marker_lane = !props.gutter_markers.is_empty() && props.gutter_marker_content.is_some();
    let marker_columns = if marker_lane {
        props.gutter_marker_columns
    } else {
        0
    };
    let lane_width = row_height * marker_columns as f32;
    let divider = mode == DiffMode::Split
        && !props.divider_markers.is_empty()
        && props.divider_marker_content.is_some();
    let divider_width = if divider { row_height } else { px(0.) };
    let layout = LayoutKey::new(
        rem,
        font_size,
        font_family.clone(),
        mode,
        props.line_number,
        marker_columns,
        divider,
        soft_wrap,
        props.split_ratio,
    );
    if state.update_layout(layout, row_height) {
        // Wrapped rows take the viewport width instead of their longest line.
        let width = if soft_wrap {
            px(0.)
        } else {
            measure_code_width(
                state.files(),
                font_size,
                &font_family,
                gutter_width,
                lane_width,
                divider_width,
                mode,
                window,
                cx,
            )
        };
        state.set_content_width(width);
    }
    state.sync_annotations(&props.annotations.items);
    let viewport_width = state.viewport().width;
    let (content_width, column_width, modified_width, split_offset) = if mode == DiffMode::Split {
        // The viewport is measured only once the list has painted. Until then
        // the columns split the estimated code width, so the first frame does
        // not draw them collapsed. The divider column between the sides takes
        // its width first; the sides share the rest by the split ratio.
        let basis = if viewport_width > px(0.) {
            viewport_width
        } else {
            state.content_width()
        };
        let available = (basis - divider_width).max(px(0.));
        let original = available * props.split_ratio;
        let modified = available * (1. - props.split_ratio);
        let overflow =
            ((state.content_width() - divider_width) / 2. - original.min(modified)).max(px(0.));
        let offset = (!soft_wrap).then(|| {
            (-state.horizontal_scroll().offset().x)
                .max(px(0.))
                .min(overflow)
        });
        (
            original + modified + divider_width + overflow,
            original,
            modified,
            offset,
        )
    } else {
        let width = state.content_width().max(viewport_width);
        (width, width, width, None)
    };
    let code = Rc::new(CodePresentation {
        files: state.files().to_vec(),
        presentations: state.presentations().to_vec(),
        mode,
        one_side_files: state.one_side_files(),
        content_width,
        column_width,
        modified_width,
        split_offset,
        numbers_right: props.line_number_side == Side::Right,
        pinned: (
            (-state.horizontal_scroll().offset().x).max(px(0.)),
            if viewport_width > px(0.) {
                viewport_width
            } else {
                content_width
            },
        ),
        font_size,
        row_height,
        gutter_width,
        rem,
        expansion_lines: state.expansion_lines(),
        nested_folds: state.nested_folds(),
        fold_lane,
        line_number: props.line_number,
        syntax_highlight: props.syntax_highlight,
        header_visible: props.header_visible,
        hover_highlight: props.hover_highlight,
        hunk_separator: props.hunk_separator,
        change_indicator: props.change_indicator,
        change_background: props.change_background,
        soft_wrap,
        header: props.header,
        annotations: props.annotations.clone(),
        annotation_content: props.annotation_content,
        decorations: props.decorations,
        span_highlights: props.span_highlights,
        gutter_markers: props.gutter_markers,
        gutter_marker_content: props.gutter_marker_content.filter(|_| marker_lane),
        lane_width,
        divider_markers: props.divider_markers,
        divider_marker_content: props.divider_marker_content.filter(|_| divider),
        divider_width,
        on_add_annotation: props.on_add_annotation,
        on_line_click: props.on_line_click,
        on_line_hover: props.on_line_hover,
        on_text_click: props.on_text_click,
        text_cursor: props.text_cursor,
        selection: state.selection().clone(),
        selected_lines: state.selected_lines(),
        selected: state.selected_span(),
        geometry: state.geometry().clone(),
        state: cx.entity(),
    });
    let rows = state.rows().clone();
    let scrollbar = state.list().clone();
    let horizontal = state.horizontal_scroll().clone();
    let scrolled = cx.weak_entity();
    let has_rows = !rows.is_empty();
    let scrollbar_left = (props.scrollbar_side == Side::Left).then(|| {
        let width = Scrollbar::themed_track_width(cx);
        div()
            .id("diff-scrollbar-lane")
            .map(|this| {
                #[cfg(test)]
                let this = this.debug_selector(|| "diff-scrollbar-lane".into());
                this
            })
            .relative()
            .flex_shrink_0()
            .w(width)
            .when(has_rows, |this| {
                this.child(
                    div()
                        .absolute()
                        .inset_0()
                        .child(Scrollbar::vertical(&scrollbar).viewport_from_layout()),
                )
            })
    });
    let label = match state.files() {
        [file] => t!("Diff.Viewer", name = file.path().as_str()).to_string(),
        files => t!("Diff.ViewerFiles", count = files.len()).to_string(),
    };
    let body = div()
        .id("diff-body")
        .map(|this| {
            #[cfg(test)]
            let this = this.debug_selector(|| "diff-body".into());
            this
        })
        .relative()
        .min_h_0()
        .min_w_0()
        .flex_1()
        .child(SelectionLayer::new(
            div()
                .id("diff-horizontal")
                .size_full()
                // Preserve offset tracking and clipping without GPUI's
                // single-axis wheel remapping. The sibling mask owns X input.
                .when(!soft_wrap, |this| this.overflow_x_hidden())
                .track_scroll(&horizontal)
                .child(
                    gpui_base::ScrollBounce::new(
                        "diff-bounce",
                        &scrollbar,
                        list(scrollbar.clone(), move |ix, window, cx| {
                            let row = &rows[ix];
                            div()
                                .id(("diff-file", row.file()))
                                .w_full()
                                .child(render_row(row, code.clone(), window, cx))
                                .into_any_element()
                        })
                        .w(content_width)
                        .h_full(),
                    )
                    .on_scroll(move |_, cx| {
                        scrolled
                            .update(cx, |state, cx| state.report_scroll(false, cx))
                            .ok();
                    }),
                )
                .into_any_element(),
            scrollbar.clone(),
            horizontal.clone(),
            state.selection().clone(),
            state.geometry().clone(),
            props.on_text_hover.clone(),
        ))
        // The list drops every row height in a frame its width changes. Hint
        // them again before the scrollbars below measure the content, or the
        // thumb is sized for the rendered rows alone while a window resizes.
        .child(rehint_row_heights(cx.entity(), window.current_view()))
        .when(has_rows && !soft_wrap, |this| {
            this.child(
                ScrollableMask::new(Axis::Horizontal, &horizontal).id("diff-horizontal-wheel"),
            )
        })
        .when(has_rows && scrollbar_left.is_none(), |this| {
            this.child(
                div()
                    .absolute()
                    .inset_0()
                    .child(Scrollbar::vertical(&scrollbar).viewport_from_layout()),
            )
        })
        .when(has_rows && !soft_wrap, |this| {
            this.child(Scrollbar::horizontal(&horizontal))
        })
        // A line-number drag may finish anywhere, including outside the body.
        .on_mouse_up(
            MouseButton::Left,
            cx.listener(|this, _, _, cx| this.end_line_selection(cx)),
        )
        .on_mouse_up_out(
            MouseButton::Left,
            cx.listener(|this, _, _, cx| this.end_line_selection(cx)),
        )
        // Keyboard scrolls may run past either end until the list lays out
        // again, so the paint reports where they end up.
        .on_action(cx.listener(|this, _: &ScrollUp, window, cx| {
            if !body_focused(this, window, cx) {
                return;
            }
            this.list().scroll_by(-window.rem_size() * 1.5);
            cx.notify();
        }))
        .on_action(cx.listener(|this, _: &ScrollDown, window, cx| {
            if !body_focused(this, window, cx) {
                return;
            }
            this.list().scroll_by(window.rem_size() * 1.5);
            cx.notify();
        }))
        .on_action(cx.listener(|this, _: &ScrollLeft, window, cx| {
            if !body_focused(this, window, cx) {
                return;
            }
            let offset = this.horizontal_scroll().offset();
            this.horizontal_scroll()
                .set_offset(point(offset.x + window.rem_size() * 3., offset.y));
            cx.notify();
        }))
        .on_action(cx.listener(|this, _: &ScrollRight, window, cx| {
            if !body_focused(this, window, cx) {
                return;
            }
            let offset = this.horizontal_scroll().offset();
            this.horizontal_scroll()
                .set_offset(point(offset.x - window.rem_size() * 3., offset.y));
            cx.notify();
        }))
        .on_action(cx.listener(|this, _: &PageUp, window, cx| {
            if !body_focused(this, window, cx) {
                return;
            }
            this.list().scroll_by(-this.viewport().height * 0.9);
            cx.notify();
        }))
        .on_action(cx.listener(|this, _: &PageDown, window, cx| {
            if !body_focused(this, window, cx) {
                return;
            }
            this.list().scroll_by(this.viewport().height * 0.9);
            cx.notify();
        }))
        .on_action(cx.listener(|this, _: &First, window, cx| {
            if !body_focused(this, window, cx) {
                return;
            }
            this.list().scroll_to(ListOffset::default());
            cx.notify();
        }))
        .on_action(cx.listener(|this, _: &Last, window, cx| {
            if !body_focused(this, window, cx) {
                return;
            }
            this.list().scroll_to_end();
            cx.notify();
        }))
        .on_action(cx.listener(|this, _: &ExtendUp, window, cx| {
            if !body_focused(this, window, cx) {
                return;
            }
            this.keyboard_select(-1, true, window, cx)
        }))
        .on_action(cx.listener(|this, _: &ExtendDown, window, cx| {
            if !body_focused(this, window, cx) {
                return;
            }
            this.keyboard_select(1, true, window, cx)
        }))
        .on_action(cx.listener(|this, _: &SelectAll, window, cx| {
            if body_focused(this, window, cx) {
                this.select_all(window, cx);
            }
        }))
        .on_action(cx.listener(|this, _: &Copy, window, cx| {
            if !body_focused(this, window, cx) {
                return;
            }
            let text = this.selected_text(cx);
            if text.is_empty() {
                cx.propagate();
            } else {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
            }
        }))
        .child(
            gpui::canvas(
                {
                    let state = cx.entity();
                    // The view the diff is drawn in. A dock draws its panels as
                    // cached views, which are drawn again from the last frame
                    // unless the view itself is notified.
                    let view = window.current_view();
                    move |bounds, window, cx| {
                        let changed = state.update(cx, |state, cx| {
                            // The estimate shapes the widest candidates only;
                            // grow to fit any wider line once it is painted.
                            let painted = if soft_wrap {
                                px(0.)
                            } else {
                                let painted = state.geometry().borrow().painted_width();
                                code_width(
                                    painted,
                                    gutter_width,
                                    lane_width,
                                    divider_width,
                                    rem,
                                    mode,
                                )
                            };
                            let changed = state.record_paint(bounds.size, painted);
                            state.report_painted_scroll(cx);
                            changed
                        });
                        // A notify while the window draws asks for no frame,
                        // so a diff drawn for the first time would keep the
                        // columns it laid out before the viewport was measured
                        // until something else redraws the window.
                        if changed {
                            window.on_next_frame(move |_, cx| cx.notify(view));
                        }
                    }
                },
                |_, _, _, _| {},
            )
            .absolute()
            .size_full(),
        )
        .test_support()
        .track_focus(&state.focus_handle(cx))
        .key_context("Diff")
        // A key alone changes what the pointer is over: with it held, the
        // word beneath may be a link. Heard only while the diff has focus.
        .when_some(props.on_text_hover, |this, handler| {
            let geometry = state.geometry().clone();
            this.on_modifiers_changed(move |event, window, cx| {
                // The borrow ends before the handler runs: it may repaint,
                // which rebuilds the geometry.
                let hover = geometry
                    .borrow()
                    .text_hover_after(window.mouse_position(), event.modifiers);
                if let Some(hit) = hover {
                    handler(hit.as_ref(), event.modifiers, window, cx);
                }
            })
        })
        .role(gpui::accesskit::Role::Document)
        .aria_label(label);
    v_flex()
        .id(("diff", cx.entity_id()))
        .size_full()
        .min_w_0()
        .min_h_0()
        .bg(cx.theme().background)
        .text_color(cx.theme().foreground)
        .text_sm()
        .border_1()
        .border_color(cx.theme().border)
        .map(|this| match scrollbar_left {
            // The lane is as wide as the track, which draws along its right edge.
            Some(lane) => this.child(
                div()
                    .flex()
                    .flex_row()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .child(lane)
                    .child(body),
            ),
            None => this.child(body),
        })
        .refine_style(&props.style)
        .into_any_element()
}

/// Restores the row height hint once the list has laid out for this frame.
fn rehint_row_heights(state: Entity<DiffState>, view: EntityId) -> impl IntoElement {
    gpui::canvas(
        move |_, window, cx| {
            if state.update(cx, |state, _| state.keep_row_height_hint()) {
                // The list placed its rows without the hint; lay out again.
                window.on_next_frame(move |_, cx| cx.notify(view));
            }
        },
        |_, _, _, _| {},
    )
    .absolute()
    .size_full()
}

fn body_focused(state: &DiffState, window: &Window, cx: &mut Context<DiffState>) -> bool {
    if state.focus_handle(cx).is_focused(window) {
        true
    } else {
        cx.propagate();
        false
    }
}

struct CodePresentation {
    files: Vec<DiffFile>,
    presentations: Vec<Option<Arc<FilePresentation>>>,
    mode: DiffMode,
    one_side_files: bool,
    content_width: Pixels,
    /// The original column in split mode; the whole width in unified mode.
    column_width: Pixels,
    /// The modified column in split mode.
    modified_width: Pixels,
    split_offset: Option<Pixels>,
    /// Single-column rows place the line numbers after the code.
    numbers_right: bool,
    /// How far the code is scrolled sideways, and the viewport width, which
    /// single-column rows with numbers on the right are pinned to.
    pinned: (Pixels, Pixels),
    font_size: Pixels,
    row_height: Pixels,
    gutter_width: Pixels,
    rem: Pixels,
    expansion_lines: usize,
    nested_folds: bool,
    /// Width of the anchor lane in each line-number column; zero without
    /// nested folds.
    fold_lane: Pixels,
    line_number: bool,
    syntax_highlight: bool,
    header_visible: bool,
    hover_highlight: DiffHoverHighlight,
    hunk_separator: DiffHunkSeparator,
    change_indicator: DiffChangeIndicator,
    change_background: bool,
    soft_wrap: bool,
    header: HeaderSlots,
    annotations: Rc<Annotations>,
    annotation_content: Option<AnnotationRenderer>,
    decorations: Rc<Decorations>,
    span_highlights: Rc<SpanHighlights>,
    gutter_markers: Rc<GutterMarkers>,
    /// Set only while the marker lane is shown.
    gutter_marker_content: Option<MarkerRenderer>,
    lane_width: Pixels,
    divider_markers: Rc<GutterMarkers>,
    /// Set only while the split divider column is shown.
    divider_marker_content: Option<MarkerRenderer>,
    divider_width: Pixels,
    on_add_annotation: Option<RangeHandler>,
    on_line_click: Option<ClickHandler>,
    on_line_hover: Option<HoverHandler>,
    on_text_click: Option<TextClickHandler>,
    text_cursor: Option<gpui::CursorStyle>,
    selection: gpui_base::TextSelectionHandle,
    selected_lines: Option<DiffLineRange>,
    selected: Option<SelectedLines>,
    geometry: Rc<std::cell::RefCell<selection::SelectionGeometry>>,
    state: Entity<DiffState>,
}

impl CodePresentation {
    fn position(&self, file: usize, side: DiffSide, ix: usize) -> DiffLinePosition {
        let document = &self.files[file];
        DiffLinePosition::new(
            document.path().clone(),
            side,
            document.line_number(side, ix),
        )
    }

    /// Whether the rows of `file` place their line numbers after the code.
    fn numbers_right(&self, file: usize) -> bool {
        self.numbers_right
            && (self.mode != DiffMode::Split || self.single_column_side(file).is_some())
    }

    /// The side shown in the file's only column, or `None` for split columns.
    fn single_column_side(&self, file: usize) -> Option<DiffSide> {
        self.files[file].single_column_side(self.one_side_files)
    }

    fn is_selected(&self, file: usize, side: DiffSide, ix: usize) -> bool {
        self.selected
            .as_ref()
            .is_some_and(|selected| selected.contains(&self.files, file, side, ix))
    }
}

/// Total row width for code of `width` in the current mode.
fn code_width(
    width: Pixels,
    gutter_width: Pixels,
    lane_width: Pixels,
    divider_width: Pixels,
    rem: Pixels,
    mode: DiffMode,
) -> Pixels {
    if mode == DiffMode::Split {
        (width + gutter_width + lane_width + rem * 2.) * 2. + divider_width
    } else {
        width + gutter_width * 2. + lane_width + rem * 2.
    }
}

/// Estimates content width from the lines widest in display cells, then
/// shapes those candidates with the code font for resolved geometry.
#[allow(clippy::too_many_arguments)]
fn measure_code_width(
    files: &[DiffFile],
    font_size: Pixels,
    family: &SharedString,
    gutter_width: Pixels,
    lane_width: Pixels,
    divider_width: Pixels,
    mode: DiffMode,
    window: &mut Window,
    cx: &App,
) -> Pixels {
    // Glyph widths vary within a font, so shape several candidates rather
    // than trusting the single widest by cell count.
    const CANDIDATES: usize = 8;
    let mut candidates: Vec<(usize, &SharedString)> = Vec::with_capacity(CANDIDATES + 1);
    for file in files {
        for side in [DiffSide::Original, DiffSide::Modified] {
            for line in file.lines(side) {
                let cells = unicode_width::UnicodeWidthStr::width(line.display().as_str());
                if candidates.len() == CANDIDATES
                    && candidates
                        .last()
                        .is_some_and(|(widest, _)| *widest >= cells)
                {
                    continue;
                }
                let ix = candidates.partition_point(|(widest, _)| *widest >= cells);
                candidates.insert(ix, (cells, line.display()));
                candidates.truncate(CANDIDATES);
            }
        }
    }
    let font = gpui::Font {
        family: family.clone(),
        ..Default::default()
    };
    let width = candidates
        .into_iter()
        .map(|(_, text)| {
            window
                .text_system()
                .shape_line(
                    text.clone(),
                    font_size,
                    &[TextRun {
                        len: text.len(),
                        font: font.clone(),
                        color: cx.theme().foreground,
                        background_color: None,
                        underline: None,
                        strikethrough: None,
                    }],
                    None,
                )
                .width
        })
        .fold(px(0.), Pixels::max);
    code_width(
        width,
        gutter_width,
        lane_width,
        divider_width,
        window.rem_size(),
        mode,
    )
}

fn render_row(
    row: &DisplayRow,
    code: Rc<CodePresentation>,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    match row {
        DisplayRow::File(file) => render_file_header(*file, &code, window, cx),
        DisplayRow::Notice(file) => match code.files[*file].empty_side(code.one_side_files) {
            Some(side) => render_empty_line(*file, side, &code, cx),
            None => render_notice(&code.files[*file], cx),
        },
        DisplayRow::Hunk { file, hunk } => render_hunk_separator(*file, *hunk, &code, cx),
        DisplayRow::Fold { file, pairs } if code.nested_folds => {
            render_wave_fold(*file, pairs.clone(), &code, cx)
        }
        DisplayRow::Fold { file, pairs } => render_fold(*file, pairs.clone(), &code, cx),
        DisplayRow::Conflict {
            file,
            conflict,
            part,
        } => render_conflict(*file, *conflict, *part, &code, cx),
        DisplayRow::Code {
            file,
            original,
            modified,
            changed,
        } => {
            if code.mode == DiffMode::Split && code.single_column_side(*file).is_none() {
                h_flex()
                    .items_stretch()
                    .w_full()
                    .when_some(code.split_offset, |this, offset| {
                        this.relative().left(offset)
                    })
                    .child(render_cell(
                        *file,
                        DiffSide::Original,
                        *original,
                        *modified,
                        *changed,
                        code.clone(),
                        window,
                        cx,
                    ))
                    .children(render_divider(
                        *file, *original, *modified, &code, window, cx,
                    ))
                    .child(render_cell(
                        *file,
                        DiffSide::Modified,
                        *modified,
                        *original,
                        *changed,
                        code,
                        window,
                        cx,
                    ))
                    .into_any_element()
            } else {
                let (side, ix) = match (original, modified) {
                    (_, Some(modified)) => (DiffSide::Modified, *modified),
                    (Some(original), None) => (DiffSide::Original, *original),
                    (None, None) => unreachable!("a code row shows at least one side"),
                };
                render_unified_cell(
                    *file,
                    side,
                    ix,
                    (*original, *modified),
                    *changed,
                    code,
                    window,
                    cx,
                )
            }
        }
    }
}

fn render_hunk_separator(
    file: usize,
    hunk: usize,
    code: &CodePresentation,
    cx: &App,
) -> AnyElement {
    let hunks = code.files[file].hunks();
    let row = h_flex()
        .w_full()
        .px_3()
        .bg(cx.theme().muted.opacity(0.35))
        .text_xs()
        .text_color(cx.theme().muted_foreground);
    match code.hunk_separator {
        DiffHunkSeparator::Metadata => row
            .h_6()
            .child(hunks[hunk].label().clone())
            .into_any_element(),
        DiffHunkSeparator::LineInfo => {
            let hidden = hunks[hunk].hidden_lines_before(hunk.checked_sub(1).map(|ix| &hunks[ix]));
            if hidden == 0 {
                return div().into_any_element();
            }
            row.h_6()
                .child(t!("Diff.HiddenLines", count = hidden).to_string())
                .into_any_element()
        }
        DiffHunkSeparator::Simple => row.h_1().into_any_element(),
    }
}

fn render_fold(
    file: usize,
    pairs: std::ops::Range<usize>,
    code: &CodePresentation,
    cx: &App,
) -> AnyElement {
    let document = &code.files[file];
    // A fold bordering the hunk start has no source above it, and one
    // bordering the hunk end has none below; offer only the meaningful sides.
    let hunk = document
        .hunks()
        .iter()
        .find(|hunk| hunk.pairs().contains(&pairs.start))
        .map_or(0..document.pairs().len(), |hunk| hunk.pairs());
    let lines = code.expansion_lines;
    let partial = pairs.len() > lines;
    let expand = |id: (&'static str, usize), expansion: FoldExpansion| {
        let state = code.state.clone();
        let pairs = pairs.clone();
        Button::new(id)
            .ghost()
            .xsmall()
            .w_auto()
            .text_color(cx.theme().muted_foreground)
            .on_click(move |_, _, cx| {
                state.update(cx, |state, cx| {
                    state.expand_fold(file, pairs.clone(), expansion, cx)
                })
            })
    };
    h_flex()
        .w_full()
        .h_6()
        .px_2()
        .gap_1()
        .bg(cx.theme().muted.opacity(0.35))
        .when(partial && pairs.start > hunk.start, |this| {
            this.child(
                expand(("expand-down", pairs.start), FoldExpansion::Down)
                    .icon(IconName::ArrowDown)
                    .accessibility_label(t!("Diff.ExpandBelow", count = lines).to_string()),
            )
        })
        .when(partial && pairs.end < hunk.end, |this| {
            this.child(
                expand(("expand-up", pairs.start), FoldExpansion::Up)
                    .icon(IconName::ArrowUp)
                    .accessibility_label(t!("Diff.ExpandAbove", count = lines).to_string()),
            )
        })
        .child(
            expand(("expand", pairs.start), FoldExpansion::All)
                .icon(if partial {
                    IconName::ChevronsUpDown
                } else {
                    IconName::ChevronDown
                })
                .label(t!("Diff.UnchangedLines", count = pairs.len()).to_string())
                .accessibility_label(t!("Diff.ExpandLines", count = pairs.len()).to_string()),
        )
        .into_any_element()
}

/// A nested fold: a wavy line across the row, with no line number or text.
/// A click in a column reveals one level; in split mode the divider between
/// the columns carries the line but takes no pointer input.
fn render_wave_fold(
    file: usize,
    pairs: std::ops::Range<usize>,
    code: &CodePresentation,
    cx: &App,
) -> AnyElement {
    let fold = (file, pairs.start);
    let color = if code.state.read(cx).hovered_fold() == Some(fold) {
        cx.theme().muted_foreground
    } else {
        cx.theme().border
    };
    let column = |id: &'static str, width: Option<Pixels>, side: Option<DiffSide>| {
        let hover = code.state.clone();
        let click = code.state.clone();
        let pairs = pairs.clone();
        let preview_pairs = pairs.clone();
        div()
            .id((id, pairs.start))
            .test_support()
            .map(|this| {
                #[cfg(test)]
                let this = this.debug_selector(move || format!("{id}-{}", fold.1));
                this
            })
            .h(code.row_height)
            .flex_shrink_0()
            .map(|this| match width {
                Some(width) => this.w(width),
                None => this.w_full().min_w(code.content_width),
            })
            .cursor_pointer()
            .role(gpui::accesskit::Role::Button)
            .aria_label(t!("Diff.ExpandUnchangedLines").to_string())
            .on_hover(move |hovered, _, cx| {
                hover.update(cx, |state, cx| state.hover_fold(fold, *hovered, cx))
            })
            .on_click(move |_, _, cx| {
                click.update(cx, |state, cx| {
                    state.expand_fold(file, pairs.clone(), FoldExpansion::All, cx)
                })
            })
            .child(
                // The hidden lines show after a pause; the column itself
                // tracks the hover that highlights the whole row.
                div()
                    .id(("fold-preview", fold.1))
                    .size_full()
                    .managed_tooltip(fold_preview(file, preview_pairs, side, code))
                    .child(wave(color)),
            )
    };
    if code.mode == DiffMode::Split && code.single_column_side(file).is_none() {
        h_flex()
            .w_full()
            .when_some(code.split_offset, |this, offset| {
                this.relative().left(offset)
            })
            .child(column(
                "fold-old",
                Some(code.column_width),
                Some(DiffSide::Original),
            ))
            .when(code.divider_marker_content.is_some(), |this| {
                this.child(
                    div()
                        .map(|this| {
                            #[cfg(test)]
                            let this =
                                this.debug_selector(move || format!("fold-divider-{}", fold.1));
                            this
                        })
                        .h(code.row_height)
                        .w(code.divider_width)
                        .flex_shrink_0()
                        .child(wave(color)),
                )
            })
            .child(column(
                "fold-new",
                Some(code.modified_width),
                Some(DiffSide::Modified),
            ))
            .into_any_element()
    } else {
        let side = code.single_column_side(file);
        column("fold", None, side).into_any_element()
    }
}

/// Builds the preview of the lines a nested fold hides: line numbers and
/// text of `side`, or of both sides in a unified column.
fn fold_preview(
    file: usize,
    pairs: std::ops::Range<usize>,
    side: Option<DiffSide>,
    code: &CodePresentation,
) -> impl Fn(&mut Window, &mut App) -> gpui::AnyView + 'static {
    let document = code.files[file].clone();
    let font_size = code.font_size;
    let row_height = code.row_height;
    move |window, cx| {
        // Only as many lines as fit in half the window are drawn.
        let max_height = window.viewport_size().height / 2.;
        let count = ((max_height / row_height).ceil() as usize).max(1);
        let sides: &[DiffSide] = match side {
            Some(DiffSide::Original) => &[DiffSide::Original],
            Some(DiffSide::Modified) => &[DiffSide::Modified],
            None => &[DiffSide::Original, DiffSide::Modified],
        };
        let text_side = side.unwrap_or(DiffSide::Modified);
        let index = |pair: &document::LinePair, side: DiffSide| match side {
            DiffSide::Original => pair.original(),
            DiffSide::Modified => pair.modified(),
        };
        let lines = document.pairs()[pairs.clone()]
            .iter()
            .take(count)
            .map(|pair| {
                let numbers = sides
                    .iter()
                    .map(|side| {
                        index(pair, *side).map(|ix| {
                            SharedString::from(document.line_number(*side, ix).to_string())
                        })
                    })
                    .collect::<Vec<_>>();
                let text = index(pair, text_side)
                    .map(|ix| document.lines(text_side)[ix].display().clone());
                let line = index(pair, text_side).map(|ix| document.line_number(text_side, ix));
                (numbers, text, line)
            })
            .collect::<Vec<_>>();
        let font_family = cx.theme().mono_font_family.clone();
        let columns = sides.len();
        Tooltip::element(move |_, cx| {
            let muted = cx.theme().muted_foreground;
            // One column per side's numbers, right-aligned to the widest,
            // then the text, so every line starts at the same place.
            h_flex()
                .items_start()
                .gap_3()
                .max_h(max_height)
                .overflow_hidden()
                .font_family(font_family.clone())
                .text_size(font_size)
                .line_height(row_height)
                .whitespace_nowrap()
                .children((0..columns).map(|column| {
                    v_flex()
                        .flex_shrink_0()
                        .items_end()
                        .text_color(muted)
                        .children(lines.iter().map(|(numbers, _, _)| {
                            div()
                                .h(row_height)
                                .flex_shrink_0()
                                .children(numbers[column].clone())
                        }))
                }))
                .child(v_flex().children(lines.iter().map(|(_, text, line)| {
                    #[cfg(not(test))]
                    let _ = line;
                    div()
                        .map(|this| {
                            #[cfg(test)]
                            let this = {
                                let line = *line;
                                this.debug_selector(move || {
                                    format!("fold-preview-line-{}", line.unwrap_or_default())
                                })
                            };
                            this
                        })
                        .h(row_height)
                        .flex_shrink_0()
                        .children(text.clone())
                })))
        })
        .build(window, cx)
    }
}

/// A wavy line through the middle of its parent, its phase fixed to the
/// window so lines in neighboring elements of the same row join. Each half
/// wave is a quadratic curve; the curves meet the middle with equal slopes,
/// so the line reads as one smooth wave.
fn wave(color: Hsla) -> impl IntoElement {
    gpui::canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            // In proportion to the row, as IDEA draws it.
            let height = f32::from(bounds.size.height);
            let half = (height * 0.375).max(3.);
            let amplitude = (height * 0.12).max(1.5);
            let middle = bounds.center().y;
            let left = f32::from(bounds.left());
            let right = f32::from(bounds.right());
            let mut ix = (left / half).floor() as i64;
            let mut builder = gpui::PathBuilder::stroke(px(1.));
            builder.move_to(point(px(ix as f32 * half), middle));
            while (ix as f32) * half < right {
                let x = ix as f32 * half;
                // Twice the amplitude puts the curve's peak at the amplitude.
                let peak = if ix.rem_euclid(2) == 0 { -2. } else { 2. } * amplitude;
                builder.curve_to(
                    point(px(x + half), middle),
                    point(px(x + half / 2.), middle + px(peak)),
                );
                ix += 1;
            }
            window.with_content_mask(Some(gpui::ContentMask { bounds }), |window| {
                if let Ok(path) = builder.build() {
                    window.paint_path(path, color);
                }
            });
        },
    )
    .size_full()
}

/// The heading of one part of a conflict, with the resolution commands on
/// the current part; a resolved conflict shows its choice and Undo instead.
fn render_conflict(
    file: usize,
    ix: usize,
    part: ConflictPart,
    code: &CodePresentation,
    cx: &App,
) -> AnyElement {
    let document = &code.files[file];
    let conflict = &document.conflicts()[ix];
    let resolution = code.state.read(cx).conflict_resolution(document.path(), ix);
    let choose = |id: &'static str, label: String, resolution: Option<DiffConflictResolution>| {
        let state = code.state.clone();
        Button::new((id, ix))
            .ghost()
            .xsmall()
            .w_auto()
            .label(label)
            .on_click(move |_, _, cx| {
                state.update(cx, |state, cx| {
                    state.choose_conflict(file, ix, resolution, cx)
                })
            })
    };
    let row = h_flex()
        .w_full()
        .h_6()
        .px_3()
        .gap_2()
        .text_xs()
        .text_color(cx.theme().muted_foreground)
        .bg(conflict_tint(Some(part), cx).opacity(0.25));
    if let Some(resolution) = resolution {
        let label = match resolution {
            DiffConflictResolution::Current => t!("Diff.AcceptedCurrent"),
            DiffConflictResolution::Incoming => t!("Diff.AcceptedIncoming"),
            _ => t!("Diff.AcceptedBoth"),
        };
        return row
            .bg(cx.theme().muted.opacity(0.35))
            .child(label.to_string())
            .child(choose(
                "undo-resolution",
                t!("Diff.UndoResolution").to_string(),
                None,
            ))
            .into_any_element();
    }
    let title = match part {
        ConflictPart::Current => t!("Diff.CurrentChange"),
        ConflictPart::Base => t!("Diff.BaseChange"),
        ConflictPart::Incoming => t!("Diff.IncomingChange"),
    };
    let label = conflict.label(part).clone();
    row.child(div().font_medium().child(title.to_string()))
        .when(!label.is_empty(), |this| this.child(label))
        .when(part == ConflictPart::Current, |this| {
            this.child(div().flex_1())
                .child(choose(
                    "accept-current",
                    t!("Diff.AcceptCurrent").to_string(),
                    Some(DiffConflictResolution::Current),
                ))
                .child(choose(
                    "accept-incoming",
                    t!("Diff.AcceptIncoming").to_string(),
                    Some(DiffConflictResolution::Incoming),
                ))
                .child(choose(
                    "accept-both",
                    t!("Diff.AcceptBoth").to_string(),
                    Some(DiffConflictResolution::Both),
                ))
        })
        .into_any_element()
}

/// The color that marks lines of a conflict part.
/// The opacity of a changed line's background over its change color; a
/// marked document line uses it over its mark's color.
pub const CHANGE_BACKGROUND_OPACITY: f32 = 0.12;

/// The lines a marked document draws along line `ix`; see [`mark_edges`].
fn gap_lines(
    document: &DiffFile,
    side: DiffSide,
    ix: usize,
    code: &CodePresentation,
) -> impl Iterator<Item = AnyElement> {
    let thickness = (code.row_height / 16.).max(px(1.)).round();
    mark_edges(document, side, ix).into_iter().map(move |edge| {
        let line = div().absolute().left_0().right_0();
        let line = if edge.dashed {
            let line = line.border_color(edge.color).border_dashed();
            if edge.top {
                line.border_t(thickness)
            } else {
                line.border_b(thickness)
            }
        } else {
            line.h(thickness).bg(edge.color)
        };
        if edge.top {
            line.top_0()
        } else {
            line.bottom_0()
        }
        .into_any_element()
    })
}

/// A line a marked document draws along the top or bottom of a line.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct MarkEdge {
    pub(crate) color: Hsla,
    pub(crate) top: bool,
    pub(crate) dashed: bool,
}

/// The lines a marked document draws along line `ix`: the lines of empty
/// marks at the boundary above it and, after the last line, below it, and an
/// outlined mark's edges along its first and last lines.
pub(crate) fn mark_edges(document: &DiffFile, side: DiffSide, ix: usize) -> Vec<MarkEdge> {
    if side != DiffSide::Modified {
        return Vec::new();
    }
    let marks = document.marks();
    let last = ix + 1 == document.lines_count(side);
    let mut edges = Vec::new();
    let mut push = |line: Option<(Hsla, bool)>, top: bool| {
        if let Some((color, dashed)) = line {
            edges.push(MarkEdge { color, top, dashed });
        }
    };
    push(marks.gap_at(ix), true);
    push(marks.gap_at(ix + 1).filter(|_| last), false);
    if let Some(mark) = marks.mark(ix).filter(|mark| mark.is_outline())
        && let Some(color) = mark.color()
    {
        push((mark.lines().start == ix).then_some((color, true)), true);
        push((mark.lines().end == ix + 1).then_some((color, true)), false);
    }
    edges
}

/// The background of a marked document's line `ix`: its mark's color, unless
/// the mark is outlined.
pub(crate) fn mark_fill(document: &DiffFile, side: DiffSide, ix: usize) -> Option<Hsla> {
    document
        .marks()
        .mark(ix)
        .filter(|mark| side == DiffSide::Modified && !mark.is_outline())
        .and_then(|mark| mark.color())
}

fn conflict_tint(part: Option<ConflictPart>, cx: &App) -> Hsla {
    match part {
        Some(ConflictPart::Current) => cx.theme().success,
        Some(ConflictPart::Incoming) => cx.theme().info,
        _ => cx.theme().muted_foreground,
    }
}

fn render_file_header(
    file: usize,
    code: &CodePresentation,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    if !code.header_visible {
        return div()
            .children(file_annotations(file, code, window, cx))
            .into_any_element();
    }
    let document = &code.files[file];
    let foreground = cx.theme().muted_foreground;
    let border = cx.theme().border;
    let collapsed = code.state.read(cx).is_file_collapsed(document.path());
    let content = if let Some(render) = &code.header.content {
        render(document, window, cx)
    } else {
        let name: SharedString = match (document.original_path(), document.modified_path()) {
            (Some(old), Some(new)) if old != new => format!("{old} → {new}").into(),
            _ => document.path().clone(),
        };
        let slot = |render: &Option<FileRenderer>, window: &mut Window, cx: &mut App| {
            render.as_ref().map(|render| render(document, window, cx))
        };
        let prefix = slot(&code.header.prefix, window, cx);
        let title_suffix = slot(&code.header.title_suffix, window, cx);
        let suffix = slot(&code.header.suffix, window, cx);
        let status = match document.status() {
            DiffFileStatus::Added => Some(t!("Diff.AddedFile")),
            DiffFileStatus::Deleted => Some(t!("Diff.DeletedFile")),
            DiffFileStatus::Renamed => Some(t!("Diff.RenamedFile")),
            DiffFileStatus::Copied => Some(t!("Diff.CopiedFile")),
            DiffFileStatus::Conflicted => Some(t!("Diff.ConflictedFile")),
            _ => None,
        };
        let statistics = !document.is_single_column();
        h_flex()
            .w_full()
            .min_w_0()
            .gap_2()
            .children(prefix)
            .child(
                h_flex()
                    .min_w_0()
                    .flex_1()
                    .gap_2()
                    .child(div().min_w_0().truncate().font_medium().child(name))
                    .when_some(title_suffix, |this, suffix| {
                        this.child(div().flex_shrink_0().child(suffix))
                    }),
            )
            .when(statistics, |this| {
                this.child(div().text_xs().text_color(foreground).child(format!(
                    "+{} −{}",
                    document.additions(),
                    document.deletions()
                )))
            })
            .when_some(status, |this, status| {
                this.child(
                    div()
                        .text_xs()
                        .text_color(foreground)
                        .child(status.to_string()),
                )
            })
            .children(suffix)
            .into_any_element()
    };
    let state = code.state.clone();
    let name = document.path().clone();
    // The row lives inside the horizontally scrolled strip, but the header
    // and the file's annotations must never leave the viewport: they take
    // the viewport's width and cancel the strip's offset. Before the first
    // paint the viewport is unknown; the row's own width stands in.
    let scrolled = code.state.read(cx);
    let pin = -scrolled.horizontal_scroll().offset().x;
    let viewport = scrolled.viewport().width;
    v_flex()
        .id("file-header")
        .test_support()
        .map(|this| {
            if viewport > px(0.) {
                this.w(viewport).ml(pin)
            } else {
                this.w_full()
            }
        })
        .when(file > 0, |this| this.border_t_1())
        .border_b_1()
        .border_color(border)
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .pl_1()
                .pr_3()
                .py_1()
                .gap_1()
                .child(
                    Button::new("collapse-file")
                        .ghost()
                        .xsmall()
                        .icon(if collapsed {
                            IconName::ChevronRight
                        } else {
                            IconName::ChevronDown
                        })
                        .accessibility_label(
                            if collapsed {
                                t!("Diff.ExpandFile", name = name.as_str())
                            } else {
                                t!("Diff.CollapseFile", name = name.as_str())
                            }
                            .to_string(),
                        )
                        .on_click(move |_, _, cx| {
                            state.update(cx, |state, cx| state.toggle_file_collapsed(file, cx))
                        }),
                )
                .child(div().flex_1().min_w_0().child(content)),
        )
        .children(file_annotations(file, code, window, cx))
        .into_any_element()
}

fn file_annotations(
    file: usize,
    code: &CodePresentation,
    window: &mut Window,
    cx: &mut App,
) -> Vec<AnyElement> {
    let path = code.files[file].path();
    let ixs = code
        .annotations
        .files
        .get(path)
        .cloned()
        .unwrap_or_default();
    // No placement: file cards already sit inside the pinned header bar,
    // which takes the viewport's width and cancels the offset itself.
    annotation_elements(&ixs, code, None, window, cx)
}

/// An empty added or deleted file shown on its one side: a single empty
/// line, numbered 1 and marked as added or removed, in place of a notice.
fn render_empty_line(file: usize, side: DiffSide, code: &CodePresentation, cx: &App) -> AnyElement {
    let status = if side == DiffSide::Original {
        cx.theme().danger
    } else {
        cx.theme().success
    };
    let indicator =
        match code.change_indicator {
            DiffChangeIndicator::Signs => div().w_4().flex_shrink_0().text_color(status).child(
                if side == DiffSide::Original {
                    "−"
                } else {
                    "+"
                },
            ),
            DiffChangeIndicator::Bars => div()
                .w_4()
                .h_full()
                .flex_shrink_0()
                .child(div().w(px(3.)).h_full().bg(status)),
            DiffChangeIndicator::None => div().w_2().flex_shrink_0(),
        };
    let label = if side == DiffSide::Original {
        "old"
    } else {
        "new"
    };
    h_flex()
        .id(("empty-line", file))
        .w_full()
        .h(code.row_height)
        .px_2()
        .whitespace_nowrap()
        .font_family(cx.theme().mono_font_family.clone())
        .text_size(code.font_size)
        .line_height(code.row_height)
        .when(code.change_background, |this| {
            this.bg(status.opacity(CHANGE_BACKGROUND_OPACITY))
        })
        .when(code.line_number, |this| {
            this.child(
                div().flex_shrink_0().w(code.gutter_width).pr_1().child(
                    div()
                        .w_full()
                        .h(code.row_height)
                        .px_1()
                        .flex()
                        .items_center()
                        .justify_end()
                        .text_color(cx.theme().muted_foreground)
                        .child("1"),
                ),
            )
        })
        .when(code.gutter_marker_content.is_some(), |this| {
            this.child(div().flex_shrink_0().size(code.row_height))
        })
        .child(indicator)
        .child(
            div()
                .id("source")
                .test_support()
                .role(gpui::accesskit::Role::Label)
                .aria_label("")
                .aria_description(
                    t!(
                        if side == DiffSide::Original {
                            "Diff.RemovedLine"
                        } else {
                            "Diff.AddedLine"
                        },
                        side = side_label(side),
                        line = 1
                    )
                    .to_string(),
                ),
        )
        .map(|this| {
            #[cfg(test)]
            let this = this.debug_selector(move || format!("empty-line-{label}"));
            #[cfg(not(test))]
            let _ = label;
            this
        })
        .into_any_element()
}

/// Summarizes a file without source rows: binary, metadata-only or empty.
fn render_notice(file: &DiffFile, cx: &App) -> AnyElement {
    let message = if !file.has_changes() {
        t!("Diff.NoChanges")
    } else if file.is_binary() {
        t!("Diff.BinaryChanges")
    } else if !file.extended_headers().is_empty() {
        t!("Diff.NoTextChanges")
    } else {
        t!("Diff.EmptyFile")
    };
    v_flex()
        .w_full()
        .px_3()
        .py_2()
        .gap_1()
        .text_xs()
        .text_color(cx.theme().muted_foreground)
        .children(
            file.extended_headers()
                .iter()
                .cloned()
                .map(|line| div().child(line)),
        )
        .child(div().text_sm().child(message.to_string()))
        .into_any_element()
}

fn render_gutter(
    file: usize,
    side: DiffSide,
    ix: Option<usize>,
    code: &CodePresentation,
    cx: &App,
) -> AnyElement {
    let hover = matches!(
        code.hover_highlight,
        DiffHoverHighlight::LineNumber | DiffHoverHighlight::Both
    );
    // Nested fold anchors: the anchor of an expanded level shows on its first
    // row while the pointer is over the column's line numbers; a unified
    // row's two number columns count as one, with the anchor on the right.
    let anchors = code.fold_lane > px(0.);
    let unified = code.mode == DiffMode::Unified || code.single_column_side(file).is_some();
    let anchor_side = if unified { DiffSide::Modified } else { side };
    let anchor = ix
        .filter(|_| anchors && side == anchor_side)
        .and_then(|ix| code.state.read(cx).fold_anchor(file, side, ix))
        .filter(|_| {
            code.state
                .read(cx)
                .hovered_gutter()
                .is_some_and(|(hovered, hovered_side, _)| {
                    hovered == file && (unified || hovered_side == side)
                })
        });
    let gutter = (file, side, ix.unwrap_or(usize::MAX));
    let hovered = code.state.clone();
    h_flex()
        .id(if side == DiffSide::Original {
            "old-gutter"
        } else {
            "new-gutter"
        })
        .flex_shrink_0()
        .w(code.gutter_width)
        .pr_1()
        .when(hover, |this| {
            this.hover(|this| this.bg(cx.theme().list_hover))
        })
        .when(anchors, |this| {
            this.on_hover(move |entered, _, cx| {
                hovered.update(cx, |state, cx| state.hover_gutter(gutter, *entered, cx))
            })
            .child(
                div()
                    .flex_shrink_0()
                    .size(code.fold_lane)
                    .when_some(anchor, |this, level| {
                        let state = code.state.clone();
                        let start = level.start;
                        this.child(
                            Button::new(("fold-anchor", start))
                                .ghost()
                                .xsmall()
                                .size(code.fold_lane)
                                .icon(IconName::ChevronDown)
                                .text_color(cx.theme().muted_foreground)
                                .accessibility_label(t!("Diff.CollapseUnchangedLines").to_string())
                                .map(|this| {
                                    #[cfg(test)]
                                    let this =
                                        this.debug_selector(move || format!("fold-anchor-{start}"));
                                    this
                                })
                                // Keep the press from starting a line selection.
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(move |_, _, cx| {
                                    state.update(cx, |state, cx| {
                                        state.collapse_fold(file, level.clone(), cx)
                                    })
                                }),
                        )
                    }),
            )
        })
        .when_some(ix, |this, ix| {
            let position = code.position(file, side, ix);
            let down = code.state.clone();
            let moved = code.state.clone();
            let dragged = position.clone();
            // A plain hit target: line numbers need no button chrome or state.
            this.child(
                div()
                    .id(("line", ix))
                    .test_support()
                    .map(|this| {
                        #[cfg(test)]
                        let this = this.debug_selector({
                            let side = if side == DiffSide::Original {
                                "old"
                            } else {
                                "new"
                            };
                            let line = position.line();
                            move || format!("gutter-{side}-{line}")
                        });
                        this
                    })
                    .flex_1()
                    .min_w_0()
                    .h(code.row_height)
                    .px_1()
                    .flex()
                    .items_center()
                    .justify_end()
                    .text_size(code.font_size)
                    .text_color(cx.theme().muted_foreground)
                    .hover(|this| this.text_color(cx.theme().foreground))
                    .role(gpui::accesskit::Role::Button)
                    .aria_label(
                        t!(
                            "Diff.SelectLine",
                            side = side_label(side),
                            line = position.line()
                        )
                        .to_string(),
                    )
                    .child(position.line().to_string())
                    .on_mouse_down(MouseButton::Left, move |event, window, cx| {
                        down.update(cx, |state, cx| {
                            state.begin_line_selection(
                                position.clone(),
                                event.modifiers.shift,
                                window,
                                cx,
                            )
                        })
                    })
                    .on_mouse_move(move |event, _, cx| {
                        if event.pressed_button == Some(MouseButton::Left) {
                            // The row below also extends a drag; over a line number the
                            // number's own side wins.
                            cx.stop_propagation();
                            moved.update(cx, |state, cx| {
                                state.drag_line_selection(dragged.clone(), cx)
                            })
                        }
                    }),
            )
        })
        .into_any_element()
}

fn side_label(side: DiffSide) -> std::borrow::Cow<'static, str> {
    if side == DiffSide::Original {
        t!("Diff.Original")
    } else {
        t!("Diff.Modified")
    }
}

/// The column between the two sides of a split row, holding the divider
/// marker of either side's line; `None` while the column is not shown.
fn render_divider(
    file: usize,
    original: Option<usize>,
    modified: Option<usize>,
    code: &Rc<CodePresentation>,
    window: &mut Window,
    cx: &mut App,
) -> Option<AnyElement> {
    let render = code.divider_marker_content.clone()?;
    let marker = [
        (DiffSide::Original, original),
        (DiffSide::Modified, modified),
    ]
    .into_iter()
    .filter_map(|(side, ix)| ix.map(|ix| code.position(file, side, ix)))
    .find_map(|position| code.divider_markers.at(&position).cloned());
    Some(
        div()
            .id(("divider", original.or(modified).unwrap_or_default()))
            .w(code.divider_width)
            .flex_shrink_0()
            .border_l_1()
            .border_r_1()
            .border_color(cx.theme().border)
            // Keep presses on a marker from starting a text or line selection.
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .size(code.divider_width)
                    .flex()
                    .items_center()
                    .justify_center()
                    .when_some(marker, |this, marker| {
                        this.child(render(&marker, window, cx))
                    }),
            )
            .into_any_element(),
    )
}

#[allow(clippy::too_many_arguments)]
fn render_cell(
    file: usize,
    side: DiffSide,
    ix: Option<usize>,
    other_ix: Option<usize>,
    changed: bool,
    code: Rc<CodePresentation>,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    // Each column clips what does not fit, line numbers included, as each
    // side's editor does in IDEA; otherwise a column narrower than its line
    // numbers drew them over the divider and the other column.
    let cell = v_flex()
        .w(if side == DiffSide::Original {
            code.column_width
        } else {
            code.modified_width
        })
        .min_w_0()
        .flex_shrink_0()
        .overflow_hidden()
        .when(
            side == DiffSide::Original && code.divider_marker_content.is_none(),
            |this| this.border_r_1().border_color(cx.theme().border),
        )
        .when(ix.is_none(), |this| {
            this.bg(cx.theme().muted.opacity(0.3))
                .child(div().h(code.row_height))
        });
    let Some(ix) = ix else {
        return cell.into_any_element();
    };
    cell.id((
        if side == DiffSide::Original {
            "old"
        } else {
            "new"
        },
        ix,
    ))
    .child(code_line(
        file,
        side,
        ix,
        changed,
        code.clone(),
        [Some((side, Some(ix))), None],
        window,
        cx,
    ))
    .children(line_extras(
        file, side, ix, other_ix, changed, &code, window, cx,
    ))
    .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_unified_cell(
    file: usize,
    side: DiffSide,
    ix: usize,
    pair: (Option<usize>, Option<usize>),
    changed: bool,
    code: Rc<CodePresentation>,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let (original, modified) = pair;
    let single_column = code.single_column_side(file);
    let counterpart = code.files[file].lines(side)[ix].counterpart();
    let other_ix = if side == DiffSide::Original {
        modified
    } else {
        original
    };
    let mut extras = line_extras(file, side, ix, counterpart, changed, &code, window, cx);
    if !changed && let Some(other_ix) = other_ix {
        extras.extend(line_annotations(
            file,
            side.other(),
            other_ix,
            &code,
            window,
            cx,
        ));
    }
    let gutters = if let Some(column) = single_column {
        let ix = if column == DiffSide::Original {
            original
        } else {
            modified
        };
        [Some((column, ix)), None]
    } else {
        [
            Some((DiffSide::Original, original)),
            Some((DiffSide::Modified, modified)),
        ]
    };
    let pinned = code.numbers_right(file).then_some(code.pinned);
    v_flex()
        .map(|this| match pinned {
            // The row stays over the viewport; the code scrolls inside it.
            Some((offset, width)) => this.w(width).relative().left(offset),
            None => this.w(if single_column.is_some() {
                code.content_width
            } else {
                code.column_width
            }),
        })
        .id((
            if side == DiffSide::Original {
                "old"
            } else {
                "new"
            },
            ix,
        ))
        .child(code_line(
            file,
            side,
            ix,
            changed,
            code.clone(),
            gutters,
            window,
            cx,
        ))
        .children(extras)
        .into_any_element()
}

/// Syntax colors with inline-change and selection emphasis layered over them.
#[allow(clippy::too_many_arguments)]
fn line_highlights(
    file: usize,
    side: DiffSide,
    ix: usize,
    changed: bool,
    selected: bool,
    status: Hsla,
    code: &CodePresentation,
    cx: &App,
) -> Vec<(std::ops::Range<usize>, HighlightStyle)> {
    let line = &code.files[file].lines(side)[ix];
    let presentation = code.presentations.get(file).and_then(Option::as_ref);
    let mut highlights = match presentation {
        Some(presentation) if code.syntax_highlight => {
            presentation.syntax_highlights(line, side, ix, cx.theme().highlight_theme.as_ref())
        }
        _ => Vec::new(),
    };
    let emphasis = HighlightStyle {
        background_color: Some(status.opacity(0.3)),
        ..Default::default()
    };
    if changed && let Some(presentation) = presentation {
        highlights.extend(
            presentation
                .inline_changes(line, side, ix)
                .map(|range| (range, emphasis)),
        );
    }
    if changed && side == DiffSide::Modified {
        highlights.extend(
            code.files[file]
                .marks()
                .emphasis(ix)
                .map(|range| (line.display_range(range), emphasis)),
        );
    }
    if selected {
        highlights.push((
            0..line.display().len(),
            HighlightStyle {
                background_color: Some(cx.theme().selection),
                ..Default::default()
            },
        ));
    }
    // Supplied last so a span's fill and text color win over syntax, inline
    // emphasis and the selected-line fill; a live text selection is layered
    // later still, in CodeText.
    if let Some(spans) = code.span_highlights.at(&code.position(file, side, ix)) {
        for span in spans {
            let range = line.display_range(span.span());
            if range.is_empty() {
                continue;
            }
            highlights.push((
                range,
                HighlightStyle {
                    background_color: Some(
                        span.background()
                            .unwrap_or_else(|| cx.theme().warning.opacity(0.5)),
                    ),
                    color: span.foreground(),
                    underline: span.is_underlined().then(|| gpui::UnderlineStyle {
                        thickness: px(1.),
                        color: span.foreground(),
                        wavy: false,
                    }),
                    ..Default::default()
                },
            ));
        }
    }
    highlights
}

/// The add-annotation button, shown on hover and at the end of the selection.
fn add_annotation_button(
    file: usize,
    side: DiffSide,
    ix: usize,
    left: Pixels,
    code: &CodePresentation,
    cx: &App,
) -> Option<AnyElement> {
    let handler = code.on_add_annotation.clone()?;
    let position = code.position(file, side, ix);
    let range = code
        .selected_lines
        .clone()
        .filter(|_| code.is_selected(file, side, ix))
        .unwrap_or_else(|| {
            DiffLineRange::new(
                position.path().clone(),
                side,
                position.line(),
                position.line(),
            )
        });
    let at_selection_end = code
        .selected
        .as_ref()
        .is_some_and(|selected| selected.is_last(&code.files, file, side, ix));
    Some(
        div()
            .id(("add-annotation", ix))
            .test_support()
            .absolute()
            .top_0()
            .left(left)
            .size(code.row_height)
            .flex()
            .items_center()
            .justify_center()
            .rounded(cx.theme().radius)
            .bg(cx.theme().primary)
            .text_color(cx.theme().primary_foreground)
            .when(!at_selection_end, |this| {
                this.opacity(0.)
                    .group_hover("diff-line", |this| this.opacity(1.))
            })
            .role(gpui::accesskit::Role::Button)
            .aria_label(t!("Diff.AddAnnotation", line = position.line()).to_string())
            .child(Icon::new(IconName::Plus).xsmall())
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(move |_, window, cx| handler(&range, window, cx))
            .into_any_element(),
    )
}

#[allow(clippy::too_many_arguments)]
fn code_line(
    file: usize,
    side: DiffSide,
    ix: usize,
    changed: bool,
    code: Rc<CodePresentation>,
    gutters: [Option<(DiffSide, Option<usize>)>; 2],
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let document = &code.files[file];
    let line = &document.lines(side)[ix];
    let conflict_part = (document.status() == DiffFileStatus::Conflicted && changed)
        .then(|| {
            document
                .conflicts()
                .iter()
                .find(|conflict| conflict.source_lines().contains(&ix))
                .and_then(|conflict| conflict.part_of(ix))
        })
        .flatten();
    // A marked document line takes its mark's color, painted like a change;
    // an outlined mark draws only its edges, in `gap_lines`.
    let mark_color = mark_fill(document, side, ix);
    let status = if conflict_part.is_some() {
        conflict_tint(conflict_part, cx)
    } else if let Some(color) = mark_color {
        color
    } else if side == DiffSide::Original {
        cx.theme().danger
    } else {
        cx.theme().success
    };
    let selected = code.is_selected(file, side, ix)
        || (code.mode == DiffMode::Unified
            && !changed
            && gutters
                .iter()
                .flatten()
                .any(|(side, ix)| ix.is_some_and(|ix| code.is_selected(file, *side, ix))));
    let tinted = changed || mark_color.is_some();
    let highlights = line_highlights(file, side, ix, tinted, selected, status, &code, cx);
    // An unchanged Unified row shows one source line for both sides; follow
    // the side a text selection started on so its offsets stay consistent.
    let (text_side, text_ix) = if code.mode == DiffMode::Unified
        && !changed
        && let Some((selected_file, selected_side, _)) =
            selection::selected_source_range(&code.selection, cx)
        && selected_file == file
        && selected_side != side
        && let Some(other_ix) = line.counterpart()
    {
        (selected_side, other_ix)
    } else {
        (side, ix)
    };
    let position = code.position(file, text_side, text_ix);
    let source_line = &document.lines(text_side)[text_ix];
    // Wrapped text must be one run to break across the column; unwrapped
    // long lines stay chunked to bound shaping and selection projection.
    let ranges: Vec<_> = if code.soft_wrap {
        vec![0..source_line.display().len()]
    } else {
        source_line.chunk_ranges().collect()
    };
    let numbers_right = code.numbers_right(file);
    let split_offset = code
        .split_offset
        .filter(|_| code.mode == DiffMode::Split && code.single_column_side(file).is_none())
        .or(numbers_right.then_some(code.pinned.0));
    // A block container gives wrapped text a definite width to break at.
    let text = div()
        .map(|this| {
            if code.soft_wrap {
                this.w_full()
            } else {
                this.flex().flex_row().flex_shrink_0()
            }
        })
        .children(ranges.into_iter().enumerate().map(|(chunk_ix, range)| {
            #[cfg(feature = "test-support")]
            let painted = source_line.display()[range.clone()].to_string();
            let text = CodeText::new(
                ("code", chunk_ix).into(),
                document.clone(),
                file,
                text_side,
                text_ix,
                range,
                highlights.clone(),
                code.selection.clone(),
                code.geometry.clone(),
            );
            // UI tests read the text as painted: tabs expanded, special
            // characters as their abbreviations.
            #[cfg(feature = "test-support")]
            let text = text.test_text(painted);
            text
        }));
    let gutters_width = if code.line_number {
        code.gutter_width * gutters.iter().flatten().count() as f32
    } else {
        px(0.)
    };
    let indicator = match code.change_indicator {
        DiffChangeIndicator::Signs => div()
            .w_4()
            .flex_shrink_0()
            .text_color(if changed {
                status
            } else {
                cx.theme().muted_foreground
            })
            .child(match (changed && conflict_part.is_none(), side) {
                (false, _) => " ",
                (true, DiffSide::Original) => "−",
                (true, DiffSide::Modified) => "+",
            }),
        DiffChangeIndicator::Bars => div().w_4().h_full().flex_shrink_0().when(changed, |this| {
            this.child(div().w(px(3.)).h_full().bg(status))
        }),
        DiffChangeIndicator::None => div().w_2().flex_shrink_0(),
    };
    let hover_line = matches!(
        code.hover_highlight,
        DiffHoverHighlight::Line | DiffHoverHighlight::Both
    );
    let add_button = add_annotation_button(
        file,
        side,
        ix,
        if numbers_right {
            code.rem / 2.
        } else {
            gutters_width + code.lane_width + code.rem / 2.
        },
        &code,
        cx,
    );
    // Unified rows of unchanged lines carry both sides; either may be targeted.
    let positions: Vec<_> = gutters
        .iter()
        .flatten()
        .filter_map(|(side, ix)| ix.map(|ix| code.position(file, *side, ix)))
        .collect();
    let decoration = positions
        .iter()
        .find_map(|position| code.decorations.at(position))
        .filter(|_| !selected)
        .map(|decoration| {
            decoration
                .background()
                .unwrap_or_else(|| cx.theme().warning.opacity(0.2))
        });
    let marker_lane = code.gutter_marker_content.clone().map(|render| {
        let marker = positions
            .iter()
            .find_map(|position| code.gutter_markers.at(position));
        div()
            .id("marker-lane")
            .flex_shrink_0()
            .h(code.row_height)
            .w(code.lane_width)
            .flex()
            .items_center()
            .justify_center()
            // Keep presses on a marker from starting a text or line selection.
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .when_some(marker, |this, marker| {
                this.child(render(marker, window, cx))
            })
    });
    #[cfg(test)]
    let test_side = if side == DiffSide::Original {
        "old"
    } else {
        "new"
    };
    let source = div()
        .id("source")
        .test_support()
        .map(|this| {
            #[cfg(test)]
            let this = this.debug_selector(move || format!("source-{test_side}-{ix}"));
            this
        })
        .map(|this| {
            if code.soft_wrap {
                this.flex_1().min_w_0()
            } else {
                this.flex_shrink_0()
            }
        })
        .when_some(split_offset, |this, offset| this.relative().left(-offset))
        .role(gpui::accesskit::Role::Label)
        .aria_label(source_line.text().clone())
        .aria_description(
            t!(
                if changed {
                    if side == DiffSide::Original {
                        "Diff.RemovedLine"
                    } else {
                        "Diff.AddedLine"
                    }
                } else {
                    "Diff.SourceLine"
                },
                side = side_label(text_side),
                line = position.line()
            )
            .to_string(),
        )
        .when_some(code.text_cursor, |this, cursor| this.cursor(cursor))
        .when(
            code.on_line_click.is_some() || code.on_text_click.is_some(),
            |this| {
                let position = position.clone();
                let line_click = code.on_line_click.clone();
                let text_click = code.on_text_click.clone();
                let geometry = code.geometry.clone();
                this.on_click(move |event, window, cx| {
                    // A drag selects text; only a stationary press is a click.
                    if let ClickEvent::Mouse(mouse) = event {
                        let moved = mouse.up.position - mouse.down.position;
                        if moved.x.abs() > px(3.) || moved.y.abs() > px(3.) {
                            return;
                        }
                        // The borrow ends before the handler runs: it
                        // may repaint, which rebuilds the geometry.
                        let hit = geometry.borrow().text_at(mouse.up.position);
                        if let (Some(handler), Some(hit)) = (&text_click, hit)
                            && handler(&hit, event, window, cx)
                        {
                            return;
                        }
                    }
                    if let Some(handler) = &line_click {
                        handler(&position, event, window, cx)
                    }
                })
            },
        )
        .child(text);
    h_flex()
        .id("line-row")
        .group("diff-line")
        .relative()
        .w_full()
        .px_2()
        .map(|this| {
            if code.soft_wrap {
                this.min_h(code.row_height)
                    .items_start()
                    .whitespace_normal()
            } else {
                this.h(code.row_height).whitespace_nowrap()
            }
        })
        .font_family(cx.theme().mono_font_family.clone())
        .text_size(code.font_size)
        .line_height(code.row_height)
        .when(
            (changed || mark_color.is_some()) && code.change_background,
            |this| this.bg(status.opacity(CHANGE_BACKGROUND_OPACITY)),
        )
        .children(gap_lines(document, side, ix, &code))
        // An overlay, so the change background shows through a translucent fill.
        .when_some(decoration, |this, background| {
            this.child(div().absolute().inset_0().bg(background))
        })
        .when(selected, |this| this.bg(cx.theme().selection))
        .when(hover_line && !selected, |this| {
            this.hover(|this| this.bg(cx.theme().list_hover))
        })
        .when_some(code.on_line_hover.clone(), |this, handler| {
            let position = position.clone();
            let pressed = (handler.clone(), position.clone());
            this.on_hover(move |hovered, window, cx| {
                handler(hovered.then_some(&position), window, cx)
            })
            // A row element is reused by its index in the patch, so after new
            // content it can stay hovered, with no callback, while its line
            // moves. A right press reports the line it lands on in the drawn
            // frame before a context menu built from it opens.
            .on_mouse_down(MouseButton::Right, move |_, window, cx| {
                (pressed.0)(Some(&pressed.1), window, cx)
            })
        })
        // A line-number drag keeps extending while the pointer is over the code,
        // not only over the narrow number column.
        .when(!positions.is_empty(), |this| {
            let state = code.state.clone();
            let positions = positions.clone();
            this.on_mouse_move(move |event, _, cx| {
                if event.pressed_button == Some(MouseButton::Left) {
                    state.update(cx, |state, cx| {
                        state.drag_line_selection_over(&positions, cx)
                    })
                }
            })
        })
        .map(|this| {
            let gutters = code.line_number.then(|| {
                gutters
                    .into_iter()
                    .flatten()
                    .map(|(side, ix)| render_gutter(file, side, ix, &code, cx))
                    .collect::<Vec<_>>()
            });
            let source = if split_offset.is_some() {
                let clip = div().flex().flex_1().min_w_0().overflow_hidden();
                #[cfg(test)]
                let clip = clip.debug_selector(move || format!("split-code-{test_side}-{ix}"));
                clip.child(source).into_any_element()
            } else {
                source.into_any_element()
            };
            if numbers_right {
                this.child(indicator)
                    .child(source)
                    .children(marker_lane)
                    .children(gutters.into_iter().flatten())
            } else {
                this.children(gutters.into_iter().flatten())
                    .children(marker_lane)
                    .child(indicator)
                    .child(source)
            }
        })
        .children(add_button)
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn line_extras(
    file: usize,
    side: DiffSide,
    ix: usize,
    other_ix: Option<usize>,
    changed: bool,
    code: &CodePresentation,
    window: &mut Window,
    cx: &mut App,
) -> Vec<AnyElement> {
    let mut extras = Vec::new();
    let document = &code.files[file];
    let line = &document.lines(side)[ix];
    let ending = &document.source(side)[line.content_end()..line.source().end];
    let ending_only = changed && has_line_ending_change(document, side, ix, other_ix);
    // A whole document shows a missing final line break by its missing
    // trailing line instead.
    let shown_by_document = ending.is_empty() && document.is_document(side);
    if !shown_by_document && (ending.is_empty() || ending_only) {
        let label = if ending.is_empty() {
            t!("Diff.NoNewline").to_string()
        } else {
            format!("\\ {}", if ending == "\r\n" { "CRLF" } else { "LF" })
        };
        let note = div()
            .h_6()
            .px_3()
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .child(label);
        #[cfg(test)]
        let note = note.debug_selector({
            let side = if side == DiffSide::Original {
                "old"
            } else {
                "new"
            };
            move || format!("line-note-{side}-{ix}")
        });
        extras.push(note.into_any_element());
    }
    extras.extend(line_annotations(file, side, ix, code, window, cx));
    extras
}

fn line_annotations(
    file: usize,
    side: DiffSide,
    ix: usize,
    code: &CodePresentation,
    window: &mut Window,
    cx: &mut App,
) -> Vec<AnyElement> {
    let position = code.position(file, side, ix);
    let ixs = code
        .annotations
        .lines
        .get(&position)
        .cloned()
        .unwrap_or_default();
    annotation_elements(&ixs, code, CardPlacement::resolve(code, cx), window, cx)
}

/// Keeps a line's annotation cards in the viewport, as [`HeaderPlacement`]
/// does for the header bar: in unified mode the row strip is as wide as the
/// longest line, and a full-width card would stretch with it and scroll
/// sideways. `None` while nothing scrolls sideways, or before the viewport
/// is measured; the card then fills its container.
#[derive(Clone, Copy)]
struct CardPlacement {
    /// Cancels the horizontal strip's offset so the card stays in the viewport.
    pin: Pixels,
    viewport: Pixels,
}

impl CardPlacement {
    fn resolve(code: &CodePresentation, cx: &App) -> Option<Self> {
        if code.mode != DiffMode::Unified || code.soft_wrap {
            return None;
        }
        let state = code.state.read(cx);
        let viewport = state.viewport().width;
        (viewport > px(0.)).then(|| Self {
            pin: -state.horizontal_scroll().offset().x,
            viewport,
        })
    }
}

fn annotation_elements(
    ixs: &[usize],
    code: &CodePresentation,
    placement: Option<CardPlacement>,
    window: &mut Window,
    cx: &mut App,
) -> Vec<AnyElement> {
    let Some(render) = &code.annotation_content else {
        return Vec::new();
    };
    ixs.iter()
        .map(|ix| {
            let annotation = &code.annotations.items[*ix];
            div()
                .id(annotation.id.clone())
                .map(|this| match placement {
                    Some(placement) => this.w(placement.viewport).ml(placement.pin),
                    None => this.w_full(),
                })
                .px_3()
                .py_3()
                .border_t_1()
                .border_b_1()
                .border_color(cx.theme().border)
                .bg(cx.theme().muted.opacity(0.18))
                .child(render(annotation, window, cx))
                .into_any_element()
        })
        .collect()
}

fn has_line_ending_change(
    file: &DiffFile,
    side: DiffSide,
    ix: usize,
    counterpart: Option<usize>,
) -> bool {
    counterpart.is_some_and(|counterpart| {
        let other_side = side.other();
        let line = &file.lines(side)[ix];
        let other = &file.lines(other_side)[counterpart];
        line.text() == other.text()
            && file.source(side)[line.content_end()..line.source().end]
                != file.source(other_side)[other.content_end()..other.source().end]
    })
}

#[cfg(test)]
mod copy_tests;
#[cfg(test)]
mod decoration_tests;
#[cfg(test)]
mod divider_tests;
#[cfg(test)]
mod document_marker_tests;
#[cfg(test)]
mod fold_tests;
#[cfg(test)]
mod header_tests;
#[cfg(test)]
mod line_number_side_tests;
#[cfg(test)]
mod mark_tests;
#[cfg(test)]
mod newline_tests;
#[cfg(test)]
mod one_side_tests;
#[cfg(test)]
mod pointer_tests;
#[cfg(test)]
mod position_tests;
#[cfg(test)]
mod replace_tests;
#[cfg(test)]
mod review_tests;
#[cfg(test)]
mod scroll_tests;
#[cfg(test)]
mod scrollbar_tests;
#[cfg(test)]
mod selection_tests;
#[cfg(test)]
mod special_chars_tests;
#[cfg(test)]
mod split_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod trailing_line_tests;
