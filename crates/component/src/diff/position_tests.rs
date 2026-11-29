//! Where source lines and folds are in the viewport.

use gpui::{
    AppContext as _, Context, Entity, IntoElement, ListOffset, ParentElement as _, Render,
    Styled as _, TestAppContext, VisualTestContext, Window, div, px,
};

use super::{Diff, DiffFile, DiffLinePosition, DiffMark, DiffSide, DiffState};

const PATH: &str = "merged.txt";

struct Host {
    state: Entity<DiffState>,
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .w(px(400.))
            .h(px(400.))
            .child(Diff::new(&self.state).header_visible(false).size_full())
    }
}

fn draw(cx: &mut VisualTestContext) {
    cx.run_until_parked();
    cx.update(|window, cx| {
        _ = window.draw(cx);
    });
}

/// A 200-line document with a change at line 100, folded around it.
fn open(cx: &mut TestAppContext) -> (Entity<DiffState>, &mut VisualTestContext) {
    cx.update(crate::init);
    let text = (1..=200)
        .map(|line| format!("line {line}\n"))
        .collect::<String>();
    let document =
        DiffFile::unchanged(PATH, &text).with_marks([DiffMark::new(99..100).with_changed(true)]);
    let state = cx.new(|cx| {
        DiffState::new([document], cx)
            .with_context_lines(Some(4))
            .with_nested_folds(true)
    });
    let (_, cx) = cx.add_window_view({
        let state = state.clone();
        move |_, _| Host { state }
    });
    for _ in 0..3 {
        draw(cx);
    }
    (state, cx)
}

fn line(line: usize) -> DiffLinePosition {
    DiffLinePosition::new(PATH, DiffSide::Modified, line)
}

fn line_y(state: &Entity<DiffState>, cx: &mut VisualTestContext, at: usize) -> Option<f32> {
    cx.update(|_, cx| state.read(cx).line_y(&line(at)).map(f32::from))
}

/// The height of a laid out code row, whole pixels.
fn laid_out_height(state: &Entity<DiffState>, cx: &mut VisualTestContext) -> f32 {
    let height = line_y(state, cx, 97).unwrap() - line_y(state, cx, 96).unwrap();
    let hint = cx.update(|_, cx| f32::from(state.read(cx).row_height().unwrap()));
    assert!((height - hint).abs() < 1., "{height} {hint}");
    height
}

#[gpui::test]
fn lines_in_and_out_of_the_viewport(cx: &mut TestAppContext) {
    let (state, cx) = open(cx);
    let height = laid_out_height(&state, cx);
    // The fold before the change is the first row, then lines 96 to 104.
    assert_eq!(line_y(&state, cx, 96), Some(height));
    assert_eq!(line_y(&state, cx, 100), Some(height * 5.));
    // A line inside a fold is at its fold row.
    assert_eq!(line_y(&state, cx, 1), Some(0.));
    assert_eq!(line_y(&state, cx, 50), Some(0.));
    assert_eq!(line_y(&state, cx, 150), Some(height * 10.));
    // Past the viewport, rows follow at the row height.
    state.update(cx, |state, cx| state.expand_unchanged(cx));
    draw(cx);
    assert_eq!(line_y(&state, cx, 1), Some(0.));
    assert_eq!(line_y(&state, cx, 150), Some(height * 149.));
    assert_eq!(line_y(&state, cx, 201), None);
}

#[gpui::test]
fn positions_follow_the_scroll(cx: &mut TestAppContext) {
    let (state, cx) = open(cx);
    state.update(cx, |state, cx| state.expand_unchanged(cx));
    draw(cx);
    let height = laid_out_height(&state, cx);
    cx.update(|_, cx| {
        state.read(cx).list().scroll_to(ListOffset {
            item_ix: 50,
            offset_in_item: px(3.),
        })
    });
    draw(cx);
    // The file's header row is first, without height.
    assert_eq!(line_y(&state, cx, 50), Some(-3.));
    assert_eq!(line_y(&state, cx, 52), Some(height * 2. - 3.));
    // Above the viewport, rows go up at the row height.
    assert_eq!(line_y(&state, cx, 40), Some(-height * 10. - 3.));
    let (visible, viewport) = cx.update(|_, cx| {
        let state = state.read(cx);
        (
            state.visible_lines(PATH, DiffSide::Modified),
            f32::from(state.viewport_bounds().size.height),
        )
    });
    let shown = (0..)
        .take_while(|k| *k as f32 * height - 3. < viewport)
        .count();
    assert_eq!(visible, Some(50..50 + shown));
}

#[gpui::test]
fn visible_lines_and_folds(cx: &mut TestAppContext) {
    let (state, cx) = open(cx);
    let height = laid_out_height(&state, cx);
    let (lines, folds) = cx.update(|_, cx| {
        let state = state.read(cx);
        (
            state.visible_lines(PATH, DiffSide::Modified),
            state.visible_folds(),
        )
    });
    // Both folds and the lines between them fit in the viewport.
    assert_eq!(lines, Some(1..201));
    assert_eq!(folds.len(), 2);
    assert_eq!(folds[0].lines(DiffSide::Modified), Some(&(1..96)));
    assert_eq!(folds[0].lines(DiffSide::Original), None);
    assert_eq!((folds[0].level(), f32::from(folds[0].y())), (0, 0.));
    assert_eq!(folds[1].lines(DiffSide::Modified), Some(&(105..201)));
    assert_eq!(f32::from(folds[1].y()), height * 10.);
    // Expanding the outer level leaves an inner fold one level in.
    state.update(cx, |state, cx| {
        state.expand_fold(0, 0..95, super::state::FoldExpansion::All, cx)
    });
    draw(cx);
    let folds = cx.update(|_, cx| state.read(cx).visible_folds());
    assert_eq!(folds[0].lines(DiffSide::Modified), Some(&(1..92)));
    assert_eq!(folds[0].level(), 1);
}
