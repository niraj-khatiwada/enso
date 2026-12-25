# Markdown in Enso

The [gpui-markdown crate](core/src/lib.rs) is the shared component. It has its own Cargo manifest and can be used from another GPUI Fast project. Its only direct dependencies are GPUI Kit, markdown and unicode-segmentation.

For a project next to Enso, add this dependency under `[dependencies]` in Cargo.toml.

```toml
gpui-markdown = { path = "../enso/src/markdown/core" }
```

In a GPUI render method, use a stable ID for each preview.

```rust
gpui_markdown::view("preview", "# Hello\n\nSome **formatted** text.")
```

The view is a selectable, full-width GPUI Kit TextView. Attach typography, link handlers and plugins in the host application.

## Editable documents

- `Page::read` parses Markdown into blocks and editable text. Each `Flow` maps displayed text to UTF-8 offsets in the original source.
- `render` builds marked GPUI text nodes and measures the caret. Single newlines stay visible within a flow. `rows` maps blank lines to editable source offsets, including those between images and at the end of a note.
- `edit` returns replacements and selections for formatting commands. Apply the replacements through the host editor to keep one undo history.
- `sections` indexes large documents, preserving fenced code across section boundaries. `callout` parses alert markers and source ranges.

Enso connects these pieces in [live](live/mod.rs), [reader](reader.rs) and [rich](rich.rs). File access, workspace links, undo integration, native controls, math and diagram previews stay with the app. The shared crate can render a preview independently. Embedding the full live editor in another app still requires a host for those interactions.

Run `cargo test --locked -p gpui-markdown` for the shared crate or `make test` for Enso, the crate and Quick Look.

## Spacing in View and Split

Enso sets [source_layout](mod.rs) on both the live render context and the
rich text view. The layout counts blank lines between blocks once. A heading
can use a larger font and line height, but adds no space above or below it.
When adding a block, keep padding for its controls or content inside the
block and leave the space between blocks to the document layout.

## Resizing media

Images and rendered Mermaid diagrams share full-height resize edges. The
center grip is a visual cue. A drag previews the new size and writes one
undoable change on release. Inline images use the same edge geometry.

Enso saves diagram width as a percentage in the opening fence, for example
`` ```mermaid width=75.0% ``. This is an Enso display setting. The diagram
body, full-size viewer, and standalone SVG and PNG exports keep their
original dimensions.
