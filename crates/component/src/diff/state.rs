use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    ops::Range,
    rc::Rc,
    sync::Arc,
};

use gpui::{
    App, AppContext as _, Bounds, Context, ElementId, EventEmitter, FocusHandle, Focusable,
    HighlightStyle, ListAlignment, ListOffset, ListState, Pixels, ScrollHandle, SharedString, Size,
    Subscription, Task, Window, WindowId, point, px,
};
use gpui_base::{TextSelection, TextSelectionContentKey, TextSelectionEvent, TextSelectionHandle};

use super::{
    DiffAnnotation, DiffConflictResolution, DiffFile, DiffFileStatus, DiffInlineUnit,
    DiffLinePosition, DiffLineRange, DiffMark, DiffMode, DiffSide,
    conflict::ConflictPart,
    presentation::{
        DiffSyntaxHighlighter, FilePresentation, PresentationOptions, SyntaxHighlighters,
    },
    selection::SelectionGeometry,
};

/// One virtualized row. Every row belongs to exactly one file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum DisplayRow {
    /// The file header, with any file-level annotations.
    File(usize),
    /// Binary, metadata-only or empty file summary, for a file without source rows.
    Notice(usize),
    Hunk {
        file: usize,
        hunk: usize,
    },
    Fold {
        file: usize,
        pairs: Range<usize>,
    },
    /// The heading of one part of a merge conflict; for a resolved conflict,
    /// the [`ConflictPart::Current`] heading stands for the whole conflict.
    Conflict {
        file: usize,
        conflict: usize,
        part: ConflictPart,
    },
    Code {
        file: usize,
        original: Option<usize>,
        modified: Option<usize>,
        changed: bool,
    },
}

impl DisplayRow {
    pub(crate) fn file(&self) -> usize {
        match self {
            Self::File(file) | Self::Notice(file) => *file,
            Self::Hunk { file, .. }
            | Self::Fold { file, .. }
            | Self::Conflict { file, .. }
            | Self::Code { file, .. } => *file,
        }
    }
}

/// Which part of a collapsed unchanged range a disclosure reveals.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FoldExpansion {
    /// The lines just above the following source.
    Up,
    /// The lines just below the preceding source.
    Down,
    All,
}

/// Notifications from the readonly comparison surface.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum DiffEvent {
    /// A pointer gesture began selecting source lines from a line number.
    SelectionStarted(DiffLineRange),
    /// A pointer, gutter or keyboard operation changed the selected source lines.
    SelectionChanged(Option<DiffLineRange>),
    /// A selection gesture finished; the range is ready to act on.
    SelectionEnded(DiffLineRange),
    /// The user expanded a collapsed file from its header.
    FileExpanded(SharedString),
    /// The user collapsed a file from its header.
    FileCollapsed(SharedString),
    /// The user resolved a merge conflict, or undid its resolution; read it
    /// with [`DiffState::conflict_resolution`].
    ConflictResolved(SharedString, usize),
    /// The viewport moved: its [`DiffState::scroll_anchor`] or
    /// [`DiffState::horizontal_offset`] changed.
    Scrolled {
        /// Whether a [`DiffState`] method moved it, such as
        /// [`DiffState::scroll_to_anchor`] or [`DiffState::step_change`],
        /// rather than the user's wheel, trackpad, scrollbar, keyboard or
        /// click in the diff.
        programmatic: bool,
    },
    /// The user expanded a collapsed fold of unchanged lines, or folded an
    /// expanded level again from its anchor.
    FoldChanged {
        /// The lines the fold hid, on the modified side, or on the original
        /// side when it hid none there.
        lines: DiffLineRange,
        /// How many expanded levels hold it: 0 for an outermost fold.
        level: usize,
        /// Whether it expanded, rather than folded.
        expanded: bool,
    },
}

/// Inputs that determine row heights and content width.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct LayoutKey {
    rem: Pixels,
    font_size: Pixels,
    font_family: SharedString,
    mode: DiffMode,
    line_number: bool,
    marker_columns: usize,
    divider: bool,
    soft_wrap: bool,
    split_ratio: f32,
}

impl LayoutKey {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        rem: Pixels,
        font_size: Pixels,
        font_family: SharedString,
        mode: DiffMode,
        line_number: bool,
        marker_columns: usize,
        divider: bool,
        soft_wrap: bool,
        split_ratio: f32,
    ) -> Self {
        Self {
            rem,
            font_size,
            font_family,
            mode,
            line_number,
            marker_columns,
            divider,
            soft_wrap,
            split_ratio,
        }
    }
}

/// The row showing each source line, or the disclosure hiding it.
#[derive(Default)]
struct FileRows {
    original: Vec<Option<usize>>,
    modified: Vec<Option<usize>>,
}

/// The selected source lines of one file, resolved for membership tests.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SelectedLines {
    /// Lines numbered `lines` on one side.
    Side {
        file: usize,
        side: DiffSide,
        lines: Range<usize>,
    },
    /// Patch lines in `patch` order, across both sides.
    Patch { file: usize, patch: Range<usize> },
}

impl SelectedLines {
    pub(crate) fn contains(
        &self,
        files: &[DiffFile],
        file: usize,
        side: DiffSide,
        ix: usize,
    ) -> bool {
        match self {
            Self::Side {
                file: selected,
                side: selected_side,
                lines,
            } => {
                *selected == file
                    && *selected_side == side
                    && lines.contains(&files[file].line_number(side, ix))
            }
            Self::Patch {
                file: selected,
                patch,
            } => {
                *selected == file
                    && files[file]
                        .patch_ix(side, ix)
                        .is_some_and(|ix| patch.contains(&ix))
            }
        }
    }

    /// The last selected line, where a selection's add-annotation button sits.
    pub(crate) fn is_last(
        &self,
        files: &[DiffFile],
        file: usize,
        side: DiffSide,
        ix: usize,
    ) -> bool {
        match self {
            Self::Side {
                file: selected,
                side: selected_side,
                lines,
            } => {
                *selected == file
                    && *selected_side == side
                    && files[file].line_number(side, ix) + 1 == lines.end
            }
            Self::Patch {
                file: selected,
                patch,
            } => {
                *selected == file
                    && files[file]
                        .patch_ix(side, ix)
                        .is_some_and(|ix| ix + 1 == patch.end)
            }
        }
    }
}

/// The viewport top as source lines instead of rows, from
/// [`DiffState::scroll_anchor`], so it survives [`DiffState::set_files`]
/// installing a patch whose rows differ.
#[derive(Clone, Debug, PartialEq)]
pub struct DiffScrollAnchor {
    /// The [`super::DiffFile::path`] of the file at the top.
    pub path: SharedString,
    /// The anchored row's line on the original side, if it shows one.
    pub original: Option<usize>,
    /// The anchored row's line on the modified side, if it shows one.
    pub modified: Option<usize>,
    /// Rows without source lines, such as the file header, from the viewport
    /// top down to the anchored row.
    pub rows_above: usize,
    /// How far the top row is scrolled past its own top.
    pub offset: Pixels,
}

/// Retained focus, viewport, context expansion and selection for a
/// [`super::Diff`] showing one or more files of a patch.
///
/// Create once in the owning view. Mutations notify observers; the application
/// owns the patch and chooses when to install new files. Syntax and inline
/// emphasis are prepared on a background thread and appear once ready.
pub struct DiffState {
    files: Vec<DiffFile>,
    /// Each path's index in `files`; the first file wins a duplicated path.
    file_ixs: HashMap<SharedString, usize>,
    mode: DiffMode,
    one_side_files: bool,
    context_lines: Option<usize>,
    expansion_lines: usize,
    min_collapsed_lines: usize,
    nested_folds: bool,
    /// The nested fold under the pointer, by file and first pair.
    hovered_fold: Option<(usize, usize)>,
    /// The line-number column under the pointer, by file, side and line, where
    /// nested fold anchors show.
    hovered_gutter: Option<(usize, DiffSide, usize)>,
    /// Per file, the expanded nested levels by the pair each starts at.
    fold_anchors: Vec<Vec<(usize, Range<usize>)>>,
    expanded: Vec<Vec<Range<usize>>>,
    collapsed: HashSet<SharedString>,
    resolutions: HashMap<(SharedString, usize), DiffConflictResolution>,
    file_rows: Vec<FileRows>,
    header_rows: Vec<usize>,
    rows: Rc<Vec<DisplayRow>>,
    change_rows: Vec<usize>,
    list: ListState,
    horizontal_scroll: ScrollHandle,
    /// The viewport last reported with [`DiffEvent::Scrolled`].
    reported_scroll: (Option<DiffScrollAnchor>, Pixels),
    /// Whether a method moved the viewport since the last paint, so a move
    /// the paint finds, such as the list clamping it, is programmatic too.
    programmatic_scroll: bool,
    focus: FocusHandle,
    selection: TextSelectionHandle,
    geometry: Rc<RefCell<SelectionGeometry>>,
    selected_lines: Option<DiffLineRange>,
    selection_anchor: Option<DiffLinePosition>,
    selection_cursor: Option<DiffLinePosition>,
    selecting: bool,
    presentation_options: PresentationOptions,
    syntax_highlighter: Option<DiffSyntaxHighlighter>,
    presentations: Vec<Option<Arc<FilePresentation>>>,
    viewport: Size<Pixels>,
    layout: Option<LayoutKey>,
    content_width: Pixels,
    row_height: Option<Pixels>,
    /// The list width the row-height hint was last applied at.
    hinted_width: Option<Pixels>,
    annotations: HashSet<(Option<DiffLinePosition>, SharedString, ElementId)>,
    window: Option<WindowId>,
    /// Bumped when files or presentation options change, so a preparation
    /// started for earlier ones never installs its results.
    presentation_generation: usize,
    preparing: Option<usize>,
    _presentation: Task<()>,
    _selection_subscription: Subscription,
}

impl EventEmitter<DiffEvent> for DiffState {}
impl Focusable for DiffState {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl DiffState {
    /// Creates a unified viewer with three unchanged lines around each change.
    pub fn new(files: impl IntoIterator<Item = DiffFile>, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle().tab_stop(true);
        let selection = TextSelectionHandle::new("", cx);
        let geometry = Rc::new(RefCell::new(SelectionGeometry::default()));
        let weak = cx.entity().downgrade();
        selection.resolve_content_key_with(
            {
                let weak = weak.clone();
                let geometry = geometry.clone();
                move |point, cx| {
                    let state = weak.upgrade()?;
                    let snapshot = state.read(cx).selection.snapshot(cx);
                    let entity = Some(state.read(cx).selection.entity_id());
                    let snapshot =
                        snapshot.filter(|snapshot| snapshot.anchor().entity_id() == entity);
                    let side = snapshot
                        .and_then(|snapshot| snapshot.anchor().content_key())
                        .map(|key| decode_key(key.value()).1);
                    geometry
                        .borrow()
                        .key_at(point, side)
                        .map(TextSelectionContentKey::new)
                        .or_else(|| {
                            snapshot
                                .filter(|snapshot| snapshot.cursor().entity_id() == entity)
                                .and_then(|snapshot| snapshot.cursor().content_key())
                        })
                }
            },
            cx,
        );
        selection.copy_with(
            {
                let weak = weak.clone();
                move |cx| {
                    weak.upgrade()
                        .map_or_else(String::new, |state| state.read(cx).selected_text(cx))
                }
            },
            cx,
        );
        selection.focus_with(
            {
                let focus = focus.clone();
                move |window, cx| window.focus(&focus, cx)
            },
            cx,
        );
        let _selection_subscription = selection.subscribe(
            move |event, cx| {
                let _ = weak.update(cx, |state, cx| {
                    if !state.selection.has_local_selection(cx) {
                        match event {
                            TextSelectionEvent::SelectionChanged(Some(_)) => {
                                let changed = state.selected_lines.take().is_some();
                                // A new text gesture ends the previous gutter anchor.
                                state.selection_anchor = None;
                                state.selection_cursor = None;
                                if changed {
                                    cx.emit(DiffEvent::SelectionChanged(None));
                                }
                            }
                            TextSelectionEvent::Cleared => {
                                // A replacement gutter gesture has local selection and
                                // skips this branch. Keep its anchor for Shift-click,
                                // but report a clear that leaves no replacement range.
                                if state.selected_lines.take().is_some() {
                                    cx.emit(DiffEvent::SelectionChanged(None));
                                }
                            }
                            _ => {}
                        }
                    }
                    cx.notify();
                });
            },
            cx,
        );
        let files = files.into_iter().collect::<Vec<_>>();
        let mut state = Self {
            expanded: vec![Vec::new(); files.len()],
            presentations: vec![None; files.len()],
            file_ixs: file_ixs(&files),
            files,
            mode: DiffMode::Unified,
            one_side_files: false,
            context_lines: Some(3),
            expansion_lines: 20,
            min_collapsed_lines: 2,
            nested_folds: false,
            hovered_fold: None,
            hovered_gutter: None,
            fold_anchors: Vec::new(),
            collapsed: HashSet::new(),
            resolutions: HashMap::new(),
            file_rows: Vec::new(),
            header_rows: Vec::new(),
            rows: Rc::default(),
            change_rows: Vec::new(),
            list: ListState::new(0, ListAlignment::Top, px(0.)),
            horizontal_scroll: ScrollHandle::new(),
            reported_scroll: (None, px(0.)),
            programmatic_scroll: false,
            focus,
            selection,
            geometry,
            selected_lines: None,
            selection_anchor: None,
            selection_cursor: None,
            selecting: false,
            presentation_options: PresentationOptions {
                inline_unit: Some(DiffInlineUnit::Word),
                inline_max_line_length: 1000,
                syntax_max_line_length: 1000,
            },
            syntax_highlighter: None,
            viewport: Size::default(),
            layout: None,
            content_width: px(0.),
            row_height: None,
            hinted_width: None,
            annotations: HashSet::new(),
            window: None,
            presentation_generation: 0,
            preparing: None,
            _presentation: Task::ready(()),
            _selection_subscription,
        };
        state.rebuild(true);
        state.reported_scroll = state.scroll_snapshot();
        // A wheel or trackpad scroll moves the list in place; read it once
        // the list is no longer borrowed.
        let weak = cx.weak_entity();
        state.list.set_scroll_handler(move |_, _, cx| {
            let weak = weak.clone();
            cx.defer(move |cx| {
                weak.update(cx, |state, cx| state.report_scroll(false, cx))
                    .ok();
            });
        });
        state
    }

