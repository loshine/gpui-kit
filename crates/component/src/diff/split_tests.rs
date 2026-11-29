use gpui::{
    AppContext as _, Bounds, Context, Entity, IntoElement, ParentElement as _, Pixels, Render,
    Styled as _, TestAppContext, VisualTestContext, Window, div, point, px,
};

use super::{Diff, DiffMode, DiffState, document::fixture};

struct Host {
    state: Entity<DiffState>,
    width: Pixels,
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .w(self.width)
            .h(px(300.))
            .child(Diff::new(&self.state).size_full())
    }
}

fn draw(cx: &mut VisualTestContext) {
    for _ in 0..3 {
        cx.run_until_parked();
        cx.update(|window, cx| {
            _ = window.draw(cx);
        });
    }
}

/// The first line is short on the left and far wider than a column on the right.
fn open(cx: &mut TestAppContext) -> (Entity<DiffState>, Entity<Host>, &mut VisualTestContext) {
    cx.update(crate::init);
    let long = "x".repeat(400);
    let state = cx.new(|cx| {
        DiffState::new(
            [fixture::modified(
                "file.txt",
                "short\nsame\n",
                &format!("{long}\nsame\n"),
            )],
            cx,
        )
        .with_mode(DiffMode::Split)
    });
    let (host, cx) = cx.add_window_view({
        let state = state.clone();
        move |_, _| Host {
            state,
            width: px(600.),
        }
    });
    draw(cx);
    (state, host, cx)
}

fn bounds(cx: &mut VisualTestContext, selector: &'static str) -> Bounds<Pixels> {
    cx.debug_bounds(selector).expect(selector)
}

fn assert_equal_columns(cx: &mut VisualTestContext) {
    let old = bounds(cx, "split-code-old-0");
    let new = bounds(cx, "split-code-new-0");
    // The columns are equal; the original one gives a pixel to the border
    // between them.
    let difference = (old.size.width - new.size.width).abs();
    assert!(difference <= px(1.), "{old:?} {new:?}");
    assert!(old.right() <= new.left(), "{old:?} {new:?}");
}

#[gpui::test]
fn split_columns_take_half_each_and_clip_long_lines(cx: &mut TestAppContext) {
    let (state, _, cx) = open(cx);
    assert_equal_columns(cx);
    let new = bounds(cx, "split-code-new-0");
    assert!(new.right() <= px(600.), "{new:?}");
    // The long line overflows its column, so the code can scroll sideways,
    // by no more than that overflow.
    let range = cx.update(|_, cx| state.read(cx).horizontal_scroll().max_offset().x);
    assert!(range > px(0.) && range < px(400.) * 8., "{range:?}");
}

#[gpui::test]
fn both_split_columns_scroll_sideways_together(cx: &mut TestAppContext) {
    let (state, _, cx) = open(cx);
    let offsets = |cx: &mut VisualTestContext| {
        ["old", "new"].map(|side| {
            let code = match side {
                "old" => bounds(cx, "split-code-old-0"),
                _ => bounds(cx, "split-code-new-0"),
            };
            let source = match side {
                "old" => bounds(cx, "split-source-old-0"),
                _ => bounds(cx, "split-source-new-0"),
            };
            (code.left(), source.left() - code.left())
        })
    };
    let before = offsets(cx);
    cx.update(|_, cx| {
        state
            .read(cx)
            .horizontal_scroll()
            .set_offset(point(px(-120.), px(0.)))
    });
    draw(cx);
    let after = offsets(cx);
    for (before, after) in before.iter().zip(&after) {
        // The columns stay put and their code moves by the same distance.
        assert_eq!(after.0, before.0);
        assert_eq!(after.1, before.1 - px(120.));
    }
    assert_equal_columns(cx);
}

#[gpui::test]
fn split_columns_stay_equal_when_the_window_narrows(cx: &mut TestAppContext) {
    let (_, host, cx) = open(cx);
    let wide = bounds(cx, "split-code-old-0").size.width;
    host.update(cx, |host, cx| {
        host.width = px(400.);
        cx.notify();
    });
    draw(cx);
    assert_equal_columns(cx);
    assert!(bounds(cx, "split-code-old-0").size.width < wide);
}

