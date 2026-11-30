use std::{cell::RefCell, rc::Rc};

use gpui::{
    AppContext as _, Context, Entity, Focusable as _, IntoElement, ParentElement as _, Render,
    ScrollDelta, ScrollEvent, Styled as _, TestAppContext, VisualTestContext, Window, div, point,
    px,
};

use super::{Diff, DiffScrollAnchor, DiffSide, DiffState, document::fixture, state::DisplayRow};

/// Every line changed, so the unified patch is two rows per line.
const LINES: usize = 300;

struct Host {
    state: Entity<DiffState>,
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .w(px(400.))
            .h(px(200.))
            .child(Diff::new(&self.state).size_full())
    }
}

fn draw(cx: &mut VisualTestContext) {
    cx.run_until_parked();
    cx.update(|window, cx| {
        _ = window.draw(cx);
    });
}

fn long_patch(cx: &mut TestAppContext) -> (Entity<DiffState>, &mut VisualTestContext) {
    cx.update(crate::init);
    let original = (0..LINES)
        .map(|ix| format!("old {ix}\n"))
        .collect::<String>();
    let modified = (0..LINES)
        .map(|ix| format!("new {ix}\n"))
        .collect::<String>();
    let state =
        cx.new(|cx| DiffState::new([fixture::modified("long.txt", &original, &modified)], cx));
    let (_, cx) = cx.add_window_view({
        let state = state.clone();
        move |_, _| Host { state }
    });
    // The body records its size on the first paint and lays out again.
    for _ in 0..3 {
        draw(cx);
    }
    (state, cx)
}

#[gpui::test]
fn the_whole_patch_keeps_its_height_after_the_first_layout(cx: &mut TestAppContext) {
    let (state, cx) = long_patch(cx);
    let (max, viewport) = cx.update(|_, cx| {
        let list = state.read(cx).list();
        (
            list.max_offset_for_scrollbar().y,
            list.viewport_bounds().size.height,
        )
    });
    // Rows past the viewport have not been rendered; without their hinted
    // height the patch would read as barely taller than one screen.
    assert!(
        max > viewport * 10.,
        "max offset {max:?} for a {viewport:?} viewport"
    );
}

#[gpui::test]
fn the_wheel_scrolls_past_the_rows_rendered_so_far(cx: &mut TestAppContext) {
    let (state, cx) = long_patch(cx);
    for _ in 0..50 {
        cx.simulate_event(ScrollEvent {
            position: point(px(100.), px(120.)),
            delta: ScrollDelta::Pixels(point(px(0.), px(-40.))),
            ..Default::default()
        });
        draw(cx);
    }
    let top = cx.update(|_, cx| state.read(cx).list().logical_scroll_top().item_ix);
    // 2000 px of wheel travel crosses far more than the first screen of rows.
    assert!(top > 40, "scrolled to row {top}");
}

/// Wraps its lines, so rows are taller than the height the list estimates.
struct WrappedHost {
    state: Entity<DiffState>,
}

impl Render for WrappedHost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .w(px(400.))
            .h(px(200.))
            .child(Diff::new(&self.state).soft_wrap(true).size_full())
    }
}

#[gpui::test]
fn a_mode_switch_at_the_top_keeps_the_file_header_in_view(cx: &mut TestAppContext) {
    cx.update(crate::init);
    let line = |prefix: &str, ix: usize| {
        format!(
            "{prefix} {ix} {}\n",
            "a long line that wraps in the column ".repeat(3)
        )
    };
    let original = (0..40).map(|ix| line("old", ix)).collect::<String>();
    let modified = (0..40).map(|ix| line("new", ix)).collect::<String>();
    let state =
        cx.new(|cx| DiffState::new([fixture::modified("long.txt", &original, &modified)], cx));
    let (_, cx) = cx.add_window_view({
        let state = state.clone();
        move |_, _| WrappedHost { state }
    });
    for _ in 0..3 {
        draw(cx);
    }
    let top =
        |cx: &mut VisualTestContext| cx.update(|_, cx| state.read(cx).list().logical_scroll_top());
    assert_eq!(top(cx).item_ix, 0, "starts at the file header");

    state.update(cx, |state, cx| state.set_mode(super::DiffMode::Split, cx));
    for _ in 0..3 {
        draw(cx);
    }
    let after = top(cx);
    assert_eq!(
        (after.item_ix, after.offset_in_item),
        (0, px(0.)),
        "the file header stays in view"
    );
}