    /// Sets the initial display mode. Default is [`DiffMode::Unified`].
    pub fn with_mode(mut self, mode: DiffMode) -> Self {
        self.mode = mode;
        self.rebuild(true);
        self
    }

    /// Sets whether added and deleted files show one column in every display
    /// mode: only the side they exist on, numbered by that side, with an empty
    /// file as one empty line. Default is `false`, where split mode shows
    /// them beside an empty column and an empty file as a notice.
    pub fn with_one_side_files(mut self, enabled: bool) -> Self {
        self.one_side_files = enabled;
        self
    }

    /// Sets the initial unchanged context around each change. Default is
    /// `Some(3)`; `None` shows every supplied patch line.
    pub fn with_context_lines(mut self, lines: Option<usize>) -> Self {
        self.context_lines = lines;
        self.rebuild(true);
        self
    }

    /// Sets how many lines an up or down disclosure reveals. Default is 20.
    pub fn with_expansion_lines(mut self, lines: usize) -> Self {
        self.expansion_lines = lines.max(1);
        self
    }

    /// Sets the shortest unchanged range that collapses; shorter ranges stay
    /// visible. Default is 2.
    pub fn with_min_collapsed_lines(mut self, lines: usize) -> Self {
        self.min_collapsed_lines = lines.max(1);
        self.rebuild(true);
        self
    }

    /// Folds each unchanged range in up to three nested levels: past the
    /// context, past twice the context, and past four times it, with an edge
    /// at the start or end of a hunk folding all the way to it. A fold row
    /// draws as a wavy line and reveals one level per click. Default is
    /// `false`, where each range folds once behind expansion buttons.
    ///
    /// Each level hides at least [`Self::with_min_collapsed_lines`] lines;
    /// a shorter level does not exist.
    pub fn with_nested_folds(mut self, enabled: bool) -> Self {
        self.nested_folds = enabled;
        self.rebuild(true);
        self
    }

    /// Sets the unit inline changes between paired lines are emphasized in,
    /// or `None` to emphasize whole lines only. Default is [`DiffInlineUnit::Word`].
    pub fn with_inline_unit(mut self, unit: Option<DiffInlineUnit>) -> Self {
        self.presentation_options.inline_unit = unit;
        self.reset_presentation();
        self
    }

    /// Sets the longest line, in bytes, compared for inline changes. Default is 1,000.
    pub fn with_inline_max_line_length(mut self, length: usize) -> Self {
        self.presentation_options.inline_max_line_length = length;
        self.reset_presentation();
        self
    }

    /// Sets the longest line, in bytes, given syntax emphasis. Default is 1,000.
    pub fn with_syntax_max_line_length(mut self, length: usize) -> Self {
        self.presentation_options.syntax_max_line_length = length;
        self.reset_presentation();
        self
    }

    /// Highlights syntax with the application's highlighter instead of GPUI
    /// Kit's. Given a file's [language](DiffFile::language) and the source
    /// text of one side of one hunk, it returns byte ranges into that text
    /// with their styles; a range that splits a character is ignored.
    ///
    /// It runs on the background executor, once for each side of each hunk,
    /// so an unterminated comment in one hunk cannot color the next. Styles
    /// are kept as returned rather than resolved against the theme when a line
    /// paints; set a new highlighter when its colors change.
    pub fn with_syntax_highlighter<F>(mut self, highlighter: F) -> Self
    where
        F: Fn(&str, &str) -> Vec<(Range<usize>, HighlightStyle)> + Send + Sync + 'static,
    {
        self.syntax_highlighter = Some(Arc::new(highlighter));
        self.reset_presentation();
        self
    }

    /// Replaces the application's highlighter, preparing syntax again without
    /// resetting selection or scrolling. See [`Self::with_syntax_highlighter`].
    pub fn set_syntax_highlighter<F>(&mut self, highlighter: F, cx: &mut Context<Self>)
    where
        F: Fn(&str, &str) -> Vec<(Range<usize>, HighlightStyle)> + Send + Sync + 'static,
    {
        self.replace_syntax_highlighter(Some(Arc::new(highlighter)), cx);
    }

    /// Returns to GPUI Kit's highlighter, preparing syntax again without
    /// resetting selection or scrolling.
    pub fn clear_syntax_highlighter(&mut self, cx: &mut Context<Self>) {
        self.replace_syntax_highlighter(None, cx);
    }

    fn replace_syntax_highlighter(
        &mut self,
        highlighter: Option<DiffSyntaxHighlighter>,
        cx: &mut Context<Self>,
    ) {
        self.syntax_highlighter = highlighter;
        self.reset_presentation();
        self.ensure_presentation(cx);
        cx.notify();
    }

    /// Changes the number of lines each disclosure reveals, preserving selection and scrolling.
    pub fn set_expansion_lines(&mut self, lines: usize, cx: &mut Context<Self>) {
        let lines = lines.max(1);
        if self.expansion_lines == lines {
            return;
        }
        self.expansion_lines = lines;
        cx.notify();
    }

    /// Changes the shortest unchanged range that collapses, preserving selection and scrolling.
    pub fn set_min_collapsed_lines(&mut self, lines: usize, cx: &mut Context<Self>) {
        let lines = lines.max(1);
        if self.min_collapsed_lines == lines {
            return;
        }
        self.min_collapsed_lines = lines;
        self.rebuild_at_anchor();
        cx.notify();
    }

    /// Changes whether unchanged ranges fold in nested levels; see
    /// [`Self::with_nested_folds`]. Every level folds again.
    pub fn set_nested_folds(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.nested_folds == enabled {
            return;
        }
        self.nested_folds = enabled;
        self.expanded.iter_mut().for_each(Vec::clear);
        // The line-number column gains or loses its anchor lane.
        self.layout = None;
        self.rebuild_at_anchor();
        cx.notify();
    }

    /// Changes the inline comparison unit without resetting selection or scrolling.
    pub fn set_inline_unit(&mut self, unit: Option<DiffInlineUnit>, cx: &mut Context<Self>) {
        if self.presentation_options.inline_unit == unit {
            return;
        }
        self.presentation_options.inline_unit = unit;
        self.reset_presentation();
        self.ensure_presentation(cx);
        cx.notify();
    }

    /// Changes the inline comparison line limit in bytes without resetting selection or scrolling.
    pub fn set_inline_max_line_length(&mut self, length: usize, cx: &mut Context<Self>) {
        if self.presentation_options.inline_max_line_length == length {
            return;
        }
        self.presentation_options.inline_max_line_length = length;
        self.reset_presentation();
        self.ensure_presentation(cx);
        cx.notify();
    }

    /// Changes the syntax emphasis line limit in bytes without resetting selection or scrolling.
    pub fn set_syntax_max_line_length(&mut self, length: usize, cx: &mut Context<Self>) {
        if self.presentation_options.syntax_max_line_length == length {
            return;
        }
        self.presentation_options.syntax_max_line_length = length;
        self.reset_presentation();
        self.ensure_presentation(cx);
        cx.notify();
    }

    /// The files in patch order.
    pub fn files(&self) -> &[DiffFile] {
        &self.files
    }
    pub fn mode(&self) -> DiffMode {
        self.mode
    }
    /// Whether added and deleted files show one column; see
    /// [`Self::with_one_side_files`].
    pub fn one_side_files(&self) -> bool {
        self.one_side_files
    }
    pub fn context_lines(&self) -> Option<usize> {
        self.context_lines
    }
    pub fn expansion_lines(&self) -> usize {
        self.expansion_lines
    }
    pub fn min_collapsed_lines(&self) -> usize {
        self.min_collapsed_lines
    }

    /// Whether unchanged ranges fold in nested levels.
    pub fn nested_folds(&self) -> bool {
        self.nested_folds
    }
    pub fn inline_unit(&self) -> Option<DiffInlineUnit> {
        self.presentation_options.inline_unit
    }
    pub fn inline_max_line_length(&self) -> usize {
        self.presentation_options.inline_max_line_length
    }
    pub fn syntax_max_line_length(&self) -> usize {
        self.presentation_options.syntax_max_line_length
    }
    pub fn selected_lines(&self) -> Option<DiffLineRange> {
        self.selected_lines.clone()
    }
    /// Whether the file at `path` shows only its header.
    pub fn is_file_collapsed(&self, path: &str) -> bool {
        self.collapsed.contains(path)
    }

    pub(crate) fn rows(&self) -> &Rc<Vec<DisplayRow>> {
        &self.rows
    }
    pub(crate) fn list(&self) -> &ListState {
        &self.list
    }
    pub(crate) fn horizontal_scroll(&self) -> &ScrollHandle {
        &self.horizontal_scroll
    }
    pub(crate) fn selection(&self) -> &TextSelectionHandle {
        &self.selection
    }
    pub(crate) fn geometry(&self) -> &Rc<RefCell<SelectionGeometry>> {
        &self.geometry
    }
    pub(crate) fn presentations(&self) -> &[Option<Arc<FilePresentation>>] {
        &self.presentations
    }
    /// The body's size as of the last paint.
    pub(crate) fn viewport(&self) -> Size<Pixels> {
        self.viewport
    }
    /// The height a code row is laid out at, before rounding to whole
    /// pixels, once the diff has been laid out.
    pub fn row_height(&self) -> Option<Pixels> {
        self.row_height
    }
    /// The rows' viewport in window coordinates, as last laid out.
    pub fn viewport_bounds(&self) -> Bounds<Pixels> {
        self.list.viewport_bounds()
    }

    /// The top of the row showing a source line, relative to the viewport's
    /// top: the row of the fold hiding it while collapsed. Rows the diff has
    /// not laid out are placed by the code row height from the nearest laid
    /// out row. `None` before the first layout or for a line without a row,
    /// such as one of a collapsed file.
    pub fn line_y(&self, position: &DiffLinePosition) -> Option<Pixels> {
        self.row_y(self.source_row(position)?)
    }

    /// The one-based source lines of the file at `path` on `side` whose rows,
    /// or folds, are at least partly in the viewport, with an exclusive end.
    pub fn visible_lines(&self, path: &str, side: DiffSide) -> Option<Range<usize>> {
        let file = self.file_ix(path)?;
        let document = &self.files[file];
        let mut lines: Option<Range<usize>> = None;
        for row in self.visible_rows() {
            let ixs = match &self.rows[row] {
                DisplayRow::Code {
                    file: row_file,
                    original,
                    modified,
                    ..
                } if *row_file == file => {
                    let ix = match side {
                        DiffSide::Original => *original,
                        DiffSide::Modified => *modified,
                    };
                    ix.map(|ix| ix..ix + 1)
                }
                DisplayRow::Fold {
                    file: row_file,
                    pairs,
                } if *row_file == file => pair_lines(document, pairs, side),
                _ => None,
            };
            if let Some(ixs) = ixs {
                let numbers = document.line_number(side, ixs.start)
                    ..document.line_number(side, ixs.end - 1) + 1;
                lines = Some(match lines {
                    Some(lines) => lines.start.min(numbers.start)..lines.end.max(numbers.end),
                    None => numbers,
                });
            }
        }
        lines
    }

    /// The fold rows at least partly in the viewport, from the top.
    pub fn visible_folds(&self) -> Vec<DiffVisibleFold> {
        self.visible_rows()
            .filter_map(|row| {
                let DisplayRow::Fold { file, pairs } = &self.rows[row] else {
                    return None;
                };
                let document = &self.files[*file];
                let lines = [DiffSide::Original, DiffSide::Modified].map(|side| {
                    pair_lines(document, pairs, side).map(|ixs| {
                        document.line_number(side, ixs.start)
                            ..document.line_number(side, ixs.end - 1) + 1
                    })
                });
                // Each expanded level holding the fold is one level out.
                let level = self.fold_anchors.get(*file).map_or(0, |anchors| {
                    anchors
                        .iter()
                        .filter(|(_, level)| level.start <= pairs.start && pairs.end <= level.end)
                        .count()
                });
                Some(DiffVisibleFold {
                    path: document.path().clone(),
                    lines,
                    level,
                    y: self.row_y(row)?,
                })
            })
            .collect()
    }

    /// The rows from the viewport's top down to the first one below it.
    fn visible_rows(&self) -> impl Iterator<Item = usize> + '_ {
        let height = self.list.viewport_bounds().size.height;
        let top = self.list.logical_scroll_top().item_ix;
        (top..self.rows.len()).take_while(move |row| self.row_y(*row).is_some_and(|y| y < height))
    }

