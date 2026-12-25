# Enso compatibility patch

Source: gpui-base 0.13.0 from crates.io, Apache-2.0.

In `src/input/base/state.rs`, four public wrappers are added next to the
editor's own `undo`/`redo` action handlers: `undo_edit`, `redo_edit`,
`begin_undo_group` and `commit_undo_group`. The first selection recorded by
`begin_undo_group` is the live page's UTF-8 range and caret direction.
This lets undo restore the user's selection across multi-step edits. The editor records the final
selection for redo as it applies the changes.

Enso's Live Preview edits through this editor, so its undo/redo is the
editor's: View, Edit and Split share one history. The bracketing lets
one logical live edit (often several replacements) or a burst of typing
commit as a single undo step. Remove this patch when gpui-base exposes
undo history publicly.

Enso opts into `MarkdownExtensions::preserve_line_breaks` in the live page
and the section reader. Text nodes retain line breaks. The block renderer
omits automatic paragraph and heading margins and centers a rule on one
line. The live page supplies editable blank rows. The large reader uses
the source gaps in each parsed section and handles section boundaries
itself.
Other users of GPUI retain the default Markdown whitespace behavior.