#[test]
fn split_columns_have_width_before_the_viewport_is_measured() {
    // The viewport is measured only once the list has painted. Until then
    // the columns fall back to half the estimated code width instead of
    // half of nothing, which drew collapsed columns for one frame.
    let (content, column) = super::split_widths(px(0.), px(800.), px(1.));
    assert_eq!(content, px(800.));
    assert_eq!(column, px(399.5));
    // Once measured, the columns take half the viewport each.
    let (content, column) = super::split_widths(px(600.), px(800.), px(1.));
    assert_eq!(content, px(700.));
    assert_eq!(column, px(299.5));
}

#[gpui::test]
fn a_new_diff_asks_for_a_frame_once_the_viewport_is_measured(cx: &mut TestAppContext) {
    // The first frame lays the columns out against the estimated code width,
    // since the viewport is measured only once the list has painted. A notify
    // while the window draws asks for no frame, so without one requested here
    // the short columns stayed until something else redrew the window.
    cx.update(crate::init);
    let state = cx.new(|cx| {
        DiffState::new([fixture::modified("file.txt", "a\n", "b\n")], cx).with_mode(DiffMode::Split)
    });
    let (_, cx) = cx.add_window_view({
        let state = state.clone();
        move |_, _| Host {
            state,
            width: px(600.),
        }
    });
    cx.run_until_parked();

    assert!(cx.update(|window, cx| window.simulate_next_frame(cx)) > 0);
    cx.update(|window, cx| {
        _ = window.draw(cx);
    });
    assert_equal_columns(cx);
    // The columns now share the viewport, as wide as the window.
    let new = bounds(cx, "split-code-new-0");
    assert!(new.right() > px(550.), "{new:?}");
    // Once laid out against the viewport, the diff asks for no more frames.
    assert_eq!(cx.update(|window, cx| window.simulate_next_frame(cx)), 0);
}

/// Draws its panel as a cached view, as a dock draws its panels. The diff is
/// drawn in a view nested in the panel.
struct CachedHost {
    panel: Entity<Panel>,
}

impl Render for CachedHost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(
            gpui::AnyView::from(self.panel.clone())
                .cached(gpui::StyleRefinement::default().size_full()),
        )
    }
}

struct Panel {
    host: Entity<Host>,
}

impl Render for Panel {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(self.host.clone())
    }
}

#[gpui::test]
fn a_new_diff_in_a_cached_view_lays_out_against_the_viewport(cx: &mut TestAppContext) {
    // A cached view is drawn again from the last frame unless something it
    // read was notified, so the frame asked for once the viewport is measured
    // has to tell the view the diff is drawn in, not only the diff's state.
    cx.update(crate::init);
    let state = cx.new(|cx| {
        DiffState::new([fixture::modified("file.txt", "a\n", "b\n")], cx).with_mode(DiffMode::Split)
    });
    let host = cx.new(|_| Host {
        state: state.clone(),
        width: px(600.),
    });
    let panel = cx.new(|_| Panel { host });
    let (_, cx) = cx.add_window_view(move |_, _| CachedHost { panel });
    cx.run_until_parked();
    for _ in 0..3 {
        cx.update(|window, cx| {
            window.simulate_next_frame(cx);
            _ = window.draw(cx);
        });
        cx.run_until_parked();
    }
    assert_equal_columns(cx);
    let new = bounds(cx, "split-code-new-0");
    assert!(new.right() > px(550.), "{new:?}");
}

#[gpui::test]
fn a_split_column_narrower_than_its_line_numbers_clips_them(cx: &mut TestAppContext) {
    // A column too narrow for its line numbers cuts them off at its edge, as
    // each side's editor does in IDEA, instead of drawing them over the
    // divider and the other column, where they still took presses.
    let (state, host, cx) = open(cx);
    host.update(cx, |host, cx| {
        host.width = px(40.);
        cx.notify();
    });
    draw(cx);
    let column = cx.update(|_, cx| state.read(cx).viewport().width) / 2.;
    let gutter = bounds(cx, "gutter-old-1");
    assert!(gutter.right() > column + px(2.), "{gutter:?} {column:?}");

    let x = column + (gutter.right() - column) / 2.;
    cx.simulate_click(point(x, gutter.center().y), Default::default());
    assert!(
        cx.update(|_, cx| state.read(cx).selected_lines().is_none()),
        "a press outside the original column selected its line"
    );
}
