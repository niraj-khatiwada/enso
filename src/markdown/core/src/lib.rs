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

/// GFM can absorb an unindented line into the preceding task. Keep that
/// line at the page margin when typing after clearing a checkbox. Indented
/// continuations and explicit line breaks still belong to the task.
fn task_parts(
    node: &markdown::mdast::Node,
    source: &str,
    mut range: std::ops::Range<usize>,
) -> impl Iterator<Item = std::ops::Range<usize>> {
    use markdown::mdast::Node;
    let mut parts = Vec::new();
    let items = match node {
        Node::List(list) => list.children.as_slice(),
        _ => &[],
    };
    for child in items {
        let Node::ListItem(item) = child else {
            continue;
        };
        if item.checked.is_none() {
            continue;
        }
        let Some(Node::Paragraph(p)) = item.children.first() else {
            continue;
        };
        let (Some(pos), Some(para)) = (&item.position, &p.position) else {
            continue;
        };
        let start = pos.start.offset;
        let Some((line, next)) = source[start..para.end.offset].split_once('\n') else {
            continue;
        };
        let at = start + line.len() + 1;
        let line = line.trim_end_matches('\r');
        if next.starts_with(char::is_whitespace) || line.ends_with("  ") || line.ends_with('\\') {
            continue;
        }
        // Don't split a link, code span or other inline markup across blocks.
        if p.children.iter().any(|n| {
            !matches!(n, Node::Text(_))
                && n.position()
                    .is_some_and(|pos| pos.start.offset < at && at < pos.end.offset)
        }) {
            continue;
        }
        parts.push(range.start..start + line.len());
        range.start = at;
    }
    parts.into_iter().chain(std::iter::once(range))
}

/// Keep unindented text after tasks and pipe tables after lists or quotes
/// independently editable, without inserting extra blank lines.
pub fn block_ranges(
    node: &markdown::mdast::Node,
    source: &str,
) -> impl Iterator<Item = std::ops::Range<usize>> {
    use markdown::mdast::Node;
    images::block_ranges(node, source)
        .flat_map(move |range| task_parts(node, source, range))
        .flat_map(move |mut range| {
            let mut table = None;
            if matches!(node, Node::List(_) | Node::Blockquote(_)) {
                for (at, _) in source[range.clone()].match_indices("\n|") {
                    let start = range.start + at + 1;
                    let mut lines = source[start..range.end].lines();
                    let Some(header) = lines.next() else { continue };
                    let Some(rule) = lines.next() else { break };
                    if !rule.starts_with('|')
                        || !rule.contains('-')
                        || !rule
                            .bytes()
                            .all(|b| matches!(b, b'|' | b'-' | b':' | b' ' | b'\t'))
                    {
                        continue;
                    }
                    let sample = format!("{header}\n{rule}");
                    if let Ok(Node::Root(root)) = markdown::to_mdast(&sample, &parse_options())
                        && matches!(root.children.as_slice(), [Node::Table(_)])
                    {
                        table = Some(start..range.end);
                        range.end = source[..start - 1].trim_end_matches('\r').len();
                        break;
                    }
                }
            }
            std::iter::once(range).chain(table)
        })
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
