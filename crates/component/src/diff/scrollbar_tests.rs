//! Which edge the vertical scrollbar runs along.

use gpui::{
    AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render, Styled as _,
    TestAppContext, VisualTestContext, Window, div, px,
};

use super::{Diff, DiffFile, DiffState};
use crate::{Side, scroll::Scrollbar};

struct Host {
    state: Entity<DiffState>,
    side: Option<Side>,
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let diff = Diff::new(&self.state).size_full();
        div().w(px(400.)).h(px(200.)).child(match self.side {
            Some(side) => diff.scrollbar_side(side),
            None => diff,
        })
    }
}

fn open(cx: &mut TestAppContext, side: Option<Side>) -> &mut VisualTestContext {
    cx.update(crate::init);
    let text = (1..=300)
        .map(|line| format!("line {line}\n"))
        .collect::<String>();
    let state = cx.new(|cx| DiffState::new([DiffFile::unchanged("file.txt", &text)], cx));
    let (_, cx) = cx.add_window_view(move |_, _| Host { state, side });
    for _ in 0..3 {
        cx.run_until_parked();
        cx.update(|window, cx| {
            _ = window.draw(cx);
        });
    }
    cx
}

#[gpui::test]
fn the_scrollbar_is_on_the_right_by_default(cx: &mut TestAppContext) {
    for side in [None, Some(Side::Right)] {
        let cx = open(cx, side);
        assert!(cx.debug_bounds("diff-scrollbar-lane").is_none());
        let body = cx.debug_bounds("diff-body").expect("body");
        // Only the one-pixel border is beside the code.
        assert_eq!(body.left(), px(1.));
        assert_eq!(body.right(), px(399.));
    }
}

#[gpui::test]
fn on_the_left_the_scrollbar_takes_its_own_lane(cx: &mut TestAppContext) {
    let cx = open(cx, Some(Side::Left));
    let width = cx.update(|_, cx| Scrollbar::themed_track_width(cx));
    let lane = cx.debug_bounds("diff-scrollbar-lane").expect("lane");
    let body = cx.debug_bounds("diff-body").expect("body");
    assert_eq!(lane.left(), px(1.));
    assert_eq!(lane.size.width, width);
    assert_eq!(lane.size.height, body.size.height);
    // The code starts after the lane, so the scrollbar covers none of it.
    assert_eq!(body.left(), lane.right());
    assert_eq!(body.right(), px(399.));
}