    /// The top of row `row` relative to the viewport's top.
    fn row_y(&self, row: usize) -> Option<Pixels> {
        // Rows are laid out at whole pixels; step by a laid out row's height.
        let mut step = self.row_height?;
        let viewport = self.list.viewport_bounds();
        let top = self.list.logical_scroll_top();
        let measured = |bounds: Bounds<Pixels>| Some(bounds.size.height).filter(|h| *h > px(0.));
        if row < top.item_ix {
            if let Some(height) = self.list.bounds_for_item(top.item_ix).and_then(measured) {
                step = height;
            }
            return Some(-top.offset_in_item - step * (top.item_ix - row) as f32);
        }
        // The laid out rows run down from the top; past them, or well below
        // the viewport, rows follow at the step.
        let (mut known, mut y) = (top.item_ix, -top.offset_in_item);
        while known <= row && y < viewport.size.height * 2. {
            let Some(bounds) = self.list.bounds_for_item(known) else {
                break;
            };
            if known == row {
                return Some(bounds.top() - viewport.top());
            }
            step = measured(bounds).unwrap_or(step);
            known += 1;
            y = bounds.bottom() - viewport.top();
        }
        Some(y + step * (row - known) as f32)
    }
    pub(crate) fn content_width(&self) -> Pixels {
        self.content_width
    }
    pub(crate) fn set_content_width(&mut self, width: Pixels) {
        self.content_width = width;
    }
    /// Records the painted body size and widest painted row. Returns whether
    /// either changed, so the frame must be laid out again.
    pub(crate) fn record_paint(&mut self, viewport: Size<Pixels>, painted_width: Pixels) -> bool {
        let wider = painted_width > self.content_width;
        if wider {
            self.content_width = painted_width;
        }
        let resized = self.viewport != viewport;
        self.viewport = viewport;
        wider || resized
    }

    /// Replaces the files and resets expansion, selection and viewport.
    /// Collapsed files stay collapsed when their path is still present.
    pub fn set_files(&mut self, files: impl IntoIterator<Item = DiffFile>, cx: &mut Context<Self>) {
        if let Some(window) = self.window
            && self.selection_is_local(cx)
        {
            TextSelection::clear_for_window(window, cx);
        }
        self.files = files.into_iter().collect();
        self.file_ixs = file_ixs(&self.files);
        self.collapsed
            .retain(|path| self.file_ixs.contains_key(path));
        self.resolutions.clear();
        self.expanded = vec![Vec::new(); self.files.len()];
        self.reset_presentation();
        self.layout = None;
        self.annotations.clear();
        self.selection.set_local_selection(false, cx);
        self.selection.set_fallback_copy_text("", cx);
        self.selected_lines = None;
        self.selection_anchor = None;
        self.selection_cursor = None;
        self.selecting = false;
        self.geometry.borrow_mut().clear();
        self.rebuild(true);
        self.horizontal_scroll.set_offset(point(px(0.), px(0.)));
        self.ensure_presentation(cx);
        self.report_scroll(true, cx);
        cx.notify();
    }

    /// Replaces the file at `file`'s path with a new reading of it whose
    /// lines moved as `edits` say, keeping what [`Self::set_files`] resets:
    /// the expanded folds, the selected lines and the scroll position, each
    /// carried to its lines in the new reading. Folds and selections that an
    /// edit touches fall back to their defaults; a selection touching an edit
    /// shrinks or grows with it. Other files keep everything. A path the diff
    /// does not show changes nothing.
    ///
    /// Meant for a whole document, such as one from
    /// [`super::DiffFile::unchanged`], whose two sides have the same lines:
    /// `edits` apply to both sides.
    pub fn replace_file(&mut self, file: DiffFile, edits: &[DiffLineEdit], cx: &mut Context<Self>) {
        let path = file.path().clone();
        let Some(ix) = self.file_ix(&path) else {
            return;
        };
        let memory = self.fold_memory(&path).map(|memory| memory.mapped(edits));
        let expanded: Vec<[Range<usize>; 2]> = if self.nested_folds {
            Vec::new()
        } else {
            self.expanded[ix]
                .iter()
                .filter_map(|pairs| side_lines(&self.files[ix], pairs))
                .filter_map(|lines| map_line_pair(&lines, edits))
                .collect()
        };
        let anchor = self.scroll_anchor().map(|anchor| {
            if anchor.path != path {
                return anchor;
            }
            let map = |line: Option<usize>| line.map(|line| map_line_start(line, edits));
            DiffScrollAnchor {
                original: map(anchor.original),
                modified: map(anchor.modified),
                ..anchor
            }
        });
        let horizontal = self.horizontal_offset();
        let selection = self.selected_lines.clone().map(|range| {
            if *range.path() != path {
                return range;
            }
            let end = map_line_end(range.end(), edits).max(map_line_start(range.start(), edits));
            DiffLineRange::new(
                path.clone(),
                range.side(),
                map_line_start(range.start(), edits),
                end,
            )
            .with_end_side(range.end_side())
        });

        if let Some(window) = self.window
            && self.selection_is_local(cx)
        {
            TextSelection::clear_for_window(window, cx);
        }
        self.files[ix] = file;
        self.resolutions
            .retain(|(resolved, _), _| *resolved != path);
        self.expanded[ix] = Vec::new();
        self.presentations[ix] = None;
        self.presentation_generation += 1;
        self.preparing = None;
        self._presentation = Task::ready(());
        self.layout = None;
        self.geometry.borrow_mut().clear();
        if let Some(memory) = &memory {
            self.expanded[ix] = self.levels_to_restore(ix, memory);
        } else {
            let document = &self.files[ix];
            self.expanded[ix] = expanded
                .iter()
                .filter_map(|lines| pairs_of_lines(document, lines))
                .collect();
        }
        self.rebuild(true);
        self.selected_lines = None;
        self.selection_anchor = None;
        self.selection_cursor = None;
        self.selecting = false;
        self.selection.set_local_selection(false, cx);
        self.set_selected_lines(selection, cx);
        if let Some(anchor) = anchor {
            self.scroll_to_anchor(&anchor, DiffSide::Modified, cx);
        }
        self.set_horizontal_offset(horizontal, cx);
        self.ensure_presentation(cx);
        self.report_scroll(true, cx);
        cx.notify();
    }

    /// Replaces the marks of the whole document at `path` (see
    /// [`super::DiffFile::with_marks`]) without a new reading of it. The text
    /// is the same, so its measured width and prepared presentation stay, and
    /// so do the expanded folds, the selected lines and the scroll position;
    /// only the rows whose folding changes are replaced in the list. A path
    /// the diff does not show, or a file that is not a whole document,
    /// changes nothing.
    pub fn set_marks(
        &mut self,
        path: &str,
        marks: impl IntoIterator<Item = DiffMark>,
        cx: &mut Context<Self>,
    ) {
        let Some(ix) = self.file_ix(path) else {
            return;
        };
        if self.files[ix].status() != DiffFileStatus::Unchanged {
            return;
        }
        let memory = self.fold_memory(path);
        let expanded: Vec<[Range<usize>; 2]> = if self.nested_folds {
            Vec::new()
        } else {
            self.expanded[ix]
                .iter()
                .filter_map(|pairs| side_lines(&self.files[ix], pairs))
                .collect()
        };
        let anchor = self.scroll_anchor();
        self.files[ix].set_marks(marks);
        self.expanded[ix] = match &memory {
            Some(memory) => self.levels_to_restore(ix, memory),
            None => {
                let document = &self.files[ix];
                expanded
                    .iter()
                    .filter_map(|lines| pairs_of_lines(document, lines))
                    .collect()
            }
        };
        self.geometry.borrow_mut().clear();
        self.rebuild(false);
        if let Some(anchor) = anchor {
            self.scroll_to_anchor(&anchor, DiffSide::Modified, cx);
        }
        self.report_scroll(true, cx);
        cx.notify();
    }

    /// Changes the display mode while preserving source-line selection and a
    /// nearby source row.
    pub fn set_mode(&mut self, mode: DiffMode, cx: &mut Context<Self>) {
        if self.mode == mode {
            return;
        }
        self.mode = mode;
        // A diff shown from its top stays there: the top row's anchor is the
        // file's first line, and revealing it scrolls the header off when
        // rows wrap to heights the list has not measured yet.
        let top = self.list.logical_scroll_top();
        let at_top = top.item_ix == 0 && top.offset_in_item <= px(0.);

        // Nested folds start over in the other layout, as IntelliJ's do.
        if self.nested_folds {
            self.expanded.iter_mut().for_each(Vec::clear);
        }
        self.rebuild_at_anchor();
        if at_top {
            self.list.scroll_to(ListOffset {
                item_ix: 0,
                offset_in_item: px(0.),
            });
        }
        self.horizontal_scroll.set_offset(point(px(0.), px(0.)));
        self.report_scroll(true, cx);
        cx.notify();
    }

    /// Changes whether added and deleted files show one column; see
    /// [`Self::with_one_side_files`].
    pub fn set_one_side_files(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.one_side_files == enabled {
            return;
        }
        self.one_side_files = enabled;
        cx.notify();
    }

    /// Sets surrounding context. `None` shows every supplied patch line.
    pub fn set_context_lines(&mut self, lines: Option<usize>, cx: &mut Context<Self>) {
        if self.context_lines == lines {
            return;
        }
        self.context_lines = lines;
        self.expanded.iter_mut().for_each(Vec::clear);
        self.rebuild_at_anchor();
        self.report_scroll(true, cx);
        cx.notify();
    }

    /// Reveals all unchanged source while preserving the configured context count.
    pub fn expand_unchanged(&mut self, cx: &mut Context<Self>) {
        for (expanded, file) in self.expanded.iter_mut().zip(&self.files) {
            *expanded = vec![0..file.pairs().len()];
        }
        self.rebuild_at_anchor();
        self.report_scroll(true, cx);
        cx.notify();
    }

    /// Restores the configured context disclosures.
    pub fn collapse_unchanged(&mut self, cx: &mut Context<Self>) {
        self.expanded.iter_mut().for_each(Vec::clear);
        self.rebuild_at_anchor();
        self.report_scroll(true, cx);
        cx.notify();
    }

    /// Collapses the given files to their headers, or expands them, without
    /// emitting a user event. One rebuild covers the whole change; calling
    /// [`Self::set_file_collapsed`] per file rebuilds the rows each time,
    /// which freezes a view of thousands of files.
    pub fn set_files_collapsed(
        &mut self,
        paths: impl IntoIterator<Item = SharedString>,
        collapsed: bool,
        cx: &mut Context<Self>,
    ) {
        let mut changed = false;
        for path in paths {
            let Some(ix) = self.file_ix(&path) else {
                continue;
            };
            let path = self.files[ix].path().clone();
            changed |= if collapsed {
                self.collapsed.insert(path)
            } else {
                self.collapsed.remove(&path)
            };
        }
        if changed {
            self.rebuild_at_anchor();
            cx.notify();
        }
    }

    /// Collapses every file to its header, or expands them all, in one
    /// rebuild like [`Self::set_files_collapsed`].
    pub fn set_all_files_collapsed(&mut self, collapsed: bool, cx: &mut Context<Self>) {
        let paths: Vec<SharedString> = self.files.iter().map(|file| file.path().clone()).collect();
        self.set_files_collapsed(paths, collapsed, cx);
    }

    /// Collapses the file at `path` to its header, or expands it, without
    /// emitting a user event.
    pub fn set_file_collapsed(&mut self, path: &str, collapsed: bool, cx: &mut Context<Self>) {
        self.collapse_file(path, collapsed, true, cx);
    }

    fn collapse_file(
        &mut self,
        path: &str,
        collapsed: bool,
        programmatic: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(file) = self.file_ix(path) else {
            return;
        };
        let path = self.files[file].path().clone();
        let changed = if collapsed {
            self.collapsed.insert(path)
        } else {
            self.collapsed.remove(&path)
        };
        if changed {
            self.rebuild_at_anchor();
            self.report_scroll(programmatic, cx);
            cx.notify();
        }
    }

    /// The resolution of conflict `ix` in the file at `path`, if any.
    /// Use [`DiffFile::conflicts`] to enumerate valid indices; `None` means
    /// unresolved, or that the file or index does not exist.
    pub fn conflict_resolution(&self, path: &str, ix: usize) -> Option<DiffConflictResolution> {
        let file = &self.files[self.file_ix(path)?];
        self.resolutions.get(&(file.path().clone(), ix)).copied()
    }

    /// Resolves conflict `ix` (an index in [`DiffFile::conflicts`]) in the file
    /// at `path`, or clears its resolution
    /// with `None`, without emitting a user event.
    pub fn resolve_conflict(
        &mut self,
        path: &str,
        ix: usize,
        resolution: Option<DiffConflictResolution>,
        cx: &mut Context<Self>,
    ) {
        self.set_resolution(path, ix, resolution, true, cx);
    }

    fn set_resolution(
        &mut self,
        path: &str,
        ix: usize,
        resolution: Option<DiffConflictResolution>,
        programmatic: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(file) = self.file_ix(path) else {
            return;
        };
        if ix >= self.files[file].conflicts().len() {
            return;
        }
        let key = (self.files[file].path().clone(), ix);
        let previous = match resolution {
            Some(resolution) => self.resolutions.insert(key, resolution),
            None => self.resolutions.remove(&key),
        };
        if previous != resolution {
            self.rebuild_at_anchor();
            self.report_scroll(programmatic, cx);
            cx.notify();
        }
    }