#[cfg(feature = "test-support")]
fn lefts(cx: &mut VisualTestContext, id: gpui::ElementId) -> Vec<gpui::Pixels> {
    cx.update(|window, _| {
        gpui_base::test_support::find_all(window, &[], &id)
            .into_iter()
            .map(|element| element.bounds().left())
            .collect()
    })
}

#[cfg(feature = "test-support")]
#[gpui::test]
fn split_columns_keep_half_the_viewport_beside_a_long_line(cx: &mut TestAppContext) {
    cx.update(crate::init);
    let original = format!("{}\nshared\n", "long ".repeat(200));
    let modified = "short\nshared\n";
    let state = cx.new(|cx| {
        let mut state = DiffState::new([fixture::modified("long.txt", &original, modified)], cx);
        state.set_mode(super::DiffMode::Split, cx);
        state
    });
    let (_, cx) = cx.add_window_view({
        let state = state.clone();
        move |_, _| Host { state }
    });
    for _ in 0..3 {
        draw(cx);
    }
    let gutters = || gpui::ElementId::from(("line", 0usize));
    let sources = || gpui::ElementId::from("source");
    let gutters_before = lefts(cx, gutters());
    let before = lefts(cx, sources());
    assert_eq!(gutters_before.len(), 2, "one gutter per side");
    assert_eq!(before.len(), 4, "two sides of two lines");
    assert!(
        before.iter().all(|left| *left < px(400.)),
        "both columns start inside the 400px viewport: {before:?}"
    );

    cx.simulate_event(ScrollEvent {
        position: point(px(100.), px(60.)),
        delta: ScrollDelta::Pixels(point(px(-200.), px(0.))),
        ..Default::default()
    });
    for _ in 0..2 {
        draw(cx);
    }
    let offset = cx.update(|_, cx| state.read(cx).horizontal_scroll().offset().x);
    assert!(offset < px(0.), "the long line scrolls: {offset:?}");
    assert_eq!(
        lefts(cx, gutters()),
        gutters_before,
        "the columns stay in place"
    );
    let after = lefts(cx, sources());
    assert!(
        after
            .iter()
            .zip(&before)
            .all(|(after, before)| after < before),
        "the code of both columns scrolls: {before:?} -> {after:?}"
    );
}

#[cfg(feature = "test-support")]
#[gpui::test]
fn file_headers_stay_in_the_viewport_under_horizontal_scrolling(cx: &mut TestAppContext) {
    cx.update(crate::init);
    let original = format!("{}\nshared\n", "long ".repeat(200));
    let modified = "short\nshared\n";
    for mode in [super::DiffMode::Unified, super::DiffMode::Split] {
        let state = cx.new(|cx| {
            let mut state =
                DiffState::new([fixture::modified("long.txt", &original, modified)], cx);
            state.set_mode(mode, cx);
            state
        });
        let (_, cx) = cx.add_window_view({
            let state = state.clone();
            move |_, _| Host { state }
        });
        for _ in 0..3 {
            draw(cx);
        }
        let header = |cx: &mut VisualTestContext| {
            cx.update(|window, _| {
                gpui_base::test_support::find(window, &[], &"file-header".into())
                    .expect("the file header is rendered")
                    .bounds()
            })
        };
        let before = header(cx);
        assert!(
            before.left() >= px(0.) && before.right() <= px(400.),
            "{mode:?}: the header fits the 400px viewport: {before:?}"
        );

        cx.simulate_event(ScrollEvent {
            position: point(px(100.), px(60.)),
            delta: ScrollDelta::Pixels(point(px(-200.), px(0.))),
            ..Default::default()
        });
        for _ in 0..2 {
            draw(cx);
        }
        let offset = cx.update(|_, cx| state.read(cx).horizontal_scroll().offset().x);
        assert!(
            offset < px(0.),
            "{mode:?}: the long line scrolls: {offset:?}"
        );
        assert_eq!(header(cx), before, "{mode:?}: the header stays in place");
    }
}

