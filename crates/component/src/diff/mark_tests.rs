//! Marks an application places on a whole document.

use gpui::{AppContext as _, Entity, TestAppContext, hsla};

use super::{
    DiffFile, DiffLinePosition, DiffMark, DiffSide, DiffState,
    state::{DisplayRow, FoldExpansion},
};

const PATH: &str = "merged.txt";

/// A document of `lines` lines, each ending with a line break.
fn text(lines: usize) -> String {
    (1..=lines).map(|line| format!("line {line}\n")).collect()
}

fn state(cx: &mut TestAppContext, document: DiffFile) -> Entity<DiffState> {
    cx.new(|cx| {
        DiffState::new([document], cx)
            .with_context_lines(Some(2))
            .with_min_collapsed_lines(1)
            .with_nested_folds(true)
    })
}

/// The one-based line numbers shown as code, `None` for each fold row, and
/// whether each code row is a change.
fn shown(state: &DiffState) -> Vec<Option<(usize, bool)>> {
    state
        .rows()
        .iter()
        .filter_map(|row| match row {
            DisplayRow::Code {
                modified, changed, ..
            } => modified.map(|ix| Some((ix + 1, *changed))),
            DisplayRow::Fold { .. } => Some(None),
            _ => None,
        })
        .collect()
}

fn line(line: usize) -> DiffLinePosition {
    DiffLinePosition::new(PATH, DiffSide::Modified, line)
}

fn unchanged(lines: std::ops::RangeInclusive<usize>) -> Vec<Option<(usize, bool)>> {
    lines.map(|line| Some((line, false))).collect()
}

#[gpui::test]
fn a_document_without_marks_is_a_whole_unchanged_file(cx: &mut TestAppContext) {
    let state = state(cx, DiffFile::unchanged(PATH, &text(20)).with_marks([]));
    state.read_with(cx, |state, _| {
        assert_eq!(shown(state), unchanged(1..=20));
        assert!(!state.has_change(true, Some(&line(1))));
        assert!(!state.has_change(false, Some(&line(20))));
    });
}

#[gpui::test]
fn changed_marks_keep_context_and_fold_the_rest(cx: &mut TestAppContext) {
    let document =
        DiffFile::unchanged(PATH, &text(20)).with_marks([DiffMark::new(9..11).with_changed(true)]);
    let state = state(cx, document);
    state.read_with(cx, |state, _| {
        let mut expected = vec![None];
        expected.extend(unchanged(8..=9));
        expected.extend([Some((10, true)), Some((11, true))]);
        expected.extend(unchanged(12..=13));
        expected.push(None);
        assert_eq!(shown(state), expected);
    });
}

#[test]
fn an_empty_range_is_drawn_between_two_lines() {
    let color = hsla(0.3, 0.6, 0.5, 1.);
    let document = DiffFile::unchanged(PATH, &text(5)).with_marks([
        DiffMark::new(2..2).with_color(color).with_changed(true),
        DiffMark::new(5..5).with_color(color),
        DiffMark::new(3..4).with_color(color),
    ]);
    let marks = document.marks();
    // Above the third line, and below the last one.
    assert_eq!(marks.gap_at(2), Some((color, false)));
    assert_eq!(marks.gap_at(5), Some((color, false)));
    assert_eq!(marks.gap_at(3), None);
    // An empty range colors no line; a non-empty one colors only its lines.
    assert!((0..5).filter(|ix| marks.mark(*ix).is_some()).eq([3]));
}

#[test]
fn an_outlined_mark_has_dashed_edges_and_no_fill() {
    use super::{MarkEdge, mark_edges, mark_fill};
    let color = hsla(0.3, 0.6, 0.5, 1.);
    let outline = |lines| DiffMark::new(lines).with_color(color).with_outline(true);
    let document = DiffFile::unchanged(PATH, &text(8)).with_marks([
        outline(1..4).with_emphasis(2, [0..4]),
        outline(5..6),
        outline(7..7),
        DiffMark::new(6..7).with_color(color),
    ]);
    let edges = |ix| mark_edges(&document, DiffSide::Modified, ix);
    let edge = |top| MarkEdge {
        color,
        top,
        dashed: true,
    };
    // The first line has the top edge, the last the bottom one, the middle none.
    assert_eq!(edges(1), [edge(true)]);
    assert_eq!(edges(2), []);
    assert_eq!(edges(3), [edge(false)]);
    // A one-line mark has both.
    assert_eq!(edges(5), [edge(true), edge(false)]);
    // An empty outlined mark draws its line dashed.
    assert_eq!(edges(7), [edge(true)]);
    // Only filled marks have a background, and outlined ones no emphasis.
    assert_eq!(mark_fill(&document, DiffSide::Modified, 2), None);
    assert_eq!(mark_fill(&document, DiffSide::Modified, 6), Some(color));
    assert_eq!(document.marks().emphasis(2).count(), 0);
    // The original side of a whole document draws nothing.
    assert!(mark_edges(&document, DiffSide::Original, 1).is_empty());
}