    /// The working file with every conflict replaced by its resolution, or
    /// `None` while a conflict is unresolved or `path` names no conflicted file.
    pub fn resolved_text(&self, path: &str) -> Option<String> {
        let file = &self.files[self.file_ix(path)?];
        if file.status() != DiffFileStatus::Conflicted {
            return None;
        }
        let lines = file.lines(DiffSide::Modified);
        let source = file.source(DiffSide::Modified);
        let mut text = String::with_capacity(source.len());
        let mut ix = 0;
        for (conflict_ix, conflict) in file.conflicts().iter().enumerate() {
            let resolution = *self.resolutions.get(&(file.path().clone(), conflict_ix))?;
            for line in &lines[ix..conflict.source_lines().start] {
                text.push_str(&source[line.source()]);
            }
            for range in conflict.kept(resolution) {
                for line in &lines[range] {
                    text.push_str(&source[line.source()]);
                }
            }
            ix = conflict.source_lines().end;
        }
        for line in &lines[ix..] {
            text.push_str(&source[line.source()]);
        }
        Some(text)
    }

    /// Synchronizes source-line selection without emitting a user event.
    /// Clips to supplied patch lines; a range containing none clears selection.
    pub fn set_selected_lines(&mut self, range: Option<DiffLineRange>, cx: &mut Context<Self>) {
        let range = range.and_then(|range| self.clip_range(&range));
        if self.selected_lines == range {
            return;
        }
        self.selection_anchor = range.as_ref().map(DiffLineRange::start_position);
        self.selection_cursor = range.as_ref().map(DiffLineRange::end_position);
        self.selection.set_local_selection(range.is_some(), cx);
        self.selected_lines = range;
        cx.notify();
    }

    /// Returns selected source without gutters, diff markers or annotation content.
    pub fn selected_text(&self, cx: &App) -> String {
        if self.selection.has_local_selection(cx)
            && let Some(selected) = self.selected_span()
        {
            return match selected {
                SelectedLines::Side { file, side, lines } => {
                    self.files[file].text_for_lines(side, lines.start, lines.end - 1)
                }
                SelectedLines::Patch { file, patch } => {
                    let file = &self.files[file];
                    let mut text = String::new();
                    for line in &file.patch_lines()[patch] {
                        // An unchanged line reads the same on both sides.
                        let (side, ix) = match line.line(DiffSide::Modified) {
                            Some(ix) => (DiffSide::Modified, ix),
                            None => (
                                DiffSide::Original,
                                line.line(DiffSide::Original).unwrap_or(0),
                            ),
                        };
                        // A side's unterminated final line can precede the
                        // other side's lines in patch order.
                        if !text.is_empty() && !text.ends_with('\n') {
                            text.push('\n');
                        }
                        text.push_str(&file.source(side)[file.lines(side)[ix].source()]);
                    }
                    text
                }
            };
        }
        let Some((file, side, range)) =
            super::selection::selected_source_range(&self.selection, cx)
        else {
            return String::new();
        };
        self.files
            .get(file)
            .and_then(|file| file.source(side).get(range))
            .unwrap_or("")
            .to_owned()
    }

    /// The source lines the native text selection covers, on the side it was
    /// made in; `None` without a text selection in this diff. A selection that
    /// ends at the start of a line does not include that line.
    pub fn selected_text_lines(&self, cx: &App) -> Option<DiffLineRange> {
        let (file, side, range) = super::selection::selected_source_range(&self.selection, cx)?;
        let document = self.files.get(file)?;
        let lines = document.lines(side);
        let line_at = |offset: usize| {
            lines
                .iter()
                .position(|line| offset < line.source().end)
                .or_else(|| lines.len().checked_sub(1))
        };
        let first = line_at(range.start)?;
        let last = line_at(range.end.saturating_sub(1).max(range.start))?;
        Some(DiffLineRange::new(
            document.path().clone(),
            side,
            document.line_number(side, first),
            document.line_number(side, last),
        ))
    }

    /// Reveals and scrolls to a source line, expanding its file and hidden
    /// context if needed.
    pub fn scroll_to_line(&mut self, position: DiffLinePosition, cx: &mut Context<Self>) {
        if self.line_index(&position).is_none() {
            return;
        }
        if self.collapsed.remove(position.path().as_str()) {
            self.rebuild_at_anchor();
        }
        if self.expand_line(&position).is_some() {
            self.reveal_line(&position);
            self.report_scroll(true, cx);
            cx.notify();
        }
    }

    /// Whether the patch carries the source line at `position`, shown or
    /// folded. A line beyond the context the patch was made with is not
    /// there to scroll to.
    pub fn has_line(&self, position: &DiffLinePosition) -> bool {
        self.line_index(position).is_some()
    }

    /// The source lines at the top of the viewport, or `None` when no file
    /// row with source lines is at or below it.
    pub fn scroll_anchor(&self) -> Option<DiffScrollAnchor> {
        let top = self.list.logical_scroll_top();
        let file = self.rows.get(top.item_ix)?.file();
        let (ix, (original, modified)) = (top.item_ix..self.rows.len())
            .take_while(|ix| self.rows[*ix].file() == file)
            .find_map(|ix| Some((ix, self.row_lines(ix)?)))?;
        Some(DiffScrollAnchor {
            path: self.files[file].path().clone(),
            original,
            modified,
            rows_above: ix - top.item_ix,
            offset: top.offset_in_item,
        })
    }

    /// How far the code is scrolled sideways, from zero at its left edge.
    pub fn horizontal_offset(&self) -> Pixels {
        -self.horizontal_scroll.offset().x
    }

    /// Scrolls the code sideways to `offset` from its left edge, as far as it
    /// overflows the viewport.
    pub fn set_horizontal_offset(&mut self, offset: Pixels, cx: &mut Context<Self>) {
        let current = self.horizontal_scroll.offset();
        self.horizontal_scroll
            .set_offset(point(-offset.max(px(0.)), current.y));
        self.report_scroll(true, cx);
        cx.notify();
    }

    fn scroll_snapshot(&self) -> (Option<DiffScrollAnchor>, Pixels) {
        (self.scroll_anchor(), self.horizontal_offset())
    }

    /// Reports [`DiffEvent::Scrolled`] if the viewport moved since the last
    /// report.
    pub(crate) fn report_scroll(&mut self, programmatic: bool, cx: &mut Context<Self>) {
        self.programmatic_scroll = programmatic;
        let snapshot = self.scroll_snapshot();
        if snapshot != self.reported_scroll {
            self.reported_scroll = snapshot;
            cx.emit(DiffEvent::Scrolled { programmatic });
        }
    }

    /// Reports a move found when the diff paints, such as a scrollbar drag,
    /// or the list or the sideways scroll clamping an offset set earlier.
    pub(crate) fn report_painted_scroll(&mut self, cx: &mut Context<Self>) {
        self.report_scroll(self.programmatic_scroll, cx);
        self.programmatic_scroll = false;
    }

    /// Restores an anchor from [`Self::scroll_anchor`] by its line on `side`,
    /// or on the other side when it has none there. Unlike
    /// [`Self::scroll_to_line`], it never expands a file or a collapsed range:
    /// a line inside one scrolls to its fold row. A line the patch does not
    /// supply scrolls to the next supplied line.
    pub fn scroll_to_anchor(
        &mut self,
        anchor: &DiffScrollAnchor,
        side: DiffSide,
        cx: &mut Context<Self>,
    ) {
        let line = |side: DiffSide| match side {
            DiffSide::Original => anchor.original,
            DiffSide::Modified => anchor.modified,
        };
        let other = match side {
            DiffSide::Original => DiffSide::Modified,
            DiffSide::Modified => DiffSide::Original,
        };
        let Some((side, line)) = line(side)
            .map(|line| (side, line))
            .or_else(|| line(other).map(|line| (other, line)))
        else {
            return;
        };
        let Some(row) = self
            .file_ix(&anchor.path)
            .and_then(|file| self.nearest_source_row(file, side, line))
        else {
            return;
        };
        let file = self.rows[row].file();
        let mut item_ix = row;
        while row - item_ix < anchor.rows_above
            && item_ix > 0
            && self.rows[item_ix - 1].file() == file
            && self.row_lines(item_ix - 1).is_none()
        {
            item_ix -= 1;
        }
        self.list.scroll_to(ListOffset {
            item_ix,
            offset_in_item: anchor.offset,
        });
        self.report_scroll(true, cx);
        cx.notify();
    }

    /// Scrolls to the header of the file at `path`, a [`DiffFile::path`].
    pub fn scroll_to_file(&mut self, path: &str, cx: &mut Context<Self>) {
        let Some(item_ix) = self
            .file_ix(path)
            .and_then(|file| self.header_rows.get(file).copied())
        else {
            return;
        };
        self.list.scroll_to(ListOffset {
            item_ix,
            offset_in_item: px(0.),
        });
        self.report_scroll(true, cx);
        cx.notify();
    }

    /// Moves to the next changed group after the current viewport, across files,
    /// wrapping to the first once the list is scrolled to its end.
    pub fn next_change(&mut self, cx: &mut Context<Self>) {
        self.move_change(true, cx);
    }
    /// Moves to the previous changed group before the current viewport, across files.
    pub fn previous_change(&mut self, cx: &mut Context<Self>) {
        self.move_change(false, cx);
    }

    /// Moves to the next or previous changed group after or before the group
    /// holding `from`, or the viewport top without `from`, and returns the
    /// group's first line. Unlike [`Self::next_change`], it stops at either
    /// end: with no group in that direction it neither scrolls nor wraps and
    /// returns `None`.
    pub fn step_change(
        &mut self,
        forward: bool,
        from: Option<&DiffLinePosition>,
        cx: &mut Context<Self>,
    ) -> Option<DiffLinePosition> {
        let target = self.change_target(forward, from)?;
        self.list.scroll_to(ListOffset {
            item_ix: target,
            offset_in_item: px(0.),
        });
        self.report_scroll(true, cx);
        cx.notify();
        self.row_position(target)
    }

    /// Whether [`Self::step_change`] with the same arguments would move, without
    /// scrolling.
    pub fn has_change(&self, forward: bool, from: Option<&DiffLinePosition>) -> bool {
        self.change_target(forward, from).is_some()
    }

    /// The first row of the changed group [`Self::step_change`] moves to.
    fn change_target(&self, forward: bool, from: Option<&DiffLinePosition>) -> Option<usize> {
        let groups = &self.change_rows;
        match from.and_then(|from| self.source_row(from)) {
            Some(row) => {
                // Groups starting at or before `row`; the last may hold it.
                let at = groups.partition_point(|ix| *ix <= row);
                if forward {
                    groups.get(at).copied()
                } else {
                    // An empty mark's stop is an unchanged row.
                    let inside =
                        at > 0 && (groups[at - 1] == row || self.group_holds(groups[at - 1], row));
                    let current = if inside { at - 1 } else { at };
                    current
                        .checked_sub(1)
                        .and_then(|ix| groups.get(ix))
                        .copied()
                }
            }
            None => {
                let top = self.list.logical_scroll_top().item_ix;
                if forward {
                    groups.get(groups.partition_point(|ix| *ix <= top)).copied()
                } else {
                    groups
                        .partition_point(|ix| *ix < top)
                        .checked_sub(1)
                        .and_then(|ix| groups.get(ix))
                        .copied()
                }
            }
        }
    }

    /// The expanded nested levels of each file by the pair each starts at.
    fn project_fold_anchors(&self) -> Vec<Vec<(usize, Range<usize>)>> {
        self.files
            .iter()
            .zip(&self.expanded)
            .map(|(file, expanded)| {
                if !self.nested_folds || file.status() == DiffFileStatus::Conflicted {
                    return Vec::new();
                }
                fold_segments(file, self.context_lines, self.min_collapsed_lines)
                    .iter()
                    .flat_map(|segment| {
                        segment
                            .open_levels(expanded)
                            .map(|level| (level.start, level.clone()))
                            .collect::<Vec<_>>()
                    })
                    .collect()
            })
            .collect()
    }

    /// The expanded nested level whose first row shows line `ix` of `side`;
    /// its anchor folds it again.
    pub(crate) fn fold_anchor(
        &self,
        file: usize,
        side: DiffSide,
        ix: usize,
    ) -> Option<Range<usize>> {
        let pairs = self.files.get(file)?.pairs();
        self.fold_anchors
            .get(file)?
            .iter()
            .find(|(pair, _)| {
                let pair = pairs[*pair];
                match side {
                    DiffSide::Original => pair.original() == Some(ix),
                    DiffSide::Modified => pair.modified() == Some(ix),
                }
            })
            .map(|(_, level)| level.clone())
    }

    /// The line-number column under the pointer, by file, side and line.
    pub(crate) fn hovered_gutter(&self) -> Option<(usize, DiffSide, usize)> {
        self.hovered_gutter
    }

    /// Records the pointer entering or leaving a line number.
    pub(crate) fn hover_gutter(
        &mut self,
        gutter: (usize, DiffSide, usize),
        hovered: bool,
        cx: &mut Context<Self>,
    ) {
        let hovered_gutter = if hovered {
            Some(gutter)
        } else if self.hovered_gutter == Some(gutter) {
            None
        } else {
            return;
        };
        if self.hovered_gutter != hovered_gutter {
            self.hovered_gutter = hovered_gutter;
            cx.notify();
        }
    }

    /// Replaces ranges covering whole unchanged ranges, as expanding
    /// everything records, with the levels they expand, so one level can
    /// fold again on its own.
    fn explicit_levels(&mut self, file: usize) -> Vec<FoldSegment> {
        let segments = fold_segments(
            &self.files[file],
            self.context_lines,
            self.min_collapsed_lines,
        );
        let expanded = &self.expanded[file];
        let explicit = segments
            .iter()
            .flat_map(|segment| segment.open_levels(expanded).cloned().collect::<Vec<_>>())
            .collect();
        self.expanded[file] = explicit;
        segments
    }