/// Every [`super::DiffEvent::Scrolled`], by whether it was programmatic.
fn scroll_events(
    state: &Entity<DiffState>,
    cx: &mut VisualTestContext,
) -> (Rc<RefCell<Vec<bool>>>, gpui::Subscription) {
    let events = Rc::new(RefCell::new(Vec::new()));
    let subscription = cx.update(|_, cx| {
        let events = events.clone();
        cx.subscribe(state, move |_, event: &super::DiffEvent, _| {
            if let super::DiffEvent::Scrolled { programmatic } = event {
                events.borrow_mut().push(*programmatic);
            }
        })
    });
    (events, subscription)
}

fn take(events: &Rc<RefCell<Vec<bool>>>) -> Vec<bool> {
    std::mem::take(&mut *events.borrow_mut())
}

#[gpui::test]
fn the_wheel_reports_a_user_scroll_and_step_change_a_programmatic_one(cx: &mut TestAppContext) {
    let (state, cx) = long_patch(cx);
    let (events, _subscription) = scroll_events(&state, cx);
    state.update(cx, |state, cx| {
        state.step_change(true, None, cx);
    });
    draw(cx);
    assert_eq!(take(&events), [true]);
    let before = top(&state, cx);
    wheel(cx, 3, -40.);
    assert_ne!(top(&state, cx), before);
    assert_eq!(take(&events), [false, false, false]);
}

#[gpui::test]
fn the_scrollbar_and_the_keyboard_report_user_scrolls(cx: &mut TestAppContext) {
    let (state, cx) = long_patch(cx);
    let (events, _subscription) = scroll_events(&state, cx);
    // What dragging the scrollbar's thumb does to the list.
    cx.update(|_, cx| {
        state
            .read(cx)
            .list()
            .set_offset_from_scrollbar(point(px(0.), px(-500.)))
    });
    draw(cx);
    assert_eq!(take(&events), [false]);
    cx.update(|window, cx| state.read(cx).focus_handle(cx).focus(window, cx));
    for key in ["pagedown", "down", "end", "home"] {
        cx.simulate_keystrokes(key);
        draw(cx);
        assert_eq!(take(&events), [false], "{key}");
    }
    // At either end a key that cannot move the viewport reports nothing.
    for key in ["up", "end", "down", "pagedown"] {
        cx.simulate_keystrokes(key);
        draw(cx);
        let moved = key == "end";
        assert_eq!(take(&events).len(), usize::from(moved), "{key}");
    }
    // Nothing moves without input.
    draw(cx);
    assert!(take(&events).is_empty());
}

#[gpui::test]
fn expanding_a_fold_reports_a_user_scroll(cx: &mut TestAppContext) {
    let original = (1..=300)
        .map(|ix| format!("line {ix}\n"))
        .collect::<String>();
    let modified = original
        .replace("line 1\n", "line 1 changed\n")
        .replace("line 300\n", "line 300 changed\n");
    let (state, cx) = open(cx, &original, &modified);
    let (events, _subscription) = scroll_events(&state, cx);
    // Partly past the fold row, which expanding keeps at the top.
    let fold = cx.update(|_, cx| {
        state
            .read(cx)
            .rows()
            .iter()
            .position(|row| matches!(row, DisplayRow::Fold { .. }))
            .unwrap()
    });
    cx.update(|_, cx| {
        state.read(cx).list().scroll_to(gpui::ListOffset {
            item_ix: fold,
            offset_in_item: px(4.),
        })
    });
    draw(cx);
    take(&events);
    state.update(cx, |state, cx| {
        let DisplayRow::Fold { pairs, .. } = state.rows()[fold].clone() else {
            unreachable!()
        };
        state.expand_fold(0, pairs, super::state::FoldExpansion::All, cx);
    });
    draw(cx);
    assert_eq!(take(&events), [false]);
}

