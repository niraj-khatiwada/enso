//! Enso's Markdown views and native controls. Reusable Markdown logic
//! lives in the sibling gpui-markdown crate under core/.

pub(crate) mod callout;
pub(crate) mod diagram;
pub(crate) mod live;
pub(crate) mod math;
pub(crate) mod reader;
pub(crate) mod rich;

/// Both the editable page and the section reader lay out source blank rows.
/// GPUI must not add a second gap at the boundaries of those blocks.
fn source_layout() -> gpui_kit::component::text::MarkdownExtensions {
    gpui_kit::component::text::MarkdownExtensions::default().preserve_line_breaks()
}