    /// Folds an expanded nested level again from its anchor; deeper levels
    /// keep their state.
    pub(crate) fn collapse_fold(
        &mut self,
        file: usize,
        level: Range<usize>,
        cx: &mut Context<Self>,
    ) {
        let depth = self.fold_depth(file, &level);
        if self.fold_level(file, level.clone()) {
            self.report_scroll(false, cx);
            self.emit_fold_changed(file, &level, depth, false, cx);
            cx.notify();
        }
    }

    /// The index of nested level `level` in its unchanged range, outermost
    /// first; 0 without nested folds.
    fn fold_depth(&self, file: usize, level: &Range<usize>) -> usize {
        if !self.nested_folds {
            return 0;
        }
        fold_segments(
            &self.files[file],
            self.context_lines,
            self.min_collapsed_lines,
        )
        .iter()
        .find_map(|segment| segment.levels.iter().position(|range| range == level))
        .unwrap_or(0)
    }

    fn emit_fold_changed(
        &self,
        file: usize,
        pairs: &Range<usize>,
        level: usize,
        expanded: bool,
        cx: &mut Context<Self>,
    ) {
        let document = &self.files[file];
        let Some((side, ixs)) = [DiffSide::Modified, DiffSide::Original]
            .into_iter()
            .find_map(|side| Some((side, pair_lines(document, pairs, side)?)))
        else {
            return;
        };
        cx.emit(DiffEvent::FoldChanged {
            lines: DiffLineRange::new(
                document.path().clone(),
                side,
                document.line_number(side, ixs.start),
                document.line_number(side, ixs.end - 1),
            ),
            level,
            expanded,
        });
    }

    /// The pair showing a source line, by file.
    fn line_pair(&self, position: &DiffLinePosition) -> Option<(usize, usize)> {
        let file = self.file_ix(position.path())?;
        let document = &self.files[file];
        let ix = document.line_index(position.side(), position.line())?;
        let pair = document
            .pairs()
            .iter()
            .position(|pair| match position.side() {
                DiffSide::Original => pair.original() == Some(ix),
                DiffSide::Modified => pair.modified() == Some(ix),
            })?;
        Some((file, pair))
    }

    /// Expands the collapsed fold hiding `position` by one nested level, as
    /// clicking it does, without emitting a user event. Returns whether a
    /// fold expanded; a line outside every collapsed fold changes nothing.
    pub fn expand_fold_at(&mut self, position: &DiffLinePosition, cx: &mut Context<Self>) -> bool {
        let Some(row) = self.source_row(position) else {
            return false;
        };
        let DisplayRow::Fold { file, pairs } = self.rows[row].clone() else {
            return false;
        };
        self.reveal(file, pairs, FoldExpansion::All);
        self.report_scroll(true, cx);
        cx.notify();
        true
    }

    /// Folds again nested level `level` of the unchanged range holding
    /// `position`, where 0 is the outermost, as its anchor does, without
    /// emitting a user event; deeper levels keep their state. Returns whether
    /// the level folded; a level that is not expanded changes nothing.
    pub fn collapse_fold_level_at(
        &mut self,
        position: &DiffLinePosition,
        level: usize,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((file, pair)) = self.line_pair(position) else {
            return false;
        };
        let segments = fold_segments(
            &self.files[file],
            self.context_lines,
            self.min_collapsed_lines,
        );
        let Some(range) = segments
            .iter()
            .find(|segment| segment.range.contains(&pair))
            .and_then(|segment| segment.open_levels(&self.expanded[file]).nth(level))
            .cloned()
        else {
            return false;
        };
        self.fold_level(file, range);
        self.report_scroll(true, cx);
        cx.notify();
        true
    }

    fn fold_level(&mut self, file: usize, level: Range<usize>) -> bool {
        if file >= self.files.len() {
            return false;
        }
        self.explicit_levels(file);
        self.expanded[file].retain(|expanded| *expanded != level);
        self.rebuild_at_anchor();
        true
    }

    /// Folds again the innermost expanded nested level holding `position`.
    /// Returns whether a level folded; a line outside every expanded level
    /// changes nothing.
    pub fn collapse_fold_at(
        &mut self,
        position: &DiffLinePosition,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(file) = self.file_ix(position.path()) else {
            return false;
        };
        let document = &self.files[file];
        let Some(ix) = document
            .lines(position.side())
            .iter()
            .position(|line| line.line_number() == position.line())
        else {
            return false;
        };
        let Some(pair) = document
            .pairs()
            .iter()
            .position(|pair| match position.side() {
                DiffSide::Original => pair.original() == Some(ix),
                DiffSide::Modified => pair.modified() == Some(ix),
            })
        else {
            return false;
        };
        let segments = fold_segments(document, self.context_lines, self.min_collapsed_lines);
        let Some(level) = segments.iter().find_map(|segment| {
            segment
                .open_levels(&self.expanded[file])
                .filter(|level| level.contains(&pair))
                .last()
                .cloned()
        }) else {
            return false;
        };
        self.fold_level(file, level);
        self.report_scroll(true, cx);
        cx.notify();
        true
    }

    /// What the nested folds of the file at `path` look like, to carry over
    /// to a new reading of it; `None` without nested folds.
    pub fn fold_memory(&self, path: &str) -> Option<DiffFoldMemory> {
        if !self.nested_folds {
            return None;
        }
        let file = self.file_ix(path)?;
        let document = &self.files[file];
        let mut memory = DiffFoldMemory {
            expanded: Vec::new(),
            collapsed: Vec::new(),
        };
        for segment in fold_segments(document, self.context_lines, self.min_collapsed_lines) {
            let expanded = &self.expanded[file];
            if let Some(level) = segment.open_levels(expanded).next() {
                memory.expanded.extend(side_lines(document, level));
            }
            if let Some(level) = segment.folded_level(expanded) {
                memory.collapsed.extend(side_lines(document, level));
            }
        }
        Some(memory)
    }

    /// Expands the nested levels of the file at `path` that `memory`, taken
    /// from an earlier reading, had expanded: a level within a remembered
    /// folded range folds, one within a remembered expanded range on both
    /// sides expands, and the rest fold by default.
    pub fn restore_folds(&mut self, path: &str, memory: &DiffFoldMemory, cx: &mut Context<Self>) {
        let Some(file) = self.file_ix(path) else {
            return;
        };
        self.expanded[file] = self.levels_to_restore(file, memory);
        self.rebuild_at_anchor();
        self.report_scroll(true, cx);
        cx.notify();
    }

    /// The nested levels of the file at `file` that `memory` expands.
    fn levels_to_restore(&self, file: usize, memory: &DiffFoldMemory) -> Vec<Range<usize>> {
        let document = &self.files[file];
        let mut expanded = Vec::new();
        for segment in fold_segments(document, self.context_lines, self.min_collapsed_lines) {
            for level in &segment.levels {
                match side_lines(document, level) {
                    Some(lines) if memory.expands(&lines) => expanded.push(level.clone()),
                    _ => break,
                }
            }
        }
        expanded
    }

    /// The nested fold under the pointer, by file and first pair.
    pub(crate) fn hovered_fold(&self) -> Option<(usize, usize)> {
        self.hovered_fold
    }

    /// Records the pointer entering or leaving a nested fold's column.
    pub(crate) fn hover_fold(
        &mut self,
        fold: (usize, usize),
        hovered: bool,
        cx: &mut Context<Self>,
    ) {
        let hovered_fold = if hovered {
            Some(fold)
        } else if self.hovered_fold == Some(fold) {
            None
        } else {
            return;
        };
        if self.hovered_fold != hovered_fold {
            self.hovered_fold = hovered_fold;
            cx.notify();
        }
    }

    /// Reveals part or all of a collapsed unchanged range from its fold row.
    pub(crate) fn expand_fold(
        &mut self,
        file: usize,
        pairs: Range<usize>,
        expansion: FoldExpansion,
        cx: &mut Context<Self>,
    ) {
        if file >= self.files.len() {
            return;
        }
        let depth = self.fold_depth(file, &pairs);
        let revealed = self.reveal(file, pairs, expansion);
        self.report_scroll(false, cx);
        self.emit_fold_changed(file, &revealed, depth, true, cx);
        cx.notify();
    }

    /// Reveals part or all of a collapsed range; returns the pairs revealed.
    fn reveal(
        &mut self,
        file: usize,
        pairs: Range<usize>,
        expansion: FoldExpansion,
    ) -> Range<usize> {
        let lines = self.expansion_lines;
        let revealed = match expansion {
            FoldExpansion::All => pairs,
            FoldExpansion::Up => pairs.end.saturating_sub(lines).max(pairs.start)..pairs.end,
            FoldExpansion::Down => pairs.start..(pairs.start + lines).min(pairs.end),
        };
        if let Some(expanded) = self.expanded.get_mut(file) {
            expanded.push(revealed.clone());
            self.rebuild_at_anchor();
        }
        revealed
    }

    /// Resolves a conflict from its heading and reports the user's change.
    pub(crate) fn choose_conflict(
        &mut self,
        file: usize,
        ix: usize,
        resolution: Option<DiffConflictResolution>,
        cx: &mut Context<Self>,
    ) {
        let path = self.files[file].path().clone();
        self.set_resolution(&path, ix, resolution, false, cx);
        cx.emit(DiffEvent::ConflictResolved(path, ix));
    }

    /// Toggles a file from its header and reports the user's change.
    pub(crate) fn toggle_file_collapsed(&mut self, file: usize, cx: &mut Context<Self>) {
        let path = self.files[file].path().clone();
        let collapsed = !self.collapsed.contains(&path);
        self.collapse_file(&path, collapsed, false, cx);
        cx.emit(if collapsed {
            DiffEvent::FileCollapsed(path)
        } else {
            DiffEvent::FileExpanded(path)
        });
    }

    /// Starts a line-number selection gesture, extending the current anchor in
    /// the same file when `extend` is set.
    pub(crate) fn begin_line_selection(
        &mut self,
        position: DiffLinePosition,
        extend: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.line_index(&position).is_none() {
            return;
        }
        let anchor = self
            .selection_anchor
            .clone()
            .filter(|anchor| extend && self.can_extend(anchor, &position))
            .unwrap_or_else(|| position.clone());
        TextSelection::clear(window, cx);
        window.focus(&self.focus, cx);
        self.selecting = true;
        cx.emit(DiffEvent::SelectionStarted(range_between(
            &anchor, &position,
        )));
        self.select_user_range(anchor, position, cx);
    }

    /// Extends an active line-number gesture to `position` in the same file.
    pub(crate) fn drag_line_selection(
        &mut self,
        position: DiffLinePosition,
        cx: &mut Context<Self>,
    ) {
        let Some(anchor) = self.selection_anchor.clone() else {
            return;
        };
        if !self.selecting
            || !self.can_extend(&anchor, &position)
            || self.selection_cursor.as_ref() == Some(&position)
            || self.line_index(&position).is_none()
        {
            return;
        }
        self.select_user_range(anchor, position, cx);
    }

    /// Extends an active line-number gesture to a row under the pointer, which
    /// carries one position per side it shows: the anchor's side first.
    pub(crate) fn drag_line_selection_over(
        &mut self,
        positions: &[DiffLinePosition],
        cx: &mut Context<Self>,
    ) {
        let Some(anchor) = self.selection_anchor.as_ref().filter(|_| self.selecting) else {
            return;
        };
        let target = positions
            .iter()
            .find(|position| position.side() == anchor.side())
            .or_else(|| positions.first());
        if let Some(position) = target.cloned() {
            self.drag_line_selection(position, cx);
        }
    }

    /// Whether a selection anchored at `anchor` may extend to `position`:
    /// within one file, and across sides only in Unified mode, whose rows
    /// follow patch order.
    fn can_extend(&self, anchor: &DiffLinePosition, position: &DiffLinePosition) -> bool {
        anchor.path() == position.path()
            && (anchor.side() == position.side() || self.mode == DiffMode::Unified)
    }

    /// Finishes an active line-number gesture.
    pub(crate) fn end_line_selection(&mut self, cx: &mut Context<Self>) {
        if !std::mem::take(&mut self.selecting) {
            return;
        }
        if let Some(range) = self.selected_lines.clone() {
            cx.emit(DiffEvent::SelectionEnded(range));
        }
    }

    /// Selects one line, or extends to it, as a complete gesture.
    #[cfg(test)]
    pub(crate) fn click_line(
        &mut self,
        position: DiffLinePosition,
        extend: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.begin_line_selection(position, extend, window, cx);
        self.end_line_selection(cx);
    }

    pub(crate) fn keyboard_select(
        &mut self,
        direction: isize,
        extend: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((file, side)) = self.active_side(cx) else {
            return;
        };
        let count = self.files[file].lines_count(side);
        let ix = self
            .selection_cursor
            .as_ref()
            .filter(|position| {
                position.side() == side && self.file_ix(position.path()) == Some(file)
            })
            .and_then(|position| self.line_index(position))
            .map(|ix| ix.saturating_add_signed(direction).min(count - 1))
            .unwrap_or(0);
        let position = self.position(file, side, ix);
        let anchor = self
            .selection_anchor
            .clone()
            .filter(|anchor| extend && anchor.path() == position.path())
            .unwrap_or_else(|| position.clone());
        TextSelection::clear(window, cx);
        window.focus(&self.focus, cx);
        let range = self.select_user_range(anchor, position.clone(), cx);
        cx.emit(DiffEvent::SelectionEnded(range));
        if let Some(row) = self.expand_line(&position) {
            self.list.scroll_to_reveal_item(row);
        }
    }

