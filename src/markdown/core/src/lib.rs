//! Shared Markdown model, source edits and GPUI rendering.
//! The host owns the document, undo history, focus and platform services.
//!
//! ```
//! let source = "# Hello\n\nSome **formatted** text.";
//! let preview = gpui_markdown::view("preview", source);
//! let page = gpui_markdown::Page::read(source);
//! assert_eq!(page.leaves[1].flow.text, "Some formatted text.");
//! ```

pub mod callout;
pub mod edit;
pub mod flow;
pub mod images;
pub mod page;
pub mod render;
pub mod rows;
pub mod sections;

pub use flow::Flow;
pub use page::Page;
pub use render::view;

/// GitHub-flavored Markdown with inline and block math.
pub fn parse_options() -> markdown::ParseOptions {
    let mut options = markdown::ParseOptions::gfm();
    options.constructs.math_flow = true;
    options.constructs.math_text = true;
    options
}

/// Byte ranges for the document's top-level Markdown nodes.
pub fn top_level_blocks(source: &str) -> Vec<std::ops::Range<usize>> {
    let Ok(tree) = markdown::to_mdast(source, &parse_options()) else {
        return Vec::new();
    };
    tree.children()
        .into_iter()
        .flatten()
        .filter_map(|node| node.position().map(|p| p.start.offset..p.end.offset))
        .collect()
}