#[gpui::test]
fn an_empty_range_breaks_the_fold_and_keeps_context_on_both_sides(cx: &mut TestAppContext) {
    let document =
        DiffFile::unchanged(PATH, &text(20)).with_marks([DiffMark::new(10..10).with_changed(true)]);
    let state = state(cx, document);
    state.read_with(cx, |state, _| {
        let mut expected = vec![None];
        expected.extend(unchanged(9..=12));
        expected.push(None);
        assert_eq!(shown(state), expected);
    });
    // Expanding the whole fragment on one side leaves the other folded.
    state.update(cx, |state, cx| {
        let pairs = state
            .rows()
            .iter()
            .find_map(|row| match row {
                DisplayRow::Fold { pairs, .. } => Some(pairs.clone()),
                _ => None,
            })
            .unwrap();
        assert_eq!(pairs, 0..8);
        state.expand_fold(0, 0..10, FoldExpansion::All, cx);
    });
    state.read_with(cx, |state, _| {
        let mut expected = unchanged(1..=12);
        expected.push(None);
        assert_eq!(shown(state), expected);
    });
}

#[gpui::test]
fn changed_marks_are_change_stops(cx: &mut TestAppContext) {
    let document = DiffFile::unchanged(PATH, &text(30)).with_marks([
        DiffMark::new(4..6).with_changed(true),
        DiffMark::new(15..15).with_changed(true),
        DiffMark::new(30..30).with_changed(true),
        DiffMark::new(22..23).with_fold_boundary(true),
    ]);
    let state = state(cx, document);
    let steps = state.update(cx, |state, cx| {
        let mut from = line(1);
        let mut steps = Vec::new();
        while let Some(next) = state.step_change(true, Some(&from), cx) {
            steps.push(next.line());
            from = next;
        }
        while let Some(previous) = state.step_change(false, Some(&from), cx) {
            steps.push(previous.line());
            from = previous;
        }
        steps
    });
    // The changed range starts at line 5; the empty range stops at the line
    // after it, and after the end at the last line. The fold boundary is no
    // stop.
    assert_eq!(steps, [5, 16, 30, 16, 5]);
    // Inside a changed range, the previous stop is the one before it.
    state.read_with(cx, |state, _| {
        assert!(!state.has_change(false, Some(&line(6))));
        assert!(state.has_change(false, Some(&line(16))));
    });
}

#[gpui::test]
fn fold_boundaries_only_bound_folds(cx: &mut TestAppContext) {
    let document = DiffFile::unchanged(PATH, &text(20))
        .with_marks([DiffMark::new(9..11).with_fold_boundary(true)]);
    let state = state(cx, document);
    state.read_with(cx, |state, _| {
        let mut expected = vec![None];
        expected.extend(unchanged(8..=13));
        expected.push(None);
        assert_eq!(shown(state), expected);
        assert!(!state.has_change(true, Some(&line(1))));
    });
}

#[gpui::test]
fn without_collapsing_every_line_shows(cx: &mut TestAppContext) {
    let document =
        DiffFile::unchanged(PATH, &text(8)).with_marks([DiffMark::new(3..3).with_changed(true)]);
    let state = cx.new(|cx| DiffState::new([document], cx).with_context_lines(None));
    state.read_with(cx, |state, _| {
        assert_eq!(shown(state), unchanged(1..=8));
        assert!(state.has_change(true, Some(&line(1))));
    });
}

