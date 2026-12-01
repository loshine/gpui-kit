//! Replacing a document with a new reading of it, keeping folds, selection and
//! scroll position by source line.

use gpui::{AppContext as _, Entity, TestAppContext};

use super::{
    DiffFile, DiffLineEdit, DiffLineRange, DiffMark, DiffSide, DiffState,
    state::{DisplayRow, FoldExpansion},
};

const PATH: &str = "merged.txt";

/// A document whose line 10 became `block` lines, with that block and line
/// 30 (after the block) marked as changes.
fn document(block: usize) -> DiffFile {
    let mut text = String::new();
    for line in 1..=40 {
        if line == 10 {
            for part in 0..block {
                text.push_str(&format!("block {part}\n"));
            }
        } else {
            text.push_str(&format!("line {line}\n"));
        }
    }
    let shift = block - 1;
    DiffFile::unchanged(PATH, &text).with_marks([
        DiffMark::new(9..9 + block).with_changed(true),
        DiffMark::new(29 + shift..30 + shift).with_changed(true),
    ])
}

fn state(cx: &mut TestAppContext, document: DiffFile, nested: bool) -> Entity<DiffState> {
    cx.new(|cx| {
        DiffState::new([document], cx)
            .with_context_lines(Some(2))
            .with_min_collapsed_lines(1)
            .with_nested_folds(nested)
    })
}

/// The one-based line numbers shown as code and `None` for each fold row.
fn shown(state: &DiffState) -> Vec<Option<usize>> {
    state
        .rows()
        .iter()
        .filter_map(|row| match row {
            DisplayRow::Code { modified, .. } => modified.map(|ix| Some(ix + 1)),
            DisplayRow::Fold { .. } => Some(None),
            _ => None,
        })
        .collect()
}

/// Expands the last fold, the one after line 30, once.
fn expand_last_fold(state: &Entity<DiffState>, cx: &mut TestAppContext) {
    state.update(cx, |state, cx| {
        let pairs = state
            .rows()
            .iter()
            .filter_map(|row| match row {
                DisplayRow::Fold { pairs, .. } => Some(pairs.clone()),
                _ => None,
            })
            .next_back()
            .unwrap();
        state.expand_fold(0, pairs, FoldExpansion::All, cx);
    });
}

fn selection(start: usize, end: usize) -> Option<DiffLineRange> {
    Some(DiffLineRange::new(PATH, DiffSide::Modified, start, end))
}

fn replaced_keeps_the_fold_and_selection(nested: bool, cx: &mut TestAppContext) {
    let state = state(cx, document(1), nested);
    expand_last_fold(&state, cx);
    state.update(cx, |state, cx| {
        state.set_selected_lines(selection(20, 21), cx)
    });

    // The same fold expanded on a fresh reading is what replacing should show.
    let expected = self::state(cx, document(3), nested);
    expand_last_fold(&expected, cx);
    let expected = expected.read_with(cx, |state, _| shown(state));

    state.update(cx, |state, cx| {
        state.replace_file(document(3), &[DiffLineEdit::new(9..10, 3)], cx);
    });
    state.read_with(cx, |state, _| {
        assert_eq!(shown(state), expected);
        assert_eq!(state.selected_lines(), selection(22, 23));
    });
}

#[gpui::test]
fn replacing_keeps_an_expanded_nested_fold_and_the_selection(cx: &mut TestAppContext) {
    replaced_keeps_the_fold_and_selection(true, cx);
}

#[gpui::test]
fn replacing_keeps_an_expanded_fold_and_the_selection(cx: &mut TestAppContext) {
    replaced_keeps_the_fold_and_selection(false, cx);
}

#[gpui::test]
fn setting_files_resets_what_replacing_keeps(cx: &mut TestAppContext) {
    let state = state(cx, document(1), true);
    let folded = state.read_with(cx, |state, _| shown(state));
    expand_last_fold(&state, cx);
    state.update(cx, |state, cx| {
        state.set_selected_lines(selection(20, 21), cx);
        state.set_files([document(1)], cx);
    });
    state.read_with(cx, |state, _| {
        assert_eq!(shown(state), folded);
        assert_eq!(state.selected_lines(), None);
    });
}

