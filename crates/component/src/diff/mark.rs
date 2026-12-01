use std::ops::Range;

use gpui::Hsla;

/// A range of a whole document's lines that the application marks, such as
/// one block of a comparison the application computes itself. Applied with
/// [`super::DiffFile::with_marks`] to a file from
/// [`super::DiffFile::unchanged`].
///
/// Lines are zero-based indices with an exclusive end. An empty range marks
/// the boundary before line `start`, or after the last line when `start` is
/// the line count.
#[derive(Clone, Debug, PartialEq)]
pub struct DiffMark {
    lines: Range<usize>,
    color: Option<Hsla>,
    changed: bool,
    fold_boundary: bool,
    outline: bool,
    /// Emphasized byte ranges of the mark's lines, by line.
    emphasis: Vec<(usize, Vec<Range<usize>>)>,
}

impl DiffMark {
    /// Marks the lines of `lines`, uncolored and not counted as a change.
    pub fn new(lines: Range<usize>) -> Self {
        Self {
            lines,
            color: None,
            changed: false,
            fold_boundary: false,
            outline: false,
            emphasis: Vec::new(),
        }
    }
    /// Colors the mark the way a two-sided diff colors its changes: a tinted
    /// background behind its lines and the change indicator beside them, or a
    /// line between two lines for an empty range.
    pub fn with_color(mut self, color: impl Into<Hsla>) -> Self {
        self.color = Some(color.into());
        self
    }
    /// Counts the mark as a change: it is a stop of
    /// [`super::DiffState::step_change`], and collapsing unchanged fragments
    /// keeps context lines around it.
    pub fn with_changed(mut self, changed: bool) -> Self {
        self.changed = changed;
        self
    }
    /// Makes the mark a boundary of collapsed unchanged fragments, keeping
    /// its lines and their context like a change, without counting it as one.
    pub fn with_fold_boundary(mut self, fold_boundary: bool) -> Self {
        self.fold_boundary = fold_boundary;
        self
    }
    /// Outlines the mark instead of filling it, the way IntelliJ IDEA draws a
    /// resolved change: no background and no emphasis, only a dashed line of
    /// its [color](Self::with_color) along its top and bottom. An empty
    /// outlined mark draws its line between two lines dashed too.
    pub fn with_outline(mut self, outline: bool) -> Self {
        self.outline = outline;
        self
    }
    /// Emphasizes byte ranges of the mark's line `line`, relative to the
    /// line's start, the way a two-sided diff emphasizes changed words; see
    /// [`super::inline_changes_between`] to compare lines as it does. Ranges of a line
    /// outside the mark, past its content or not on character boundaries are
    /// ignored.
    pub fn with_emphasis(
        mut self,
        line: usize,
        ranges: impl IntoIterator<Item = Range<usize>>,
    ) -> Self {
        self.emphasis.push((line, ranges.into_iter().collect()));
        self
    }
    pub fn lines(&self) -> &Range<usize> {
        &self.lines
    }
    /// The color set with [`Self::with_color`].
    pub fn color(&self) -> Option<Hsla> {
        self.color
    }
    pub fn is_changed(&self) -> bool {
        self.changed
    }
    pub fn is_fold_boundary(&self) -> bool {
        self.fold_boundary
    }
    pub fn is_outline(&self) -> bool {
        self.outline
    }

    /// Whether folding keeps the mark's lines and context.
    fn keeps(&self) -> bool {
        self.changed || self.fold_boundary
    }
}

