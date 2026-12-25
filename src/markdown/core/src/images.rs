//! Markdown can combine consecutive image lines into one raw HTML node.
//! Keep source offsets intact when giving each image its own layout box.

use markdown::mdast::Node;
use std::ops::Range;

/// Exactly one image tag, without adjacent tags or surrounding markup.
pub fn is_image_tag(tag: &str) -> bool {
    if !tag
        .get(..4)
        .is_some_and(|name| name.eq_ignore_ascii_case("<img"))
        || !tag.as_bytes().get(4).is_some_and(u8::is_ascii_whitespace)
        || !tag.ends_with('>')
    {
        return false;
    }
    let mut quote = None;
    for byte in tag.as_bytes()[4..tag.len() - 1].iter().copied() {
        match quote {
            Some(q) if q == byte => quote = None,
            Some(_) => {}
            None if matches!(byte, b'\'' | b'"') => quote = Some(byte),
            None if matches!(byte, b'<' | b'>') => return false,
            None => {}
        }
    }
    quote.is_none()
}

/// Byte ranges relative to a raw HTML block, one image per physical line.
/// Leave inline images, mixed HTML and single tags to their usual parsers.
pub fn stack(html: &str) -> Option<Vec<Range<usize>>> {
    if !html.contains('\n') {
        return None;
    }
    let mut ranges = Vec::new();
    let mut offset = 0;
    for line in html.split_inclusive('\n') {
        let tag = line.trim();
        if !is_image_tag(tag) {
            return None;
        }
        let start = offset + line.len() - line.trim_start().len();
        ranges.push(start..start + tag.len());
        offset += line.len();
    }
    (ranges.len() > 1).then_some(ranges)
}

/// A standalone image and its caption can share a paragraph (or one raw
/// HTML block) when there is no blank separator. Keep inline markup intact.
fn image_lines(node: &Node, source: &str, range: Range<usize>) -> Option<Vec<Range<usize>>> {
    if !matches!(node, Node::Html(_) | Node::Paragraph(_)) {
        return None;
    }
    let body = source.get(range.clone())?;
    if !body.contains('\n') {
        return None;
    }
    let mut images = Vec::new();
    match node {
        Node::Html(_) => {
            if !is_image_tag(body.lines().next()?.trim()) {
                return None;
            }
            let mut offset = range.start;
            for line in body.split_inclusive('\n') {
                let tag = line.trim();
                if is_image_tag(tag) {
                    let start = offset + line.len() - line.trim_start().len();
                    images.push(start..start + tag.len());
                } else if tag.starts_with('<') || tag.starts_with("```") || tag.starts_with("~~~") {
                    // Don't reinterpret other block HTML or literal examples.
                    return None;
                }
                offset += line.len();
            }
        }
        Node::Paragraph(p) => {
            for child in &p.children {
                if !matches!(child, Node::Image(_) | Node::Html(_)) {
                    continue;
                }
                let pos = child.position()?;
                let (start, end) = (pos.start.offset, pos.end.offset);
                if pos.start.line != pos.end.line
                    || (matches!(child, Node::Html(_)) && !is_image_tag(source.get(start..end)?))
                {
                    continue;
                }
                let left = source.get(range.start..start)?.rsplit('\n').next()?;
                let right = source.get(end..range.end)?.split('\n').next()?;
                if left.trim().is_empty() && right.trim().is_empty() {
                    images.push(start..end);
                }
            }
        }
        _ => return None,
    }
    if images.is_empty() {
        return None;
    }
    let mut parts = Vec::new();
    let caption = |from: usize, to: usize| {
        let raw = &source[from..to];
        let text = raw.trim_start_matches(['\r', '\n']);
        let start = to - text.len();
        let end = start + text.trim_end_matches(['\r', '\n']).len();
        start..end
    };
    let mut from = range.start;
    for image in images {
        if !source[from..image.start].trim().is_empty() {
            parts.push(caption(from, image.start));
        }
        from = image.end;
        parts.push(image);
    }
    if !source[from..range.end].trim().is_empty() {
        parts.push(caption(from, range.end));
    }
    (parts.len() > 1).then_some(parts)
}

/// Split at standalone images only. Fences, single tags and ordinary text
/// retain their original ranges.
pub fn block_ranges(node: &Node, source: &str) -> impl Iterator<Item = Range<usize>> {
    let range = node.position().map(|p| p.start.offset..p.end.offset);
    let parts = range.as_ref().and_then(|r| image_lines(node, source, r.clone()));
    range.filter(|_| parts.is_none()).into_iter().chain(parts.into_iter().flatten())
}

#[cfg(test)]
mod tests {
    use crate::{Page, page::Shape};

    #[test]
    fn captions_keep_their_own_editable_source_between_pictures() {
        for image in ["![one](one.png)", "<img src='one.png'>"] {
            for caption in ["", "é", "**caption**"] {
                let source = format!("{image}\n{caption}\n{image}");
                let page = Page::read(&source);
                assert_eq!(page.blocks.len(), if caption.is_empty() { 2 } else { 3 });
                assert_eq!(page.blocks[0].0, 0..image.len());
                assert_eq!(page.blocks.last().unwrap().0, source.len() - image.len()..source.len());
                if !caption.is_empty() {
                    assert_eq!(page.leaves.len(), 1);
                    assert_eq!(page.leaves[0].flow.text, caption.trim_matches('*'));
                    assert_eq!(&source[page.leaves[0].span.clone()], caption);
                }
            }
            let source = format!("{image}\n{image}");
            assert_eq!(Page::read(&source).blocks.len(), 2);
            assert_eq!(Page::read(&format!("some {image} text\nnext")).blocks.len(), 1);
        }
    }

    #[test]
    fn image_rows_keep_independent_source_ranges() {
        let a = r#"<img src=".assets/images/one.png" alt="हेलो > world" width="100%" />"#;
        let b = "<IMG src='two.png' width='50%'>";
        for separator in ["\n", "\r\n", "\n\n"] {
            let source = format!("前\n\n{a}{separator}{b}\n\nAfter");
            let page = Page::read(&source);
            assert_eq!(page.blocks.len(), 4, "{separator:?}");
            for (index, tag) in [(1, a), (2, b)] {
                let (range, shape) = &page.blocks[index];
                assert!(matches!(shape, Shape::Other));
                assert_eq!(&source[range.clone()], tag);
            }
            let raw = Page::read_with_raw(&source, Some(page.blocks[1].0.clone()));
            assert_eq!(raw.blocks[2].0, page.blocks[2].0);
            assert!(matches!(raw.blocks[2].1, Shape::Other));
        }
        assert!(super::stack(&format!("{a}{b}")).is_none());
        assert!(super::stack(&format!("{a}\n<div>{b}</div>")).is_none());
        assert!(super::stack(&format!("{a}\n{b} text")).is_none());
        let code = format!("```html\n{a}\n{b}\n```");
        assert_eq!(Page::read(&code).blocks.len(), 1);
    }
}