    pub(crate) fn select_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((file, side)) = self.active_side(cx) else {
            return;
        };
        let count = self.files[file].lines_count(side);
        TextSelection::clear(window, cx);
        window.focus(&self.focus, cx);
        let range = self.select_user_range(
            self.position(file, side, 0),
            self.position(file, side, count - 1),
            cx,
        );
        cx.emit(DiffEvent::SelectionEnded(range));
    }

    /// The selected lines, resolved for membership tests.
    pub(crate) fn selected_span(&self) -> Option<SelectedLines> {
        let range = self.selected_lines.as_ref()?;
        let file = self.file_ix(range.path())?;
        if range.is_single_side() {
            let (start, end) = (
                range.start().min(range.end()),
                range.start().max(range.end()),
            );
            return Some(SelectedLines::Side {
                file,
                side: range.side(),
                lines: start..end + 1,
            });
        }
        let document = &self.files[file];
        // A trailing empty line is not in the patch; it stands at the patch's end.
        let patch_ix = |side, line| {
            let ix = document.line_index(side, line)?;
            Some(
                document
                    .patch_ix(side, ix)
                    .unwrap_or_else(|| document.patch_lines().len().saturating_sub(1)),
            )
        };
        let start = patch_ix(range.side(), range.start())?;
        let end = patch_ix(range.end_side(), range.end())?;
        Some(SelectedLines::Patch {
            file,
            patch: start.min(end)..start.max(end) + 1,
        })
    }

    /// Records the window that renders this state, for clearing its text selection.
    pub(crate) fn set_window(&mut self, window: WindowId) {
        self.window = Some(window);
    }

    /// Updates width and row-height measurement when fonts or layout change.
    /// Returns whether content width must be measured again.
    pub(crate) fn update_layout(&mut self, key: LayoutKey, row_height: Pixels) -> bool {
        if self.layout.as_ref() == Some(&key) {
            return false;
        }
        if self.layout.is_some() {
            self.list.remeasure();
        }
        self.layout = Some(key);
        self.row_height = Some(row_height);
        self.apply_row_height_hint();
        true
    }

    /// Re-measures rows whose annotations were added, removed or replaced.
    /// Visible rows are re-measured every frame, so content changes inside an
    /// annotation need no notification.
    pub(crate) fn sync_annotations(&mut self, annotations: &[DiffAnnotation]) {
        let current = annotations
            .iter()
            .map(|annotation| {
                (
                    annotation.position().cloned(),
                    annotation.path().clone(),
                    annotation.id().clone(),
                )
            })
            .collect::<HashSet<_>>();
        if current == self.annotations {
            return;
        }
        let rows = current
            .symmetric_difference(&self.annotations)
            .filter_map(|(position, path, _)| match position {
                Some(position) => self.source_row(position),
                None => self
                    .file_ix(path)
                    .and_then(|file| self.header_rows.get(file).copied()),
            })
            .collect::<Vec<_>>();
        for row in rows {
            self.list.remeasure_items(row..row + 1);
        }
        self.annotations = current;
    }

    pub(crate) fn position(&self, file: usize, side: DiffSide, ix: usize) -> DiffLinePosition {
        let document = &self.files[file];
        DiffLinePosition::new(
            document.path().clone(),
            side,
            document.line_number(side, ix),
        )
    }

    fn file_ix(&self, path: &str) -> Option<usize> {
        self.file_ixs.get(path).copied()
    }

    fn line_index(&self, position: &DiffLinePosition) -> Option<usize> {
        self.files[self.file_ix(position.path())?].line_index(position.side(), position.line())
    }

    /// Clips a range to supplied lines, normalizing a single-side range.
    fn clip_range(&self, range: &DiffLineRange) -> Option<DiffLineRange> {
        let file = &self.files[self.file_ix(range.path())?];
        let first_at_or_after = |side: DiffSide, line: usize| {
            let lines = file.lines(side);
            lines
                .get(lines.partition_point(|source| source.line_number() < line))
                .map(|source| source.line_number())
        };
        let last_at_or_before = |side: DiffSide, line: usize| {
            let lines = file.lines(side);
            lines
                .partition_point(|source| source.line_number() <= line)
                .checked_sub(1)
                .map(|ix| lines[ix].line_number())
        };
        if range.is_single_side() {
            let (start, end) = (
                range.start().min(range.end()),
                range.start().max(range.end()),
            );
            let start = first_at_or_after(range.side(), start)?;
            let end = last_at_or_before(range.side(), end)?;
            return (start <= end)
                .then(|| DiffLineRange::new(range.path().clone(), range.side(), start, end));
        }
        let start = first_at_or_after(range.side(), range.start())
            .or_else(|| last_at_or_before(range.side(), range.start()))?;
        let end = last_at_or_before(range.end_side(), range.end())
            .or_else(|| first_at_or_after(range.end_side(), range.end()))?;
        Some(
            DiffLineRange::new(range.path().clone(), range.side(), start, end)
                .with_end_side(range.end_side()),
        )
    }

    fn selection_is_local(&self, cx: &App) -> bool {
        let entity = Some(self.selection.entity_id());
        self.selection
            .snapshot(cx)
            .is_some_and(|snapshot| snapshot.anchor().entity_id() == entity)
    }

    /// The file and side that keyboard selection and Select All act on.
    fn active_side(&self, cx: &App) -> Option<(usize, DiffSide)> {
        let (file, side) = self
            .selection_cursor
            .as_ref()
            .and_then(|cursor| Some((self.file_ix(cursor.path())?, Some(cursor.side()))))
            .filter(|_| self.selected_lines.is_some())
            .or_else(|| {
                super::selection::selected_source_range(&self.selection, cx)
                    .map(|(file, side, _)| (file, Some(side)))
            })
            .or_else(|| {
                let top = self.list.logical_scroll_top().item_ix;
                self.rows.get(top).map(|row| (row.file(), None))
            })?;
        let document = self.files.get(file)?;
        let side = side.unwrap_or(if document.lines_count(DiffSide::Modified) > 0 {
            DiffSide::Modified
        } else {
            DiffSide::Original
        });
        (document.lines_count(side) > 0).then_some((file, side))
    }

    fn expand_line(&mut self, position: &DiffLinePosition) -> Option<usize> {
        // Nested folds reveal one level at a time, at most three.
        for _ in 0..3 {
            let row = self.source_row(position)?;
            let Some(DisplayRow::Fold { file, pairs }) = self.rows.get(row) else {
                break;
            };
            let (file, pairs) = (*file, pairs.clone());
            self.expanded[file].push(pairs);
            self.rebuild_at_anchor();
        }
        self.source_row(position)
    }

    /// Selects from `anchor` to `cursor` in one file and reports a change.
    fn select_user_range(
        &mut self,
        anchor: DiffLinePosition,
        cursor: DiffLinePosition,
        cx: &mut Context<Self>,
    ) -> DiffLineRange {
        let range = range_between(&anchor, &cursor);
        let changed = self.selected_lines.as_ref() != Some(&range);
        self.selected_lines = Some(range.clone());
        self.selection_anchor = Some(anchor);
        self.selection_cursor = Some(cursor);
        self.selection.set_local_selection(true, cx);
        if changed {
            cx.emit(DiffEvent::SelectionChanged(Some(range.clone())));
        }
        cx.notify();
        range
    }

    fn move_change(&mut self, forward: bool, cx: &mut Context<Self>) {
        let top = self.list.logical_scroll_top().item_ix;
        let groups = &self.change_rows;
        let target = if forward {
            // Scrolled to the end, the list clamps any later change below the
            // top, so the top never passes it and the key would stop there.
            // The last row's bounds answer even when the rows above the
            // viewport were never measured, as after a jump to the end.
            let at_end = self
                .list
                .item_count()
                .checked_sub(1)
                .and_then(|last| self.list.bounds_for_item(last))
                .is_some_and(|last| last.bottom() <= self.list.viewport_bounds().bottom());
            groups
                .get(groups.partition_point(|ix| *ix <= top))
                .copied()
                .filter(|_| !at_end)
                .or(groups.first().copied())
        } else {
            groups
                .partition_point(|ix| *ix < top)
                .checked_sub(1)
                .and_then(|ix| groups.get(ix))
                .copied()
                .or(groups.last().copied())
        };
        if let Some(ix) = target {
            self.list.scroll_to(ListOffset {
                item_ix: ix,
                offset_in_item: px(0.),
            });
            self.report_scroll(true, cx);
            cx.notify();
        }
    }

    /// Both sides' line numbers shown by a code or fold row; a fold row
    /// stands for its first pair.
    fn row_lines(&self, ix: usize) -> Option<(Option<usize>, Option<usize>)> {
        let (file, original, modified) = match self.rows.get(ix)? {
            DisplayRow::Code {
                file,
                original,
                modified,
                ..
            } => (*file, *original, *modified),
            DisplayRow::Fold { file, pairs } => {
                let pair = self.files[*file].pairs().get(pairs.start)?;
                (*file, pair.original(), pair.modified())
            }
            _ => return None,
        };
        let document = &self.files[file];
        Some((
            original.map(|ix| document.line_number(DiffSide::Original, ix)),
            modified.map(|ix| document.line_number(DiffSide::Modified, ix)),
        ))
    }

    /// The row showing `line` on `side`, or the next supplied line's, or the
    /// last line's; a line inside a collapsed range maps to its fold row.
    fn nearest_source_row(&self, file: usize, side: DiffSide, line: usize) -> Option<usize> {
        let lines = self.files[file].lines(side);
        let rows = self.file_rows.get(file)?;
        let rows = match side {
            DiffSide::Original => &rows.original,
            DiffSide::Modified => &rows.modified,
        };
        let ix = lines
            .partition_point(|source| source.line_number() < line)
            .min(lines.len().checked_sub(1)?);
        rows.get(ix).copied().flatten()
    }

    /// Whether the changed group starting at `start` runs through `row`.
    fn group_holds(&self, start: usize, row: usize) -> bool {
        let file = self.rows[start].file();
        (start..=row).all(|ix| {
            matches!(self.rows[ix], DisplayRow::Code { changed: true, .. })
                && self.rows[ix].file() == file
        })
    }

    /// The source line shown by a row, looking past headers within its file.
    fn row_position(&self, ix: usize) -> Option<DiffLinePosition> {
        let row = self.rows.get(ix)?;
        let file = row.file();
        let pair_position = |original: Option<usize>, modified: Option<usize>| {
            modified
                .map(|ix| self.position(file, DiffSide::Modified, ix))
                .or_else(|| original.map(|ix| self.position(file, DiffSide::Original, ix)))
        };
        match row {
            DisplayRow::Code {
                original, modified, ..
            } => pair_position(*original, *modified),
            DisplayRow::Fold { pairs, .. } => self.files[file]
                .pairs()
                .get(pairs.start)
                .and_then(|pair| pair_position(pair.original(), pair.modified())),
            DisplayRow::File(_)
            | DisplayRow::Notice(_)
            | DisplayRow::Hunk { .. }
            | DisplayRow::Conflict { .. } => self
                .rows
                .get(ix + 1)
                .filter(|next| next.file() == file)
                .and_then(|_| self.row_position(ix + 1)),
        }
    }

    pub(crate) fn source_row(&self, position: &DiffLinePosition) -> Option<usize> {
        let rows = self.file_rows.get(self.file_ix(position.path())?)?;
        let rows = match position.side() {
            DiffSide::Original => &rows.original,
            DiffSide::Modified => &rows.modified,
        };
        rows.get(self.line_index(position)?).copied().flatten()
    }

    fn reveal_line(&self, position: &DiffLinePosition) {
        if let Some(item_ix) = self.source_row(position) {
            self.list.scroll_to(ListOffset {
                item_ix,
                offset_in_item: px(0.),
            });
        }
    }

    /// Rebuilds rows and restores the source line at the top of the viewport.
    fn rebuild_at_anchor(&mut self) {
        let anchor = self.row_position(self.list.logical_scroll_top().item_ix);
        self.rebuild(false);
        if let Some(anchor) = anchor {
            self.reveal_line(&anchor);
        }
    }

    /// Projects rows. Without `reset`, only the changed middle is spliced so
    /// measured heights of unchanged rows survive disclosure changes.
    fn rebuild(&mut self, reset: bool) {
        self.fold_anchors = self.project_fold_anchors();
        let rows = self.project_rows();
        self.file_rows = source_rows(&self.files, &rows);
        self.change_rows = change_rows(&self.files, &rows, &self.file_rows);
        self.header_rows = rows
            .iter()
            .enumerate()
            .filter_map(|(ix, row)| matches!(row, DisplayRow::File(_)).then_some(ix))
            .collect();
        if reset {
            self.list.reset(rows.len());
        } else {
            let old = &self.rows;
            let prefix = old.iter().zip(&rows).take_while(|(a, b)| a == b).count();
            let suffix = old
                .iter()
                .rev()
                .zip(rows.iter().rev())
                .take(old.len().min(rows.len()) - prefix)
                .take_while(|(a, b)| a == b)
                .count();
            self.list
                .splice(prefix..old.len() - suffix, rows.len() - prefix - suffix);
        }
        self.rows = Rc::new(rows);
        self.apply_row_height_hint();
    }

    fn project_rows(&self) -> Vec<DisplayRow> {
        let mut rows = Vec::new();
        for (ix, file) in self.files.iter().enumerate() {
            rows.push(DisplayRow::File(ix));
            if self.collapsed.contains(file.path()) {
                continue;
            }
            if file.pairs().is_empty() {
                rows.push(DisplayRow::Notice(ix));
            } else if file.status() == DiffFileStatus::Unchanged && file.marks().is_empty() {
                rows.extend((0..file.pairs().len()).map(|line| DisplayRow::Code {
                    file: ix,
                    original: None,
                    modified: Some(line),
                    changed: false,
                }));
            } else if file.status() == DiffFileStatus::Conflicted {
                let resolutions = (0..file.conflicts().len())
                    .map(|conflict| {
                        self.resolutions
                            .get(&(file.path().clone(), conflict))
                            .copied()
                    })
                    .collect::<Vec<_>>();
                let visible = visible_pairs(
                    file,
                    self.context_lines,
                    self.min_collapsed_lines,
                    self.nested_folds,
                    &self.expanded[ix],
                );
                project_conflicts(&mut rows, ix, file, &visible, &resolutions);
            } else {
                let visible = visible_pairs(
                    file,
                    self.context_lines,
                    self.min_collapsed_lines,
                    self.nested_folds,
                    &self.expanded[ix],
                );
                project_file(&mut rows, ix, file, self.mode, &visible);
            }
        }
        rows
    }

    /// Applies the row-height hint again once the list has laid out at a new
    /// width. Returns whether it did, so the frame must be laid out again.
    ///
    /// A list that lays out at a new width forgets every row height, hints
    /// included, which happens on its first layout too. The patch then
    /// measures only the rows rendered so far, and scrolling stops once the
    /// last of them reaches the bottom of the viewport. Call this after the
    /// list's prepaint, so the hint is back before the next wheel event.
    pub(crate) fn keep_row_height_hint(&mut self) -> bool {
        let width = self.list.viewport_bounds().size.width;
        if self.row_height.is_none() || self.hinted_width == Some(width) {
            return false;
        }
        self.hinted_width = Some(width);
        self.apply_row_height_hint();
        true
    }

    /// Gives unmeasured rows a code-row height so the scrollbar is sized for
    /// the whole patch before every row has been rendered.
    fn apply_row_height_hint(&self) {
        if let Some(height) = self.row_height {
            let _ = self.list.clone().with_uniform_item_height(height);
        }
    }

    /// Discards prepared emphasis after files or options change.
    fn reset_presentation(&mut self) {
        self.presentations = vec![None; self.files.len()];
        self.presentation_generation += 1;
        self.preparing = None;
        self._presentation = Task::ready(());
    }

    /// Prepares syntax and inline emphasis for files that lack it, one file at
    /// a time on the background executor, reusing highlighters per language.
    /// Starts on first render, so builders applied after `new` take effect.
    pub(crate) fn ensure_presentation(&mut self, cx: &mut Context<Self>) {
        let generation = self.presentation_generation;
        if self.preparing == Some(generation) {
            return;
        }
        let pending = self
            .presentations
            .iter()
            .enumerate()
            .filter(|(_, presentation)| presentation.is_none())
            .map(|(ix, _)| (ix, self.files[ix].clone()))
            .collect::<Vec<_>>();
        if pending.is_empty() {
            return;
        }
        let options = self.presentation_options;
        let custom = self.syntax_highlighter.clone();
        self.preparing = Some(generation);
        self._presentation = cx.spawn(async move |this, cx| {
            let mut highlighters = Some(SyntaxHighlighters::default());
            for (ix, file) in pending {
                let mut moved = highlighters.take();
                let custom = custom.clone();
                let (presentation, returned) = cx
                    .background_spawn(async move {
                        let presentation = FilePresentation::prepare(
                            &file,
                            options,
                            moved.get_or_insert_default(),
                            custom.as_ref(),
                        );
                        (presentation, moved)
                    })
                    .await;
                highlighters = returned;
                let current = this.update(cx, |state, cx| {
                    if state.presentation_generation != generation {
                        return false;
                    }
                    if let Some(slot) = state.presentations.get_mut(ix) {
                        *slot = Some(Arc::new(presentation));
                    }
                    cx.notify();
                    true
                });
                if !matches!(current, Ok(true)) {
                    return;
                }
            }
        });
    }
}