/// A document's marks indexed by line, built once by
/// [`super::DiffFile::with_marks`].
#[derive(Clone, Default)]
pub(crate) struct MarkIndex {
    marks: Vec<DiffMark>,
    /// The last supplied mark covering each line.
    line_marks: Vec<Option<u32>>,
    /// Lines folding keeps, as it keeps changed lines.
    kept: Vec<bool>,
    /// Lines of changed marks.
    changed: Vec<bool>,
    /// Boundaries between lines that unchanged fragments do not fold across,
    /// with context kept on both sides; sorted.
    breaks: Vec<usize>,
    /// Lines drawn between two lines, by the boundary each is drawn at, and
    /// whether each is dashed; sorted.
    gaps: Vec<(usize, Hsla, bool)>,
    /// The first line of each changed mark, or the boundary of an empty one;
    /// sorted.
    stops: Vec<usize>,
    /// Emphasized byte ranges relative to each line's start, by line; sorted.
    emphasis: Vec<(usize, Range<usize>)>,
}

impl MarkIndex {
    /// Indexes `marks` on a document whose lines have the contents `lines`,
    /// without line breaks.
    pub(crate) fn new(marks: Vec<DiffMark>, contents: &[&str]) -> Self {
        let lines = contents.len();
        let mut index = Self {
            line_marks: vec![None; lines],
            kept: vec![false; lines],
            changed: vec![false; lines],
            ..Self::default()
        };
        for (ix, mark) in marks.iter().enumerate() {
            let start = mark.lines.start.min(lines);
            let end = mark.lines.end.clamp(start, lines);
            if start == end {
                if mark.keeps() {
                    index.breaks.push(start);
                }
                if let Some(color) = mark.color {
                    index.gaps.push((start, color, mark.outline));
                }
            } else {
                index.line_marks[start..end].fill(Some(ix as u32));
                if mark.keeps() {
                    index.kept[start..end].fill(true);
                }
                if mark.changed {
                    index.changed[start..end].fill(true);
                }
            }
            if mark.changed {
                index.stops.push(start);
            }
            // An outlined mark draws no emphasis.
            for (line, ranges) in mark.emphasis.iter().filter(|_| !mark.outline) {
                let Some(content) = contents.get(*line).filter(|_| (start..end).contains(line))
                else {
                    continue;
                };
                index.emphasis.extend(
                    ranges
                        .iter()
                        .filter(|range| {
                            range.start < range.end
                                && range.end <= content.len()
                                && content.is_char_boundary(range.start)
                                && content.is_char_boundary(range.end)
                        })
                        .map(|range| (*line, range.clone())),
                );
            }
        }
        index
            .emphasis
            .sort_by_key(|(line, range)| (*line, range.start));
        index.breaks.sort_unstable();
        index.breaks.dedup();
        index.gaps.sort_by_key(|(at, _, _)| *at);
        index.stops.sort_unstable();
        index.stops.dedup();
        index.marks = marks;
        index
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.marks.is_empty()
    }
    pub(crate) fn mark(&self, line: usize) -> Option<&DiffMark> {
        let ix = (*self.line_marks.get(line)?)?;
        self.marks.get(ix as usize)
    }
    pub(crate) fn is_kept(&self, line: usize) -> bool {
        self.kept.get(line).copied().unwrap_or(false)
    }
    pub(crate) fn is_changed(&self, line: usize) -> bool {
        self.changed.get(line).copied().unwrap_or(false)
    }
    pub(crate) fn breaks(&self) -> &[usize] {
        &self.breaks
    }
    pub(crate) fn stops(&self) -> &[usize] {
        &self.stops
    }
    /// The emphasized byte ranges of `line`, relative to its start.
    pub(crate) fn emphasis(&self, line: usize) -> impl Iterator<Item = Range<usize>> + '_ {
        let start = self.emphasis.partition_point(|(at, _)| *at < line);
        self.emphasis[start..]
            .iter()
            .take_while(move |(at, _)| *at == line)
            .map(|(_, range)| range.clone())
    }
    /// The color of the line drawn at the boundary before `line`, and
    /// whether it is dashed.
    pub(crate) fn gap_at(&self, boundary: usize) -> Option<(Hsla, bool)> {
        let at = self.gaps.partition_point(|(at, _, _)| *at < boundary);
        self.gaps
            .get(at)
            .filter(|(at, _, _)| *at == boundary)
            .map(|(_, color, dashed)| (*color, *dashed))
    }
}
