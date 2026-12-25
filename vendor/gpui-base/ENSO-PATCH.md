# Enso compatibility patch

Source: gpui-base 0.13.0 from crates.io, Apache-2.0.

In `src/input/base/state.rs`, four public wrappers are added next to the
editor's own `undo`/`redo` action handlers: `undo_edit`, `redo_edit`,
`begin_undo_group` and `commit_undo_group`. They only forward to the
existing `UndoManager` calls.

Enso's Live Preview edits through this editor, so its undo/redo is the
editor's: View, Edit and Split share one history. The bracketing lets
one logical live edit (often several replacements) or a burst of typing
commit as a single undo step. Remove this patch when gpui-base exposes
undo history publicly.