#[gpui::test]
fn a_position_read_and_set_again_stays(cx: &mut TestAppContext) {
    let wide = "x".repeat(200);
    let original = (0..LINES)
        .map(|ix| format!("old {ix} {wide}\n"))
        .collect::<String>();
    let modified = original.replace("old", "new");
    let (state, cx) = open(cx, &original, &modified);
    let (events, _subscription) = scroll_events(&state, cx);
    wheel(cx, 20, -37.);
    state.update(cx, |state, cx| state.set_horizontal_offset(px(30.), cx));
    draw(cx);
    take(&events);
    let (anchor, horizontal) = cx.update(|_, cx| {
        let state = state.read(cx);
        (state.scroll_anchor().unwrap(), state.horizontal_offset())
    });
    assert_eq!(horizontal, px(30.));
    let before = top(&state, cx);
    state.update(cx, |state, cx| {
        state.scroll_to_anchor(&anchor, DiffSide::Modified, cx);
        state.set_horizontal_offset(horizontal, cx);
    });
    draw(cx);
    assert_eq!(top(&state, cx), before);
    // Nothing moved, so nothing is reported.
    assert!(take(&events).is_empty());
    // Elsewhere, both report as programmatic.
    state.update(cx, |state, cx| {
        state.scroll_to_anchor(
            &DiffScrollAnchor {
                modified: Some(3),
                original: Some(3),
                rows_above: 0,
                offset: px(0.),
                ..anchor.clone()
            },
            DiffSide::Modified,
            cx,
        );
        state.set_horizontal_offset(px(0.), cx);
    });
    draw(cx);
    assert_eq!(take(&events), [true, true]);
}

fn open<'a>(
    cx: &'a mut TestAppContext,
    original: &str,
    modified: &str,
) -> (Entity<DiffState>, &'a mut VisualTestContext) {
    cx.update(crate::init);
    let state =
        cx.new(|cx| DiffState::new([fixture::modified("file.txt", original, modified)], cx));
    let (_, cx) = cx.add_window_view({
        let state = state.clone();
        move |_, _| Host { state }
    });
    for _ in 0..3 {
        draw(cx);
    }
    (state, cx)
}

fn wheel(cx: &mut VisualTestContext, times: usize, delta: f32) {
    for _ in 0..times {
        cx.simulate_event(ScrollEvent {
            position: point(px(100.), px(120.)),
            delta: ScrollDelta::Pixels(point(px(0.), px(delta))),
            ..Default::default()
        });
        draw(cx);
    }
}

fn top(state: &Entity<DiffState>, cx: &mut VisualTestContext) -> gpui::ListOffset {
    cx.update(|_, cx| state.read(cx).list().logical_scroll_top())
}

/// Reinstalls the same file, which resets the viewport, then restores `anchor`.
fn reinstall(
    state: &Entity<DiffState>,
    cx: &mut VisualTestContext,
    anchor: &DiffScrollAnchor,
    side: DiffSide,
) {
    state.update(cx, |state, cx| {
        let files = state.files().to_vec();
        state.set_files(files, cx);
        state.scroll_to_anchor(anchor, side, cx);
    });
    draw(cx);
}

#[gpui::test]
fn an_anchor_restores_the_top_row_and_offset_after_set_files(cx: &mut TestAppContext) {
    let (state, cx) = long_patch(cx);
    wheel(cx, 20, -37.);
    let before = top(&state, cx);
    assert!(
        before.item_ix > 0 && before.offset_in_item > px(0.),
        "{before:?}"
    );
    let anchor = cx.update(|_, cx| state.read(cx).scroll_anchor()).unwrap();
    assert_eq!(anchor.rows_above, 0);
    for side in [DiffSide::Original, DiffSide::Modified] {
        reinstall(&state, cx, &anchor, side);
        assert_eq!(top(&state, cx), before, "{side:?}");
    }
}

#[gpui::test]
fn an_anchor_at_the_file_header_keeps_the_header_in_view(cx: &mut TestAppContext) {
    let original = (1..=40)
        .map(|ix| format!("line {ix}\n"))
        .collect::<String>();
    let modified = original.replace("line 2\n", "line 2 changed\n");
    let (state, cx) = open(cx, &original, &modified);
    let anchor = cx.update(|_, cx| state.read(cx).scroll_anchor()).unwrap();
    assert_eq!((anchor.original, anchor.modified), (Some(1), Some(1)));
    assert!(anchor.rows_above > 0, "{anchor:?}");
    reinstall(&state, cx, &anchor, DiffSide::Modified);
    assert_eq!(top(&state, cx).item_ix, 0);
}