#[test]
fn emphasis_covers_the_given_byte_ranges_of_marked_lines() {
    let text = "alpha\nbeta resolved\nnaïve\ngamma\n";
    let document = DiffFile::unchanged(PATH, text).with_marks([DiffMark::new(1..3)
        .with_changed(true)
        .with_emphasis(1, [5..13, 0..0])
        // Past the content, inside a character and outside the mark.
        .with_emphasis(2, [0..2, 2..3, 4..20])
        .with_emphasis(3, [0..5])]);
    let marks = document.marks();
    assert!(marks.emphasis(1).eq([5..13]));
    assert!(marks.emphasis(2).eq([0..2]));
    assert_eq!(marks.emphasis(3).count(), 0);
    assert_eq!(marks.emphasis(0).count(), 0);
    // Drawn over the same characters on screen.
    let line = &document.lines(DiffSide::Modified)[1];
    assert_eq!(&line.display()[line.display_range(5..13)], "resolved");
}

/// The fold events a state emits.
fn fold_events(
    state: &Entity<DiffState>,
    cx: &mut TestAppContext,
) -> (
    std::rc::Rc<std::cell::RefCell<Vec<(usize, usize, usize, bool)>>>,
    gpui::Subscription,
) {
    let events = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let subscription = cx.update(|cx| {
        let events = events.clone();
        cx.subscribe(state, move |_, event: &super::DiffEvent, _| {
            if let super::DiffEvent::FoldChanged {
                lines,
                level,
                expanded,
            } = event
            {
                assert_eq!(lines.side(), DiffSide::Modified);
                events
                    .borrow_mut()
                    .push((lines.start(), lines.end(), *level, *expanded));
            }
        })
    });
    (events, subscription)
}

fn first_fold(state: &DiffState) -> std::ops::Range<usize> {
    state
        .rows()
        .iter()
        .find_map(|row| match row {
            DisplayRow::Fold { pairs, .. } => Some(pairs.clone()),
            _ => None,
        })
        .unwrap()
}

fn marked(lines: usize, changed: usize) -> DiffFile {
    DiffFile::unchanged(PATH, &text(lines))
        .with_marks([DiffMark::new(changed - 1..changed).with_changed(true)])
}

#[gpui::test]
fn clicking_a_fold_reports_its_lines_and_level(cx: &mut TestAppContext) {
    let state = state(cx, marked(40, 20));
    let (events, _subscription) = fold_events(&state, cx);
    for _ in 0..2 {
        state.update(cx, |state, cx| {
            let pairs = first_fold(state);
            state.expand_fold(0, pairs, FoldExpansion::All, cx);
        });
    }
    // Folding the outer level again from its anchor.
    state.update(cx, |state, cx| state.collapse_fold(0, 0..17, cx));
    assert_eq!(
        *events.borrow(),
        [(1, 17, 0, true), (1, 15, 1, true), (1, 17, 0, false)]
    );
}

#[gpui::test]
fn folding_by_line_matches_clicking_without_user_events(cx: &mut TestAppContext) {
    let clicked = state(cx, marked(40, 20));
    let by_line = state(cx, marked(40, 20));
    let (events, _subscription) = fold_events(&by_line, cx);
    let rows = |state: &Entity<DiffState>, cx: &mut TestAppContext| {
        state.read_with(cx, |state, _| shown(state))
    };
    for _ in 0..2 {
        clicked.update(cx, |state, cx| {
            let pairs = first_fold(state);
            state.expand_fold(0, pairs, FoldExpansion::All, cx);
        });
        by_line.update(cx, |state, cx| assert!(state.expand_fold_at(&line(3), cx)));
        assert_eq!(rows(&clicked, cx), rows(&by_line, cx));
    }
    // A shown line has no fold to expand.
    by_line.update(cx, |state, cx| {
        assert!(!state.expand_fold_at(&line(20), cx))
    });
    // The outer level folds again, though line 3 is in the inner one too.
    clicked.update(cx, |state, cx| state.collapse_fold(0, 0..17, cx));
    by_line.update(cx, |state, cx| {
        assert!(state.collapse_fold_level_at(&line(3), 0, cx));
        assert!(!state.collapse_fold_level_at(&line(3), 0, cx));
    });
    assert_eq!(rows(&clicked, cx), rows(&by_line, cx));
    assert!(events.borrow().is_empty());
}