/// The range from `anchor` to `cursor`, normalized when both are on one side.
fn range_between(anchor: &DiffLinePosition, cursor: &DiffLinePosition) -> DiffLineRange {
    if anchor.side() == cursor.side() {
        DiffLineRange::new(
            cursor.path().clone(),
            cursor.side(),
            anchor.line().min(cursor.line()),
            anchor.line().max(cursor.line()),
        )
    } else {
        DiffLineRange::new(
            cursor.path().clone(),
            anchor.side(),
            anchor.line(),
            cursor.line(),
        )
        .with_end_side(cursor.side())
    }
}

fn file_ixs(files: &[DiffFile]) -> HashMap<SharedString, usize> {
    let mut ixs = HashMap::with_capacity(files.len());
    for (ix, file) in files.iter().enumerate() {
        ixs.entry(file.path().clone()).or_insert(ix);
    }
    ixs
}

/// Every source line maps to its code row or the disclosure hiding it; lines
/// of a collapsed file have no row. Disjoint folds visit each pair once, so
/// building the maps is linear.
fn source_rows(files: &[DiffFile], rows: &[DisplayRow]) -> Vec<FileRows> {
    let mut file_rows = files
        .iter()
        .map(|file| FileRows {
            original: vec![None; file.lines_count(DiffSide::Original)],
            modified: vec![None; file.lines_count(DiffSide::Modified)],
        })
        .collect::<Vec<_>>();
    for (row_ix, row) in rows.iter().enumerate() {
        let mut map = |file: usize, original: Option<usize>, modified: Option<usize>| {
            if let Some(line) = original {
                file_rows[file].original[line] = Some(row_ix);
            }
            if let Some(line) = modified {
                file_rows[file].modified[line] = Some(row_ix);
            }
        };
        match row {
            DisplayRow::Code {
                file,
                original,
                modified,
                ..
            } => map(*file, *original, *modified),
            DisplayRow::Fold { file, pairs } => {
                for pair in &files[*file].pairs()[pairs.clone()] {
                    map(*file, pair.original(), pair.modified());
                }
            }
            DisplayRow::File(_)
            | DisplayRow::Notice(_)
            | DisplayRow::Hunk { .. }
            | DisplayRow::Conflict { .. } => {}
        }
    }
    file_rows
}

/// The first row of each change: of each run of changed rows, or in a marked
/// document, of each changed mark, where an empty mark stops at the line
/// after its boundary, or at the last line after the end.
fn change_rows(files: &[DiffFile], rows: &[DisplayRow], file_rows: &[FileRows]) -> Vec<usize> {
    let changed = |row: &DisplayRow| {
        matches!(row, DisplayRow::Code { changed: true, .. })
            && files[row.file()].marks().is_empty()
    };
    let mut groups = rows
        .iter()
        .enumerate()
        .filter_map(|(ix, row)| {
            (changed(row)
                && (ix == 0 || !changed(&rows[ix - 1]) || rows[ix - 1].file() != row.file()))
            .then_some(ix)
        })
        .collect::<Vec<_>>();
    for (document, rows) in files.iter().zip(file_rows) {
        let last = rows.modified.len().saturating_sub(1);
        groups.extend(
            document
                .marks()
                .stops()
                .iter()
                .filter_map(|stop| rows.modified.get((*stop).min(last)).copied().flatten()),
        );
    }
    groups.sort_unstable();
    groups.dedup();
    groups
}

const SIDE_BIT: u64 = 1 << 40;
const OFFSET_MASK: u64 = SIDE_BIT - 1;

/// Packs a source offset into a selection key, ordered by file, side and offset.
pub(crate) fn encode_key(file: usize, side: DiffSide, offset: usize) -> u64 {
    ((file as u64) << 41)
        | if side == DiffSide::Modified {
            SIDE_BIT
        } else {
            0
        }
        | (offset as u64 & OFFSET_MASK)
}
pub(crate) fn decode_key(key: u64) -> (usize, DiffSide, usize) {
    (
        (key >> 41) as usize,
        if key & SIDE_BIT == 0 {
            DiffSide::Original
        } else {
            DiffSide::Modified
        },
        (key & OFFSET_MASK) as usize,
    )
}

/// The end of the hunk containing each pair; a fixture without hunks is one.
fn hunk_ends(document: &DiffFile) -> Vec<usize> {
    let pairs = document.pairs();
    let mut hunk_end = vec![pairs.len(); pairs.len()];
    for hunk in document.hunks() {
        hunk_end[hunk.pairs()].fill(hunk.pairs().end);
    }
    hunk_end
}

/// Whether a collapsed fragment must end before each pair, and at the end,
/// because a mark lies on the boundary there.
fn fold_breaks(document: &DiffFile) -> Vec<bool> {
    let mut breaks = vec![false; document.pairs().len() + 1];
    for &at in document.marks().breaks() {
        if let Some(slot) = breaks.get_mut(at) {
            *slot = true;
        }
    }
    breaks
}

/// Which pairs show as code: changes with their context, expanded ranges,
/// and collapsed ranges shorter than `min_collapsed_lines`. Nested folds
/// hide only the outermost level of each range not yet expanded.
fn visible_pairs(
    document: &DiffFile,
    context: Option<usize>,
    min_collapsed_lines: usize,
    nested: bool,
    expanded: &[Range<usize>],
) -> Vec<bool> {
    if nested {
        return nested_visible_pairs(document, context, min_collapsed_lines, expanded);
    }
    let pairs = document.pairs();
    let hunks = document.hunks();
    let mut hunk_end = vec![pairs.len(); pairs.len()];
    let mut hunk_start = vec![0; pairs.len()];
    for hunk in hunks {
        hunk_start[hunk.pairs()].fill(hunk.pairs().start);
        hunk_end[hunk.pairs()].fill(hunk.pairs().end);
    }
    // Interval boundaries avoid repeatedly filling overlapping context windows.
    // Projection remains linear in source lines plus the number of disclosures.
    let mut boundaries = vec![0isize; pairs.len() + 1];
    let breaks = fold_breaks(document);
    if let Some(context) = context {
        let mut ix = 0;
        while ix < pairs.len() {
            if !document.fold_kept(ix) {
                ix += 1;
                continue;
            }
            let start = ix;
            while ix < pairs.len() && ix < hunk_end[start] && document.fold_kept(ix) {
                ix += 1;
            }
            boundaries[start.saturating_sub(context).max(hunk_start[start])] += 1;
            boundaries[ix.saturating_add(context).min(hunk_end[start])] -= 1;
        }
        // A boundary between two lines keeps context on both sides, like an
        // empty change. Marks exist only on whole documents, without hunks.
        for &at in document.marks().breaks() {
            boundaries[at.saturating_sub(context)] += 1;
            boundaries[at.saturating_add(context).min(pairs.len())] -= 1;
        }
    } else {
        boundaries[0] += 1;
        boundaries[pairs.len()] -= 1;
    }
    for range in expanded {
        let start = range.start.min(pairs.len());
        let end = range.end.min(pairs.len());
        if start < end {
            boundaries[start] += 1;
            boundaries[end] -= 1;
        }
    }
    let mut active = 0;
    let mut visible = boundaries[..pairs.len()]
        .iter()
        .map(|boundary| {
            active += boundary;
            active > 0
        })
        .collect::<Vec<_>>();
    // A disclosure shorter than the threshold would hide almost nothing.
    let mut ix = 0;
    while ix < pairs.len() {
        if visible[ix] {
            ix += 1;
            continue;
        }
        let start = ix;
        while ix < pairs.len()
            && ix < hunk_end[start]
            && !visible[ix]
            && (ix == start || !breaks[ix])
        {
            ix += 1;
        }
        if ix - start < min_collapsed_lines {
            visible[start..ix].fill(true);
        }
    }
    visible
}

/// The nested fold levels of the unchanged pairs `range` within a hunk,
/// outermost first.
///
/// Level `k` leaves `context << k` lines beside each change; an edge at the
/// hunk's start or end leaves none. A level hiding fewer than
/// `min_collapsed_lines` lines does not exist, and equal levels are one.
#[cfg(test)]
pub(crate) fn fold_levels(
    range: Range<usize>,
    hunk: Range<usize>,
    context: usize,
    min_collapsed_lines: usize,
) -> Vec<Range<usize>> {
    let edges = [range.start == hunk.start, range.end == hunk.end];
    edge_fold_levels(range, edges, context, min_collapsed_lines)
}

/// Like [`fold_levels`], with whether each end of `range` is an edge that
/// leaves no context, rather than a change.
fn edge_fold_levels(
    range: Range<usize>,
    edges: [bool; 2],
    context: usize,
    min_collapsed_lines: usize,
) -> Vec<Range<usize>> {
    let mut levels: Vec<Range<usize>> = Vec::new();
    for level in 0..3 {
        let shift = context << level;
        let start = if edges[0] {
            range.start
        } else {
            range.start.saturating_add(shift)
        };
        let end = if edges[1] {
            range.end
        } else {
            range.end.saturating_sub(shift)
        };
        if end < start.saturating_add(min_collapsed_lines) {
            break;
        }
        if levels.last() != Some(&(start..end)) {
            levels.push(start..end);
        }
    }
    levels
}