#[gpui::test]
fn an_anchor_inside_a_collapsed_range_stops_at_the_fold_row(cx: &mut TestAppContext) {
    let original = (1..=300)
        .map(|ix| format!("line {ix}\n"))
        .collect::<String>();
    let modified = original
        .replace("line 1\n", "line 1 changed\n")
        .replace("line 150\n", "line 150 changed\n")
        .replace("line 300\n", "line 300 changed\n");
    let (state, cx) = open(cx, &original, &modified);
    // Inside the range collapsed between the first two changes.
    let anchor = DiffScrollAnchor {
        path: "file.txt".into(),
        original: Some(75),
        modified: Some(75),
        rows_above: 0,
        offset: px(0.),
    };
    let rows_before = cx.update(|_, cx| state.read(cx).list().item_count());
    state.update(cx, |state, cx| {
        state.scroll_to_anchor(&anchor, DiffSide::Original, cx)
    });
    draw(cx);
    let (rows_after, row) = cx.update(|_, cx| {
        let state = state.read(cx);
        let ix = state.list().logical_scroll_top().item_ix;
        (state.list().item_count(), state.rows().get(ix).cloned())
    });
    // Nothing expanded; the top row is the fold itself.
    assert_eq!(rows_after, rows_before);
    assert!(matches!(row, Some(DisplayRow::Fold { .. })), "{row:?}");
}

/// A host whose width the test changes, as dragging the window edge does.
struct ResizedHost {
    state: Entity<DiffState>,
    width: gpui::Pixels,
}

impl Render for ResizedHost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .w(self.width)
            .h(px(200.))
            .child(Diff::new(&self.state).size_full())
    }
}

/// The height of the vertical thumb painted in the last frame, along the
/// right edge of a diff that ends at `right`.
fn thumb_height(cx: &mut VisualTestContext, right: f32) -> f32 {
    cx.update(|window, _| {
        let scale = window.scale_factor();
        window
            .painted_quads()
            .iter()
            .map(|quad| quad.bounds)
            .filter(|bounds| {
                let left = bounds.origin.x.0 / scale;
                let width = bounds.size.width.0 / scale;
                let height = bounds.size.height.0 / scale;
                left >= right - 20. && left + width <= right && height > 0. && height < 190.
            })
            .map(|bounds| bounds.size.height.0 / scale)
            .fold(f32::INFINITY, f32::min)
    })
}

#[gpui::test]
fn the_thumb_keeps_its_length_in_the_frame_the_width_changes(cx: &mut TestAppContext) {
    cx.update(|cx| {
        crate::init(cx);
        crate::Theme::set_scrollbar_mode(crate::scroll::ScrollbarMode::Always, cx);
    });
    let original = (0..LINES)
        .map(|ix| format!("old {ix}\n"))
        .collect::<String>();
    let modified = (0..LINES)
        .map(|ix| format!("new {ix}\n"))
        .collect::<String>();
    let state =
        cx.new(|cx| DiffState::new([fixture::modified("long.txt", &original, &modified)], cx));
    let (host, cx) = cx.add_window_view(move |_, _| ResizedHost {
        state,
        width: px(400.),
    });
    for _ in 0..3 {
        draw(cx);
    }
    let before = thumb_height(cx, 400.);
    assert!(before.is_finite() && before < 100., "thumb {before}");
    for width in [390., 380., 370.] {
        host.update(cx, |host, cx| {
            host.width = px(width);
            cx.notify();
        });
        // One frame only: the list drops its row heights in this very frame.
        cx.update(|window, cx| {
            _ = window.draw(cx);
        });
        let after = thumb_height(cx, width);
        assert!(
            (after - before).abs() < 1.,
            "thumb {after} at width {width}, {before} before"
        );
    }
}

#[gpui::test]
fn measuring_rows_leaves_the_patch_height_unchanged(cx: &mut TestAppContext) {
    let (state, cx) = long_patch(cx);
    let height = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| {
            let list = state.read(cx).list();
            list.max_offset_for_scrollbar().y + list.viewport_bounds().size.height
        })
    };
    let before = height(cx);
    state.update(cx, |state, _| state.list().scroll_to_end());
    for _ in 0..3 {
        draw(cx);
    }
    // Rows are laid out in whole device pixels; a hint off by a fraction of
    // a pixel grows the patch as rows are measured, so a drag to the end
    // stops short of the last row.
    let after = height(cx);
    assert!(
        (after - before).abs() < px(0.5),
        "{before:?} before the end was measured, {after:?} after"
    );
}