#[gpui::test]
fn a_selection_inside_an_edit_spans_what_replaced_it(cx: &mut TestAppContext) {
    let state = state(cx, document(3), true);
    state.update(cx, |state, cx| {
        state.set_selected_lines(selection(10, 12), cx);
        // The block of three lines shrinks to one.
        state.replace_file(document(1), &[DiffLineEdit::new(9..12, 1)], cx);
    });
    state.read_with(cx, |state, _| {
        assert_eq!(state.selected_lines(), selection(10, 10));
    });
    // An unknown path changes nothing.
    state.update(cx, |state, cx| {
        state.replace_file(DiffFile::unchanged("other.txt", "x\n"), &[], cx);
    });
    state.read_with(cx, |state, _| {
        assert_eq!(state.files()[0].path().as_ref(), PATH);
        assert_eq!(state.selected_lines(), selection(10, 10));
    });
}

#[gpui::test]
fn the_top_line_stays_at_the_top(cx: &mut TestAppContext) {
    let state = state(cx, document(1), true);
    state.update(cx, |state, cx| {
        state.scroll_to_anchor(
            &super::DiffScrollAnchor {
                path: PATH.into(),
                original: Some(30),
                modified: Some(30),
                rows_above: 0,
                offset: gpui::px(0.),
            },
            DiffSide::Modified,
            cx,
        );
    });
    let before = state.read_with(cx, |state, _| state.scroll_anchor().unwrap().modified);
    state.update(cx, |state, cx| {
        state.replace_file(document(3), &[DiffLineEdit::new(9..10, 3)], cx);
    });
    let after = state.read_with(cx, |state, _| state.scroll_anchor().unwrap().modified);
    assert_eq!(after, before.map(|line| line + 2));
}

/// [`document`] with line 30 no longer a change: the mark stays as a fold
/// boundary, the way an application shows a resolved block.
fn resolved(block: usize) -> Vec<DiffMark> {
    let shift = block - 1;
    vec![
        DiffMark::new(9..9 + block).with_changed(true),
        DiffMark::new(29 + shift..30 + shift).with_fold_boundary(true),
    ]
}

#[gpui::test]
fn setting_marks_keeps_the_text_folds_selection_and_top_line(cx: &mut TestAppContext) {
    for nested in [true, false] {
        let state = state(cx, document(1), nested);
        expand_last_fold(&state, cx);
        state.update(cx, |state, cx| {
            state.set_selected_lines(selection(20, 21), cx);
            state.scroll_to_anchor(
                &super::DiffScrollAnchor {
                    path: PATH.into(),
                    original: Some(20),
                    modified: Some(20),
                    rows_above: 0,
                    offset: gpui::px(0.),
                },
                DiffSide::Modified,
                cx,
            );
        });
        let top = state.read_with(cx, |state, _| state.scroll_anchor().unwrap().modified);
        let text = state.read_with(cx, |state, _| {
            state.files()[0].source(DiffSide::Modified).to_string()
        });

        // The same marks on a fresh reading, with the same fold expanded, is
        // what setting them should show.
        let expected = self::state(cx, document(1).with_marks(resolved(1)), nested);
        expand_last_fold(&expected, cx);
        let expected = expected.read_with(cx, |state, _| shown(state));

        state.update(cx, |state, cx| state.set_marks(PATH, resolved(1), cx));
        state.read_with(cx, |state, _| {
            assert_eq!(shown(state), expected, "nested {nested}");
            assert_eq!(state.selected_lines(), selection(20, 21));
            assert_eq!(state.scroll_anchor().unwrap().modified, top);
            assert_eq!(state.files()[0].source(DiffSide::Modified), text);
            assert_eq!(
                state.files()[0].marks().breaks().len(),
                document(1).with_marks(resolved(1)).marks().breaks().len()
            );
        });
        // An unknown path changes nothing.
        state.update(cx, |state, cx| state.set_marks("other.txt", [], cx));
        state.read_with(cx, |state, _| assert_eq!(shown(state), expected));
    }
}
