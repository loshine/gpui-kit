//! Gutter markers beside the lines of a whole document shown alone.

use gpui::{
    AppContext as _, Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    Render, Styled as _, TestAppContext, VisualTestContext, Window, div, px,
};

use super::{Diff, DiffFile, DiffGutterMarker, DiffLinePosition, DiffMark, DiffSide, DiffState};
use crate::Side;

const PATH: &str = "merged.txt";

struct Host {
    state: Entity<DiffState>,
    numbers: Side,
    columns: usize,
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().w(px(400.)).h(px(200.)).child(
            Diff::new(&self.state)
                .size_full()
                .header_visible(false)
                .line_number_side(self.numbers)
                .gutter_marker_columns(self.columns)
                .gutter_markers(
                    [10, 40].map(|line| DiffGutterMarker::new(("marker", line), position(line))),
                )
                .render_gutter_marker(|marker, _, _| {
                    let line = marker.position().line();
                    div()
                        .id(marker.id().clone())
                        .size_full()
                        .debug_selector(move || format!("marker-{line}"))
                }),
        )
    }
}

fn position(line: usize) -> DiffLinePosition {
    DiffLinePosition::new(PATH, DiffSide::Modified, line)
}

fn open(cx: &mut TestAppContext, numbers: Side) -> (Entity<DiffState>, &mut VisualTestContext) {
    open_with(cx, numbers, 1)
}

fn open_with(
    cx: &mut TestAppContext,
    numbers: Side,
    columns: usize,
) -> (Entity<DiffState>, &mut VisualTestContext) {
    cx.update(crate::init);
    let text = (1..=60)
        .map(|line| format!("line {line}\n"))
        .collect::<String>();
    // Lines 10 and 40 are marked; the lines between and after fold.
    let document = DiffFile::unchanged(PATH, &text).with_marks([
        DiffMark::new(9..10).with_changed(true),
        DiffMark::new(39..40).with_changed(true),
    ]);
    let state = cx.new(|cx| {
        DiffState::new([document], cx)
            .with_context_lines(Some(2))
            .with_nested_folds(true)
    });
    let host_state = state.clone();
    let (_, cx) = cx.add_window_view(move |_, _| Host {
        state: host_state,
        numbers,
        columns,
    });
    draw(cx);
    (state, cx)
}

fn draw(cx: &mut VisualTestContext) {
    for _ in 0..3 {
        cx.run_until_parked();
        cx.update(|window, cx| {
            _ = window.draw(cx);
        });
    }
}

/// Whether the marker of `line` is drawn in the row of that line number.
fn beside(cx: &mut VisualTestContext, line: usize) -> bool {
    let marker = format!("marker-{line}").leak();
    let number = format!("gutter-new-{line}").leak();
    let (Some(marker), Some(number)) = (cx.debug_bounds(marker), cx.debug_bounds(number)) else {
        return false;
    };
    number.top() <= marker.top() && marker.bottom() <= number.bottom()
}

#[gpui::test]
fn markers_follow_their_lines_through_scrolling_and_folds(cx: &mut TestAppContext) {
    for numbers in [Side::Left, Side::Right] {
        let (state, cx) = open(cx, numbers);
        // The lines between the changes are folded, so both are in view.
        assert!(beside(cx, 10));
        assert!(beside(cx, 40));
        // Expanded, line 40 is below the viewport until scrolled to.
        state.update(cx, |state, cx| state.expand_unchanged(cx));
        draw(cx);
        assert!(beside(cx, 10));
        assert!(cx.debug_bounds("marker-40").is_none());
        state.update(cx, |state, cx| state.scroll_to_line(position(40), cx));
        draw(cx);
        assert!(beside(cx, 40));
        assert!(!beside(cx, 10));
        // On the right, the marker sits between the code and the numbers.
        if numbers == Side::Right {
            let marker = cx.debug_bounds("marker-40").unwrap();
            let number = cx.debug_bounds("gutter-new-40").unwrap();
            let code = cx.debug_bounds("source-new-39").unwrap();
            assert!(code.left() < marker.left());
            assert!(marker.right() <= number.left());
        }
    }
}

#[gpui::test]
fn a_marker_in_a_fold_shows_once_the_fold_expands(cx: &mut TestAppContext) {
    cx.update(crate::init);
    let text = (1..=60)
        .map(|line| format!("line {line}\n"))
        .collect::<String>();
    let document =
        DiffFile::unchanged(PATH, &text).with_marks([DiffMark::new(39..40).with_changed(true)]);
    let state = cx.new(|cx| {
        DiffState::new([document], cx)
            .with_context_lines(Some(2))
            .with_nested_folds(true)
    });
    let host_state = state.clone();
    let (_, cx) = cx.add_window_view(move |_, _| Host {
        state: host_state,
        numbers: Side::Left,
        columns: 1,
    });
    draw(cx);
    // Line 10 is folded away above the change at line 40.
    assert!(cx.debug_bounds("marker-10").is_none());
    state.update(cx, |state, cx| {
        state.expand_unchanged(cx);
        state.scroll_to_line(position(10), cx);
    });
    draw(cx);
    assert!(beside(cx, 10));
}

#[gpui::test]
fn the_lane_widens_to_the_given_columns(cx: &mut TestAppContext) {
    let (_, cx) = open_with(cx, Side::Left, 1);
    let one = cx.debug_bounds("marker-10").unwrap();
    let (_, cx) = open_with(cx, Side::Left, 2);
    let two = cx.debug_bounds("marker-10").unwrap();
    assert_eq!(one.size.width, one.size.height);
    assert_eq!(two.size.width, one.size.width * 2.);
    assert!(beside(cx, 10));
}