/// One unchanged range of a file with its nested levels, outermost first.
#[derive(Clone, Debug)]
pub(crate) struct FoldSegment {
    range: Range<usize>,
    levels: Vec<Range<usize>>,
}

impl FoldSegment {
    /// Whether `level` is expanded: `expanded` holds exactly its range, or a
    /// range covering the whole unchanged range.
    fn revealed(&self, level: &Range<usize>, expanded: &[Range<usize>]) -> bool {
        expanded.iter().any(|expanded| {
            expanded == level
                || (expanded.start <= self.range.start && self.range.end <= expanded.end)
        })
    }

    /// The expanded levels from the outermost in, up to the first folded one.
    fn open_levels<'a>(
        &'a self,
        expanded: &'a [Range<usize>],
    ) -> impl Iterator<Item = &'a Range<usize>> + 'a {
        self.levels
            .iter()
            .take_while(move |level| self.revealed(level, expanded))
    }

    /// The outermost level not yet expanded, which hides as one fold.
    fn folded_level(&self, expanded: &[Range<usize>]) -> Option<&Range<usize>> {
        self.levels
            .iter()
            .find(|level| !self.revealed(level, expanded))
    }
}

/// Every unchanged range of `document` with nested levels, in order;
/// `None` context folds nothing.
pub(crate) fn fold_segments(
    document: &DiffFile,
    context: Option<usize>,
    min_collapsed_lines: usize,
) -> Vec<FoldSegment> {
    let pairs = document.pairs();
    let Some(context) = context else {
        return Vec::new();
    };
    let mut hunk_bounds = vec![0..pairs.len(); pairs.len()];
    for hunk in document.hunks() {
        hunk_bounds[hunk.pairs()].fill(hunk.pairs());
    }
    let breaks = fold_breaks(document);
    let mut segments = Vec::new();
    let mut ix = 0;
    while ix < pairs.len() {
        if document.fold_kept(ix) {
            ix += 1;
            continue;
        }
        let hunk = hunk_bounds[ix].clone();
        let start = ix;
        while ix < hunk.end && !document.fold_kept(ix) && (ix == start || !breaks[ix]) {
            ix += 1;
        }
        // A boundary between lines is a change of no lines, not an edge.
        let edges = [
            start == hunk.start && !breaks[start],
            ix == hunk.end && !breaks[ix],
        ];
        let levels = edge_fold_levels(start..ix, edges, context, min_collapsed_lines);
        if !levels.is_empty() {
            segments.push(FoldSegment {
                range: start..ix,
                levels,
            });
        }
    }
    segments
}

/// Visibility with nested folds: in each unchanged range, the first level
/// not yet expanded hides and everything outside it shows.
fn nested_visible_pairs(
    document: &DiffFile,
    context: Option<usize>,
    min_collapsed_lines: usize,
    expanded: &[Range<usize>],
) -> Vec<bool> {
    let mut visible = vec![true; document.pairs().len()];
    for segment in fold_segments(document, context, min_collapsed_lines) {
        if let Some(level) = segment.folded_level(expanded) {
            visible[level.clone()].fill(false);
        }
    }
    visible
}

/// The zero-based line indices a run of pairs covers on `side`, if any.
fn pair_lines(document: &DiffFile, pairs: &Range<usize>, side: DiffSide) -> Option<Range<usize>> {
    let pairs = &document.pairs()[pairs.clone()];
    let line = |pair: &super::document::LinePair| match side {
        DiffSide::Original => pair.original(),
        DiffSide::Modified => pair.modified(),
    };
    let first = pairs.iter().find_map(line)?;
    let last = pairs.iter().rev().find_map(line)?;
    Some(first..last + 1)
}

/// A collapsed fold at least partly in the viewport, from
/// [`DiffState::visible_folds`].
#[derive(Clone, Debug, PartialEq)]
pub struct DiffVisibleFold {
    path: SharedString,
    lines: [Option<Range<usize>>; 2],
    level: usize,
    y: Pixels,
}

impl DiffVisibleFold {
    /// The [`super::DiffFile::path`] of the file the fold is in.
    pub fn path(&self) -> &SharedString {
        &self.path
    }
    /// The one-based source lines the fold hides on `side`, with an
    /// exclusive end; `None` when it hides none there.
    pub fn lines(&self, side: DiffSide) -> Option<&Range<usize>> {
        self.lines[side as usize].as_ref()
    }
    /// How many expanded levels hold the fold: 0 for an outermost fold.
    pub fn level(&self) -> usize {
        self.level
    }
    /// The top of the fold row relative to the viewport's top.
    pub fn y(&self) -> Pixels {
        self.y
    }
}

/// The line ranges a run of pairs covers on each side, one-based with an
/// exclusive end; `None` when a pair lacks a side.
fn side_lines(document: &DiffFile, pairs: &Range<usize>) -> Option<[Range<usize>; 2]> {
    let first = document.pairs().get(pairs.start)?;
    let last = document.pairs().get(pairs.end.checked_sub(1)?)?;
    let lines = |side: DiffSide, first: Option<usize>, last: Option<usize>| {
        Some(document.line_number(side, first?)..document.line_number(side, last?) + 1)
    };
    let original = lines(DiffSide::Original, first.original(), last.original());
    let modified = lines(DiffSide::Modified, first.modified(), last.modified());
    // A whole document has its lines on the modified side only; both sides
    // are the same lines.
    match (original, modified) {
        (Some(original), Some(modified)) => Some([original, modified]),
        (None, Some(lines)) | (Some(lines), None) => Some([lines.clone(), lines]),
        (None, None) => None,
    }
}

/// A run of a document's lines that a new reading replaced, for
/// [`DiffState::replace_file`]: the lines `old` of the earlier reading became
/// `new_len` lines. Lines are zero-based indices with an exclusive end, as in
/// [`super::DiffMark`]; an empty `old` inserts before line `old.start`.
///
/// Edits of one replacement are sorted and do not overlap.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffLineEdit {
    old: Range<usize>,
    new_len: usize,
}

impl DiffLineEdit {
    pub fn new(old: Range<usize>, new_len: usize) -> Self {
        Self { old, new_len }
    }
}

/// Where the 1-based `line` of the earlier reading starts in the new one: a
/// line an edit replaced moves to the start of what replaced it.
fn map_line_start(line: usize, edits: &[DiffLineEdit]) -> usize {
    map_line(line, edits, false)
}

/// Where the 1-based `line` of the earlier reading ends in the new one: a
/// line an edit replaced moves to the end of what replaced it.
fn map_line_end(line: usize, edits: &[DiffLineEdit]) -> usize {
    map_line(line, edits, true)
}

fn map_line(line: usize, edits: &[DiffLineEdit], end: bool) -> usize {
    let ix = line.saturating_sub(1);
    let mut shift: isize = 0;
    for edit in edits {
        if ix < edit.old.start {
            break;
        }
        let new_start = (edit.old.start as isize + shift) as usize;
        if ix < edit.old.end {
            return if end {
                (new_start + edit.new_len).max(1)
            } else {
                new_start + 1
            };
        }
        shift += edit.new_len as isize - edit.old.len() as isize;
    }
    (ix as isize + shift) as usize + 1
}

/// The 1-based, end-exclusive line ranges of both sides in the new reading,
/// or `None` when an edit touches them.
fn map_line_pair(lines: &[Range<usize>; 2], edits: &[DiffLineEdit]) -> Option<[Range<usize>; 2]> {
    let map = |range: &Range<usize>| {
        let touched = edits.iter().any(|edit| {
            let (start, end) = (range.start - 1, range.end - 1);
            if edit.old.is_empty() {
                start < edit.old.start && edit.old.start < end
            } else {
                start < edit.old.end && edit.old.start < end
            }
        });
        (!touched).then(|| map_line_start(range.start, edits)..map_line_start(range.end, edits))
    };
    Some([map(&lines[0])?, map(&lines[1])?])
}

/// The pairs of `document` showing exactly the 1-based, end-exclusive `lines`
/// on both sides.
fn pairs_of_lines(document: &DiffFile, lines: &[Range<usize>; 2]) -> Option<Range<usize>> {
    let pairs = document.pairs();
    let start = pairs.iter().position(|pair| {
        pair.modified()
            .is_some_and(|ix| document.line_number(DiffSide::Modified, ix) == lines[1].start)
    })?;
    let end = start + lines[1].len();
    let range = start..end;
    (end <= pairs.len() && side_lines(document, &range).as_ref() == Some(lines)).then_some(range)
}

/// What a file's nested folds looked like, to carry over to a new reading
/// of it with [`DiffState::restore_folds`]. Taken by [`DiffState::fold_memory`].
///
/// For each unchanged range it keeps the line ranges of the outermost
/// expanded level and of the outermost folded one, on both sides.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffFoldMemory {
    expanded: Vec<[Range<usize>; 2]>,
    collapsed: Vec<[Range<usize>; 2]>,
}

impl DiffFoldMemory {
    /// The same folds in a new reading whose lines moved as `edits` say;
    /// ranges an edit touches are forgotten.
    fn mapped(&self, edits: &[DiffLineEdit]) -> Self {
        let map = |ranges: &[[Range<usize>; 2]]| {
            ranges
                .iter()
                .filter_map(|lines| map_line_pair(lines, edits))
                .collect()
        };
        Self {
            expanded: map(&self.expanded),
            collapsed: map(&self.collapsed),
        }
    }

    /// Whether a level covering `lines` stays expanded: it lies within a
    /// remembered folded level on neither side and within a remembered
    /// expanded level on both. Any doubt keeps the default, folded.
    fn expands(&self, lines: &[Range<usize>; 2]) -> bool {
        let within = |ranges: &[[Range<usize>; 2]], side: usize| {
            ranges.iter().any(|range| {
                range[side].start <= lines[side].start && lines[side].end <= range[side].end
            })
        };
        (0..2).all(|side| !within(&self.collapsed, side) && within(&self.expanded, side))
    }
}

fn project_file(
    rows: &mut Vec<DisplayRow>,
    file: usize,
    document: &DiffFile,
    mode: DiffMode,
    visible: &[bool],
) {
    let pairs = document.pairs();
    let hunks = document.hunks();
    let hunk_end = hunk_ends(document);
    let breaks = fold_breaks(document);
    let mut hunk_ix = 0;
    let mut ix = 0;
    while ix < pairs.len() {
        while let Some(hunk) = hunks.get(hunk_ix) {
            if hunk.pairs().start != ix {
                break;
            }
            rows.push(DisplayRow::Hunk {
                file,
                hunk: hunk_ix,
            });
            hunk_ix += 1;
        }
        if !visible[ix] {
            let start = ix;
            while ix < pairs.len()
                && ix < hunk_end[start]
                && !visible[ix]
                && (ix == start || !breaks[ix])
            {
                ix += 1;
            }
            rows.push(DisplayRow::Fold {
                file,
                pairs: start..ix,
            });
        } else if mode == DiffMode::Unified && pairs[ix].is_changed() {
            let start = ix;
            while ix < pairs.len() && ix < hunk_end[start] && pairs[ix].is_changed() {
                ix += 1;
            }
            for pair in &pairs[start..ix] {
                if let Some(original) = pair.original() {
                    rows.push(DisplayRow::Code {
                        file,
                        original: Some(original),
                        modified: None,
                        changed: true,
                    });
                }
            }
            for pair in &pairs[start..ix] {
                if let Some(modified) = pair.modified() {
                    rows.push(DisplayRow::Code {
                        file,
                        original: None,
                        modified: Some(modified),
                        changed: true,
                    });
                }
            }
        } else {
            let pair = pairs[ix];
            rows.push(DisplayRow::Code {
                file,
                original: pair.original(),
                modified: pair.modified(),
                changed: document.pair_changed(ix),
            });
            ix += 1;
        }
    }
}

/// Projects a conflicted working file: shared lines fold like context, and
/// each conflict shows its parts, or only the kept lines once resolved.
fn project_conflicts(
    rows: &mut Vec<DisplayRow>,
    file: usize,
    document: &DiffFile,
    visible: &[bool],
    resolutions: &[Option<DiffConflictResolution>],
) {
    // Each line of a conflicted file is its own pair.
    let code = |line: usize, changed: bool| DisplayRow::Code {
        file,
        original: None,
        modified: Some(line),
        changed,
    };
    let conflicts = document.conflicts();
    let mut next = 0;
    let mut ix = 0;
    while ix < visible.len() {
        if let Some(conflict) = conflicts.get(next)
            && conflict.source_lines().start == ix
        {
            match resolutions[next] {
                None => {
                    for part in [
                        ConflictPart::Current,
                        ConflictPart::Base,
                        ConflictPart::Incoming,
                    ] {
                        if let Some(lines) = conflict.part(part) {
                            rows.push(DisplayRow::Conflict {
                                file,
                                conflict: next,
                                part,
                            });
                            rows.extend(lines.map(|line| code(line, true)));
                        }
                    }
                }
                Some(resolution) => {
                    rows.push(DisplayRow::Conflict {
                        file,
                        conflict: next,
                        part: ConflictPart::Current,
                    });
                    for lines in conflict.kept(resolution) {
                        rows.extend(lines.map(|line| code(line, false)));
                    }
                }
            }
            ix = conflict.source_lines().end;
            next += 1;
            continue;
        }
        if visible[ix] {
            rows.push(code(ix, false));
            ix += 1;
            continue;
        }
        let start = ix;
        while ix < visible.len() && !visible[ix] {
            ix += 1;
        }
        rows.push(DisplayRow::Fold {
            file,
            pairs: start..ix,
        });
    }
}
