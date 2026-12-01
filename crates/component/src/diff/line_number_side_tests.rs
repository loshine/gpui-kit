//! Which side of the code the line numbers are on.

use gpui::{
    AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render, Styled as _,
    TestAppContext, VisualTestContext, Window, div, px,
};

use super::{Diff, DiffFile, DiffState};
use crate::Side;

struct Host {
    state: Entity<DiffState>,
    numbers: Option<Side>,
    scrollbar: Side,
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let diff = Diff::new(&self.state)
            .size_full()
            .header_visible(false)
            .scrollbar_side(self.scrollbar);
        div().w(px(400.)).h(px(200.)).child(match self.numbers {
            Some(side) => diff.line_number_side(side),
            None => diff,
        })
    }
}

fn open(
    cx: &mut TestAppContext,
    numbers: Option<Side>,
    scrollbar: Side,
) -> (Entity<DiffState>, &mut VisualTestContext) {
    cx.update(crate::init);
    // Line 3 is far wider than the viewport, so the code scrolls sideways.
    let text = (1..=30)
        .map(|line| {
            if line == 3 {
                format!("{}\n", "wide ".repeat(100))
            } else {
                format!("line {line}\n")
            }
        })
        .collect::<String>();
    let state = cx.new(|cx| DiffState::new([DiffFile::unchanged("file.txt", &text)], cx));
    let host_state = state.clone();
    let (_, cx) = cx.add_window_view(move |_, _| Host {
        state: host_state,
        numbers,
        scrollbar,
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

#[gpui::test]
fn the_numbers_are_on_the_left_by_default(cx: &mut TestAppContext) {
    for numbers in [None, Some(Side::Left)] {
        let (_, cx) = open(cx, numbers, Side::Right);
        let number = cx.debug_bounds("gutter-new-1").expect("number");
        let code = cx.debug_bounds("source-new-0").expect("code");
        assert!(number.right() <= code.left());
    }
}

#[gpui::test]
fn on_the_right_the_numbers_stay_along_the_edge(cx: &mut TestAppContext) {
    let (state, cx) = open(cx, Some(Side::Right), Side::Right);
    let body = cx.debug_bounds("diff-body").expect("body");
    let number = cx.debug_bounds("gutter-new-1").expect("number");
    let code = cx.debug_bounds("source-new-0").expect("code");
    assert!(code.left() < number.left());
    assert!(number.right() <= body.right());
    // Only the row's padding is after them.
    assert!(body.right() - number.right() < px(16.));

    // Scrolled sideways, the numbers stay and the code moves beneath them.
    state.update(cx, |state, cx| state.set_horizontal_offset(px(200.), cx));
    draw(cx);
    let scrolled = cx.debug_bounds("gutter-new-1").expect("number");
    assert_eq!(scrolled, number);
    let code = cx.debug_bounds("source-new-0").expect("code");
    assert!(code.left() < body.left());
}

#[gpui::test]
fn the_numbers_and_a_left_scrollbar_do_not_overlap(cx: &mut TestAppContext) {
    let (_, cx) = open(cx, Some(Side::Right), Side::Left);
    let lane = cx.debug_bounds("diff-scrollbar-lane").expect("lane");
    let body = cx.debug_bounds("diff-body").expect("body");
    let number = cx.debug_bounds("gutter-new-1").expect("number");
    let code = cx.debug_bounds("source-new-0").expect("code");
    assert_eq!(body.left(), lane.right());
    assert!(lane.right() <= code.left());
    assert!(number.right() <= body.right());
    assert!(lane.right() < number.left());
}
