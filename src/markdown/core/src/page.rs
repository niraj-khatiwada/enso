//! The page as Live Preview edits it: the note's top-level blocks, and in
//! them every line of text that can be typed in (a paragraph, a heading, a
//! list item's text), each with the map from its drawn letters to the
//! Markdown. Built from one parse of the note; nothing here is saved.

use super::flow::{self, Flow};
use markdown::mdast::{List, ListItem, Node};
use std::ops::Range;

/// A line of text that's typed in where it's drawn.
#[derive(Clone, Debug)]
pub struct Leaf {
    /// Where the caret can be, in the note: the text's Markdown.
    pub span: Range<usize>,
    pub flow: Flow,
    pub kind: Kind,
}

#[derive(Clone, Debug)]
pub enum Kind {
    /// A paragraph or heading; `block` is its whole range.
    Text { block: Range<usize> },
    Item(Item),
    /// A paragraph in a container: a quote, or a list item past its first
    /// paragraph. `lead` starts each of its lines (`> `, `  `, `  > `).
    Quote { lead: String },
    /// A code block's code, in `lang`; `lead` starts each of its lines
    /// inside a list item or quote.
    Code { lang: Option<String>, lead: String },
    /// A table cell's text: row (0 is the header) and column.
    Cell { row: usize, col: usize },
}

/// A list item: what its line starts with, so Enter can start the next one
/// alike and Tab can indent it.
#[derive(Clone, Debug)]
pub struct Item {
    /// The start of the item's first line.
    pub line_start: usize,
    /// The marker and checkbox before its text (`- [ ] `).
    pub prefix: Range<usize>,
    /// The checkbox (`[ ]` or `[x]`) and whether it's ticked.
    pub checkbox: Option<(Range<usize>, bool)>,
    /// The start of a new item like this one: indent, marker, checkbox.
    pub next_prefix: String,
    /// How far a nested item is indented under it.
    pub indent: usize,
    /// The whole item's range.
    pub range: Range<usize>,
}

impl Leaf {
    /// Move every source range by `delta` (an edit before this text).
    fn shift(&mut self, delta: isize) {
        let shift = |at: usize| (at as isize + delta).max(0) as usize;
        self.span.start = shift(self.span.start);
        self.span.end = shift(self.span.end);
        self.flow.shift_source(delta);
        match &mut self.kind {
            Kind::Text { block } => {
                block.start = shift(block.start);
                block.end = shift(block.end);
            }
            Kind::Item(item) => {
                item.line_start = shift(item.line_start);
                item.prefix.start = shift(item.prefix.start);
                item.prefix.end = shift(item.prefix.end);
                if let Some((range, _)) = &mut item.checkbox {
                    range.start = shift(range.start);
                    range.end = shift(range.end);
                }
                item.range.start = shift(item.range.start);
                item.range.end = shift(item.range.end);
            }
            Kind::Quote { .. } | Kind::Code { .. } | Kind::Cell { .. } => {}
        }
    }
}

/// Add `by` to every leaf index in `shape` (a fragment read on its own
/// numbers its leaves from zero).
fn offset_shape(shape: &mut Shape, by: usize) {
    offset_shape_by(shape, by as isize);
}

/// Add `by` (either sign) to every leaf index in `shape`.
fn offset_shape_by(shape: &mut Shape, by: isize) {
    let shift = |i: &mut usize| *i = (*i as isize + by).max(0) as usize;
    match shape {
        Shape::Text(i) | Shape::Code(i) => shift(i),
        Shape::List(rows) => {
            for row in rows {
                shift(&mut row.leaf);
            }
        }
        Shape::Quote(leaves) => {
            for leaf in leaves {
                shift(leaf);
            }
        }
        Shape::Table { rows, .. } => {
            for row in rows {
                for leaf in row {
                    shift(leaf);
                }
            }
        }
        Shape::Note { leaf, .. } => shift(leaf),
        Shape::Other => {}
    }
}

/// A top-level block as the page draws it.
#[derive(Clone, Debug)]
pub enum Shape {
    /// A paragraph or heading: the leaf it is.
    Text(usize),
    /// A list, row by row (nested items included, in order).
    List(Vec<Row>),
    /// A quote: its paragraphs' leaves.
    Quote(Vec<usize>),
    /// A code block: its code's leaf.
    Code(usize),
    /// A table: its cells' leaves, row by row, how each column aligns, and
    /// where its last row ends (new rows go after).
    Table { rows: Vec<Vec<usize>>, aligns: Vec<Align>, end: usize },
    /// A footnote's text (`[^1]: …`): its leaf and its number.
    Note { leaf: usize, number: String },
    /// Anything else: drawn as the reader draws it, with its own controls.
    Other,
}

#[derive(Clone, Debug)]
pub struct Row {
    pub leaf: usize,
    pub depth: usize,
    pub marker: Marker,
    /// In a quote: the quote's own depth, and whether it's inside a list
    /// item (then it starts at the item's text).
    pub quote: Option<(usize, bool)>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Align {
    None,
    Left,
    Center,
    Right,
}

#[derive(Clone, Debug)]
pub enum Marker {
    Bullet,
    Number(u32),
    Task(bool),
    /// More of a list item (a paragraph, code): no marker, at its text.
    Continue,
    /// A line of a quote: no marker at all.
    Nothing,
}

#[derive(Clone, Debug, Default)]
pub struct Page {
    /// Each top-level block's range and shape.
    pub blocks: Vec<(Range<usize>, Shape)>,
    /// Every leaf, in reading order.
    pub leaves: Vec<Leaf>,
    /// The note's `[id]: url` definitions and footnote numbers, kept
    /// from the whole read so a changed stretch can be re-read on its
    /// own (see `update_incremental`).
    pub(crate) definitions: std::collections::HashMap<String, String>,
    pub(crate) footnotes: std::collections::HashMap<String, usize>,
    /// The definitions' and footnote definitions' own Markdown, so a
    /// stretch re-read on its own still resolves its links and notes.
    pub(crate) definition_sources: std::collections::HashMap<String, String>,
    pub(crate) footnote_sources: std::collections::HashMap<String, String>,
}

impl Page {
    /// Ticking a known task changes one byte and no text layout. Preserve
    /// every other block and its source map instead of reparsing the note.
    pub fn update_checkbox(&mut self, old: &str, new: &str) -> bool {
        if old.len() != new.len() { return false; }
        let at = old.bytes().zip(new.bytes()).take_while(|(a, b)| a == b).count();
        if at == old.len() || old.as_bytes()[at + 1..] != new.as_bytes()[at + 1..] { return false; }
        let Some((leaf, range)) = self.leaves.iter().enumerate().find_map(|(leaf, l)| {
            let Kind::Item(item) = &l.kind else { return None };
            let (range, _) = item.checkbox.as_ref()?;
            (range.start + 1 == at).then_some((leaf, range.clone()))
        }) else { return false };
        let done = match new.get(range.clone()) {
            Some("[ ]") => false,
            Some("[x]" | "[X]") => true,
            _ => return false,
        };
        let Some(row) = self.blocks.iter_mut().find_map(|(_, shape)| {
            let Shape::List(rows) = shape else { return None };
            rows.iter_mut().find(|row| row.leaf == leaf && matches!(row.marker, Marker::Task(_)))
        }) else { return false };
        row.marker = Marker::Task(done);
        let Kind::Item(item) = &mut self.leaves[leaf].kind else { unreachable!() };
        item.checkbox = Some((range, done));
        true
    }

    /// Re-read only the stretch `old`→`new` changed, splicing the fresh
    /// blocks and leaves in and shifting everything after by the
    /// edit's delta. `false` when the change is one this can't safely
    /// take (a footnote or definition appearing or changing, nothing
    /// to splice into): the caller re-reads the note whole. No block
    /// may be shown as its Markdown (the caller checks `raw`).
    pub fn update_incremental(&mut self, old: &str, new: &str) -> bool {
        if self.blocks.is_empty() || old == new {
            return false;
        }
        // The one changed stretch, on char boundaries in both texts.
        let mut start = old.bytes().zip(new.bytes()).take_while(|(a, b)| a == b).count();
        while start > 0 && (!old.is_char_boundary(start) || !new.is_char_boundary(start)) {
            start -= 1;
        }
        let room = old.len().min(new.len()) - start;
        let mut suffix = old.bytes().rev().zip(new.bytes().rev()).take(room).take_while(|(a, b)| a == b).count();
        while suffix > 0 && (!old.is_char_boundary(old.len() - suffix) || !new.is_char_boundary(new.len() - suffix)) {
            suffix -= 1;
        }
        let (old_end, new_end) = (old.len() - suffix, new.len() - suffix);
        let delta = new_end as isize - old_end as isize;
        // A one-byte edit can complete a fence or change a definition's
        // destination. Inspect whole affected lines in both versions.
        let changes_context = |source: &str, end: usize| {
            let from = source[..start].rfind('\n').map_or(0, |i| i + 1);
            let to = source[end..].find('\n').map_or(source.len(), |i| end + i);
            source[from..to].lines().any(|line| {
                line.contains("]:") || ["```", "~~~", "$$"].iter().any(|marker| line.trim_start().starts_with(marker))
            })
        };
        if old[start..old_end].contains("[^")
            || new[start..new_end].contains("[^")
            || changes_context(old, old_end)
            || changes_context(new, new_end)
        {
            return false;
        }
        // The blocks touched, plus one either side: a change on the
        // blank lines between blocks belongs to all of them, and a
        // change can merge or split at a boundary.
        let mut first = match self.blocks.iter().position(|(r, _)| r.end >= start) {
            Some(i) => i,
            None => self.blocks.len() - 1,
        };
        let mut last = match self.blocks.iter().rposition(|(r, _)| r.start <= old_end) {
            Some(i) => i,
            None => 0,
        };
        if last < first {
            last = first;
        }
        first = first.saturating_sub(1);
        last = (last + 1).min(self.blocks.len() - 1);
        let shift_pos = |at: usize| if at <= start { at } else { (at as isize + delta).max(0) as usize };
        let frag_old_start = self.blocks[first].0.start;
        let frag_old_end = self.blocks[last].0.end.max(old_end);
        let frag_new_start = shift_pos(frag_old_start).min(start).min(new.len());
        let frag_new_end = shift_pos(frag_old_end).max(new_end).min(new.len());
        let first_leaf = self.leaves.iter().position(|l| l.span.start >= frag_old_start).unwrap_or(self.leaves.len());
        let last_leaf = self
            .leaves
            .iter()
            .position(|l| l.span.start > frag_old_end)
            .unwrap_or(self.leaves.len());
        // Re-read the stretch on its own, with the note's definitions
        // and footnote numbers from the whole read. The definitions
        // themselves are appended for the parse (without them the
        // parser reads reference links and footnote marks in the
        // stretch as plain text), then trimmed away again.
        let mut slice = new[frag_new_start..frag_new_end].to_string();
        for def in self.definition_sources.values().chain(self.footnote_sources.values()) {
            slice.push_str("\n\n");
            slice.push_str(def);
        }
        let mut tree = parse(&slice);
        let lines = new[..frag_new_start].matches('\n').count();
        shift(&mut tree, frag_new_start, slice.len(), lines);
        if let Some(children) = tree.children_mut() {
            children.retain(|n| n.position().is_some_and(|p| p.start.offset < frag_new_end));
        }
        clamp_tree(&mut tree, frag_new_end);
        let mut frag = flow::with_definitions(self.definitions.clone(), self.footnotes.clone(), || {
            Self::read_tree(new, &tree, None)
        });
        // A block at the slice's edge can reach into the appended
        // definitions: clamp it back to the stretch it belongs to.
        for (range, shape) in &mut frag.blocks {
            range.end = range.end.min(frag_new_end);
            if let Shape::Table { end, .. } = shape {
                *end = (*end).min(frag_new_end);
            }
        }
        for leaf in &mut frag.leaves {
            leaf.span.end = leaf.span.end.min(frag_new_end);
            if let Kind::Item(item) = &mut leaf.kind {
                item.range.end = item.range.end.min(frag_new_end);
            }
        }
        for (_, shape) in &mut frag.blocks {
            offset_shape(shape, first_leaf);
        }
        let new_blocks = frag.blocks.len();
        let new_leaves = frag.leaves.len();
        let leaf_delta = new_leaves as isize - (last_leaf - first_leaf) as isize;
        self.blocks.splice(first..=last, frag.blocks);
        self.leaves.splice(first_leaf..last_leaf, frag.leaves);
        // A block read at the slice's edge can take in the blank lines
        // after it that a whole read leaves to the gap: trim its end
        // (and a table's, an item's) back to its own line's terminator.
        if new_blocks > 0 {
            let trim = |end: &mut usize| {
                while new.as_bytes()[..*end].ends_with(b"\n\n") {
                    *end -= 1;
                }
            };
            let last = first + new_blocks - 1;
            trim(&mut self.blocks[last].0.end);
            if let Shape::Table { end, .. } = &mut self.blocks[last].1 {
                trim(end);
            }
            for leaf in &mut self.leaves[first_leaf..first_leaf + new_leaves] {
                if let Kind::Item(item) = &mut leaf.kind {
                    trim(&mut item.range.end);
                }
            }
        }
        for (range, shape) in &mut self.blocks[first + new_blocks..] {
            range.start = shift_pos(range.start);
            range.end = shift_pos(range.end);
            offset_shape_by(shape, leaf_delta);
            if let Shape::Table { end, .. } = shape {
                *end = shift_pos(*end);
            }
        }
        for leaf in &mut self.leaves[first_leaf + new_leaves..] {
            leaf.shift(delta);
        }
        true
    }

    pub fn read(source: &str) -> Self {
        Self::read_with_raw(source, None)
    }

    /// The page, with the blocks in `raw` shown as their Markdown, edited
    /// as text (⌘⇧E).
    pub fn read_with_raw(source: &str, raw: Option<Range<usize>>) -> Self {
        let tree = parse(source);
        // The note's `[id]: url` definitions, for reference links.
        let definitions: std::collections::HashMap<String, String> = tree
            .children()
            .into_iter()
            .flatten()
            .filter_map(|node| match node {
                Node::Definition(d) => Some((d.identifier.to_lowercase(), d.url.clone())),
                _ => None,
            })
            .collect();
        let sources_of = |want: &dyn Fn(&Node) -> Option<String>| {
            tree.children()
                .into_iter()
                .flatten()
                .filter_map(|node| {
                    let id = want(node)?;
                    let at = node.position()?;
                    Some((id.to_lowercase(), source[at.start.offset..at.end.offset].to_string()))
                })
                .collect::<std::collections::HashMap<String, String>>()
        };
        let definition_sources = sources_of(&|node| match node {
            Node::Definition(d) => Some(d.identifier.clone()),
            _ => None,
        });
        let footnote_sources = sources_of(&|node| match node {
            Node::FootnoteDefinition(d) => Some(d.identifier.clone()),
            _ => None,
        });
        // Footnotes are numbered in the order the note first marks them.
        let mut footnotes = std::collections::HashMap::new();
        fn number(node: &Node, footnotes: &mut std::collections::HashMap<String, usize>) {
            if let Node::FootnoteReference(note) = node {
                let next = footnotes.len() + 1;
                footnotes.entry(note.identifier.to_lowercase()).or_insert(next);
            }
            for child in node.children().into_iter().flatten() {
                number(child, footnotes);
            }
        }
        number(&tree, &mut footnotes);
        let mut page = flow::with_definitions(definitions.clone(), footnotes.clone(), || Self::read_tree(source, &tree, raw));
        page.definitions = definitions;
        page.footnotes = footnotes;
        page.definition_sources = definition_sources;
        page.footnote_sources = footnote_sources;
        page
    }

    fn read_tree(source: &str, tree: &Node, raw: Option<Range<usize>>) -> Self {
        let mut page = Page::default();
        let mut raw_placed = false;
        let blocks = tree.children().into_iter().flatten().flat_map(|node| {
            crate::block_ranges(node, source).map(move |range| (node, range))
        });
        for (node, range) in blocks {
            // The raw Markdown: one block of text where these blocks were.
            if let Some(raw) = raw.as_ref().filter(|r| range.start < r.end.max(r.start + 1) && r.start < range.end.max(range.start + 1)) {
                if !raw_placed {
                    raw_placed = true;
                    let flow = Flow::plain(source, raw.clone());
                    page.leaves.push(Leaf { span: raw.clone(), flow, kind: Kind::Code { lang: Some("markdown".into()), lead: String::new() } });
                    page.blocks.push((raw.clone(), Shape::Code(page.leaves.len() - 1)));
                }
                continue;
            }
            // Reparse fragments around standalone images, tasks and tables.
            if node.position().is_some_and(|p| p.start.offset != range.start || p.end.offset != range.end) {
                let part = &source[range.clone()];
                let image = node.children().into_iter().flatten().any(|child| {
                    matches!(child, Node::Image(_)) && child.position().is_some_and(|p| {
                        p.start.offset == range.start && p.end.offset == range.end
                    })
                });
                if crate::images::is_image_tag(part) || image {
                    page.blocks.push((range, Shape::Other));
                    continue;
                }
                let mut tree = parse(part);
                shift(&mut tree, range.start, part.len(), 0);
                let mut fragment = Self::read_tree(source, &tree, None);
                for (_, shape) in &mut fragment.blocks {
                    offset_shape(shape, page.leaves.len());
                }
                page.leaves.extend(fragment.leaves);
                page.blocks.extend(fragment.blocks);
                continue;
            }
            // A list or quote holding something with no line of its own
            // (a rule in an item, a heading in a quote): the supported
            // items and lines stay editable, and only the rest is drawn
            // whole. A footnote of several paragraphs and a link
            // definition (never drawn) are handled here too.
            match node {
                Node::List(list) => {
                    let mark = page.leaves.len();
                    let mut rows = Vec::new();
                    if list_rows(&mut page, source, list, 0, None, &mut rows).is_some() {
                        page.blocks.push((range.clone(), Shape::List(rows)));
                    } else {
                        page.leaves.truncate(mark);
                        let mut segments = list_item_segments(&mut page, source, list, 0, None);
                        if segments.is_empty() {
                            segments.push((range.clone(), Shape::Other));
                        }
                        page.blocks.extend(segments);
                    }
                    continue;
                }
                Node::Blockquote(quote) if crate::callout::Callout::parse(node).is_none() => {
                    let mark = page.leaves.len();
                    let mut leaves = Vec::new();
                    // Keep the caret inside a newly typed quote, at the same
                    // inset as its first character.
                    if quote.children.is_empty() && !source[range.clone()].contains('\n') {
                        let at = range.end;
                        leaves.push(page.leaves.len());
                        page.leaves.push(Leaf {
                            span: at..at,
                            flow: flow::Flow::empty(at),
                            kind: Kind::Quote { lead: lead_of(source, at) },
                        });
                    }
                    let ok = quote.children.iter().all(|child| {
                        let Node::Paragraph(p) = child else { return false };
                        let Some(at) = p.position.as_ref() else { return false };
                        let Some(mut flow) = flow::from_inline(source, None, &p.children, at.end.offset) else {
                            return false;
                        };
                        let end = flow.take_trailing_spaces(source, at.end.offset);
                        let lead = lead_of(source, at.start.offset);
                        page.leaves.push(Leaf { span: at.start.offset..end, flow, kind: Kind::Quote { lead } });
                        leaves.push(page.leaves.len() - 1);
                        true
                    });
                    if ok && !leaves.is_empty() {
                        page.blocks.push((range.clone(), Shape::Quote(leaves)));
                        continue;
                    }
                    page.leaves.truncate(mark);
                    let mut rows = Vec::new();
                    if quote_rows(&mut page, source, quote, 0, false, &mut rows).is_some() && !rows.is_empty() {
                        page.blocks.push((range.clone(), Shape::List(rows)));
                        continue;
                    }
                    page.leaves.truncate(mark);
                    let mut segments = quote_child_segments(&mut page, source, quote);
                    if segments.is_empty() {
                        segments.push((range.clone(), Shape::Other));
                    }
                    page.blocks.extend(segments);
                    continue;
                }
                Node::FootnoteDefinition(note)
                    if note.children.len() > 1
                        && note.children.iter().all(|c| matches!(c, Node::Paragraph(_))) =>
                {
                    let mark = page.leaves.len();
                    let mut segments = Vec::new();
                    let mut ok = true;
                    for (i, child) in note.children.iter().enumerate() {
                        let Node::Paragraph(p) = child else { unreachable!() };
                        let Some(at) = p.position.as_ref().map(|p| p.start.offset..p.end.offset) else {
                            ok = false;
                            break;
                        };
                        let Some(mut flow) = flow::from_inline(source, None, &p.children, at.end) else {
                            ok = false;
                            break;
                        };
                        let end = flow.take_trailing_spaces(source, at.end);
                        page.leaves.push(Leaf { span: at.start..end, flow, kind: Kind::Text { block: range.clone() } });
                        let leaf = page.leaves.len() - 1;
                        if i == 0 {
                            let number = flow::footnote_number(&note.identifier, note.label.as_deref());
                            segments.push((range.start..end, Shape::Note { leaf, number }));
                        } else {
                            segments.push((at.start..end, Shape::Text(leaf)));
                        }
                    }
                    if ok {
                        page.blocks.extend(segments);
                    } else {
                        page.leaves.truncate(mark);
                        page.blocks.push((range.clone(), Shape::Other));
                    }
                    continue;
                }
                // A link definition is never drawn, and never typed in.
                Node::Definition(_) => continue,
                _ => {}
            }
            let shape = match node {
                // Only images on the line: drawn as the reader draws them, with
                // their own controls (size, alignment).
                Node::Paragraph(p)
                    if p.children.iter().any(|c| matches!(c, Node::Image(_)))
                        && p.children.iter().all(|c| match c {
                            Node::Image(_) => true,
                            Node::Text(t) => t.value.trim().is_empty(),
                            _ => false,
                        }) =>
                {
                    Shape::Other
                }
                Node::Paragraph(p) => text(&mut page, source, None, &p.children, range.clone()),
                Node::Heading(h) => text(&mut page, source, Some(h.depth), &h.children, range.clone()),
                // Lists, quotes and multi-paragraph footnotes are handled
                // above, where an unsupported part falls back on its own
                // instead of taking the whole block with it. A callout
                // (`> [!NOTE]`) is drawn as the reader draws it, edited as
                // its Markdown.
                Node::List(_) => Shape::Other,
                Node::Blockquote(_) => Shape::Other,
                Node::Table(table) => {
                    let mark = page.leaves.len();
                    match table_rows(&mut page, source, table) {
                        Some(rows) => Shape::Table {
                            rows,
                            aligns: table
                                .align
                                .iter()
                                .map(|a| match a {
                                    markdown::mdast::AlignKind::Left => Align::Left,
                                    markdown::mdast::AlignKind::Center => Align::Center,
                                    markdown::mdast::AlignKind::Right => Align::Right,
                                    markdown::mdast::AlignKind::None => Align::None,
                                })
                                .collect(),
                            end: range.end,
                        },
                        None => {
                            page.leaves.truncate(mark);
                            Shape::Other
                        }
                    }
                }
                // A footnote of one paragraph: its text, after its number.
                Node::FootnoteDefinition(note) => match note.children.as_slice() {
                    [Node::Paragraph(p)] => {
                        let at = p.position.as_ref().map(|p| p.start.offset..p.end.offset);
                        match at.and_then(|at| flow::from_inline(source, None, &p.children, at.end).map(|f| (at, f))) {
                            Some((at, mut flow)) => {
                                let end = flow.take_trailing_spaces(source, at.end);
                                page.leaves.push(Leaf { span: at.start..end, flow, kind: Kind::Text { block: range.clone() } });
                                let number = flow::footnote_number(&note.identifier, note.label.as_deref());
                                Shape::Note { leaf: page.leaves.len() - 1, number }
                            }
                            None => Shape::Other,
                        }
                    }
                    _ => Shape::Other,
                },
                Node::Code(code) if !code.lang.as_deref().is_some_and(|lang| lang.eq_ignore_ascii_case("mermaid")) => match code_leaf(source, code) {
                    Some(leaf) => {
                        page.leaves.push(leaf);
                        Shape::Code(page.leaves.len() - 1)
                    }
                    None => Shape::Other,
                },
                _ => Shape::Other,
            };
            page.blocks.push((range, shape));
        }
        page
    }

    /// The leaf the caret at `at` is in.
    pub fn leaf_at(&self, at: usize) -> Option<usize> {
        self.leaves.iter().position(|l| l.span.start <= at && at <= l.span.end)
    }

    /// Whether `at` is in a top-level block (then not in a gap between them).
    pub fn in_block(&self, at: usize) -> bool {
        self.blocks.iter().any(|(r, _)| r.start <= at && at <= r.end)
    }
}

/// A table's cells as leaves, row by row; `None` if a cell holds something
/// not drawn as text yet.
fn table_rows(page: &mut Page, source: &str, table: &markdown::mdast::Table) -> Option<Vec<Vec<usize>>> {
    let mut rows = Vec::new();
    for (r, row) in table.children.iter().enumerate() {
        let Node::TableRow(row) = row else { return None };
        let mut cells = Vec::new();
        for (c, cell) in row.children.iter().enumerate() {
            let Node::TableCell(cell) = cell else { return None };
            let at = cell.position.as_ref()?;
            // The cell's range starts at its `|`; text goes after `| `.
            let raw = &source[at.start.offset..at.end.offset];
            let after_pipe = at.start.offset + usize::from(raw.starts_with('|'));
            let empty_at = after_pipe + usize::from(source[after_pipe..].starts_with(' ') && !source[after_pipe..].starts_with(" |"));
            let start = cell.children.first().and_then(|n| n.position()).map_or(empty_at, |p| p.start.offset);
            let text_end = cell.children.last().and_then(|n| n.position()).map_or(empty_at, |p| p.end.offset);
            // The cell runs up to its closing `|`, so the caret stays in it on
            // the padding (which isn't drawn: aligned tables pad with spaces).
            // Rows without a trailing pipe end at the first line break.
            let padding = source[text_end..].bytes().take_while(|b| matches!(b, b' ' | b'\t')).count();
            let pipe = text_end + padding;
            let span = start..pipe.max(start);
            // A cell this editor can't draw as marked-up text is plain
            // text in place: the table around it stays a table.
            let flow = flow::from_inline(source, None, &cell.children, empty_at)
                .unwrap_or_else(|| flow::Flow::plain(source, span.clone()));
            page.leaves.push(Leaf { span, flow, kind: Kind::Cell { row: r, col: c } });
            cells.push(page.leaves.len() - 1);
        }
        rows.push(cells);
    }
    Some(rows)
}

/// What starts the line `at` is on, up to `at` (`> `, a list item's
/// indent).
fn lead_of(source: &str, at: usize) -> String {
    let line_start = source[..at].rfind('\n').map_or(0, |i| i + 1);
    source[line_start..at].to_string()
}

/// A fenced code block's code as a line of its own (`None` for Mermaid,
/// indented code, or code not written out as is).
fn code_leaf(source: &str, code: &markdown::mdast::Code) -> Option<Leaf> {
    let at = code.position.as_ref()?;
    let range = at.start.offset..at.end.offset;
    let lead = lead_of(source, range.start);
    let content = code_content(source, range, &code.value, &lead)?;
    let flow = Flow::plain_lead(source, content.clone(), &lead);
    Some(Leaf { span: content, flow, kind: Kind::Code { lang: code.lang.clone(), lead } })
}

/// A fenced code block's code, between its fences (`None` for indented
/// code, or code whose text isn't written out as is). In a container each
/// line starts with `lead`, which the code itself doesn't hold.
fn code_content(source: &str, range: Range<usize>, value: &str, lead: &str) -> Option<Range<usize>> {
    let block = &source[range.clone()];
    if !(block.starts_with("```") || block.starts_with("~~~")) {
        return None;
    }
    let start = range.start + block.find('\n')? + 1;
    let last_line = block.rfind('\n').map(|i| range.start + i + 1).unwrap_or(range.end);
    let closed = last_line > start - 1 && {
        let line = source[last_line..range.end].trim();
        line.starts_with("```") || line.starts_with("~~~")
    };
    let end = if closed { last_line.saturating_sub(1).max(start) } else { range.end };
    let content = start..end.max(start);
    // The first line's lead comes before the code.
    let content = if !lead.is_empty() && source[content.clone()].starts_with(lead) { content.start + lead.len()..content.end.max(content.start + lead.len()) } else { content };
    let written: String = if lead.is_empty() {
        source[content.clone()].to_string()
    } else {
        let text = &source[content.clone()];
        let mut out = String::new();
        for (n, line) in text.split('\n').enumerate() {
            if n > 0 {
                out.push('\n');
                let common = line.bytes().zip(lead.bytes()).take_while(|(a, b)| a == b).count();
                out.push_str(&line[common..]);
            } else {
                out.push_str(line);
            }
        }
        out
    };
    (written == *value).then_some(content)
}

/// Parse independent blocks separately to keep ordinary long notes fast.
/// Definitions and raw HTML can carry context across blank lines, so those
/// documents use the complete parser while keeping virtualized layout.
pub(crate) fn parse(source: &str) -> Node {
    let options = crate::parse_options();
    if source.lines().any(|line| {
        let t = line.trim_start();
        t.contains("]:") || t.starts_with('<')
    }) {
        return markdown::to_mdast(source, &options).unwrap_or_else(|_| {
            Node::Root(markdown::mdast::Root { children: Vec::new(), position: None })
        });
    }
    let mut children = Vec::new();
    let (mut line_offset, mut previous) = (0, 0);
    for part in chunks(source) {
        line_offset += source[previous..part.start].bytes().filter(|b| *b == b'\n').count();
        previous = part.start;
        let text = &source[part.clone()];
        let parsed = markdown::to_mdast(text, &options);
        let Ok(Node::Root(root)) = parsed else { continue };
        for mut node in root.children {
            if node.position().is_none_or(|p| p.start.offset >= text.len()) {
                continue;
            }
            shift(&mut node, part.start, text.len(), line_offset);
            children.push(node);
        }
    }
    Node::Root(markdown::mdast::Root { children, position: None })
}

/// Move a parsed part's positions by `by`, to where it is in the note.
/// Pull every position's end back to `end`.
fn clamp_tree(node: &mut Node, end: usize) {
    if let Some(position) = node.position_mut() {
        position.end.offset = position.end.offset.min(end);
    }
    if let Some(children) = node.children_mut() {
        for child in children {
            clamp_tree(child, end);
        }
    }
}

fn shift(node: &mut Node, by: usize, limit: usize, lines: usize) {
    if let Some(position) = node.position_mut() {
        // Positions must stay inside the original part of the note.
        position.start.offset = position.start.offset.min(limit) + by;
        position.end.offset = position.end.offset.min(limit) + by;
        position.start.line += lines;
        position.end.line += lines;
    }
    if let Some(children) = node.children_mut() {
        for child in children {
            shift(child, by, limit, lines);
        }
    }
}

/// Where the note can be cut into parts parsed alone: at blank lines, but
/// not inside a code fence or `$$` block, nor before an indented line (a
/// list item's or footnote's more) or the next item of a list.
fn chunks(source: &str) -> Vec<Range<usize>> {
    let marker = |t: &str| {
        let after = |tail: &str| tail.is_empty() || tail.starts_with([' ', '\t']);
        matches!(t.as_bytes().first(), Some(b'-' | b'*' | b'+')) && after(&t[1..]) || {
            let digits = t.chars().take_while(|c| c.is_ascii_digit()).count();
            digits > 0 && t[digits..].starts_with(['.', ')']) && after(&t[digits + 1..])
        }
    };
    let mut out = Vec::new();
    let (mut start, mut end) = (None::<usize>, 0);
    let mut fence: Option<(char, usize)> = None;
    let mut math = false;
    let mut blank = false;
    let mut at = 0;
    for line in source.split_inclusive('\n') {
        let line_start = at;
        at += line.len();
        let l = line.trim_end_matches(['\n', '\r']);
        let t = l.trim_start();
        let indent = l.len() - t.len();
        if let Some((c, n)) = fence {
            end = at;
            let run = t.chars().take_while(|x| *x == c).count();
            if indent < 4 && run >= n && t[run..].trim().is_empty() {
                fence = None;
            }
            continue;
        }
        if math {
            end = at;
            if t.starts_with("$$") {
                math = false;
            }
            continue;
        }
        if t.is_empty() {
            blank = start.is_some();
            continue;
        }
        if blank {
            blank = false;
            if !(indent >= 2 || marker(t)) {
                if let Some(s) = start.take() {
                    out.push(s..end);
                }
            }
        }
        if start.is_none() {
            start = Some(line_start);
        }
        end = at;
        if indent < 4 {
            let c = t.chars().next().unwrap_or(' ');
            let run = t.chars().take_while(|x| *x == c).count();
            if matches!(c, '`' | '~') && run >= 3 && (c != '`' || !t[run..].contains('`')) {
                fence = Some((c, run));
            } else if t.starts_with("$$") && !t[2..].contains("$$") {
                math = true;
            }
        }
    }
    if let Some(s) = start {
        out.push(s..end.max(s));
    }
    // Each part runs up to the next (its blank lines with it), as a block's
    // end in the whole note can take the line break after it.
    let starts: Vec<usize> = out.iter().skip(1).map(|r| r.start).chain(std::iter::once(source.len())).collect();
    for (part, next) in out.iter_mut().zip(starts) {
        part.end = next;
    }
    out
}

fn text(page: &mut Page, source: &str, heading: Option<u8>, children: &[Node], range: Range<usize>) -> Shape {
    let end = range.end;
    match flow::from_inline(source, heading, children, end) {
        Some(mut flow) => {
            // Spaces after the hashes of an empty heading are part of the
            // marker. Drawing them would shift the caret until typing begins.
            let end = if heading.is_some() && children.is_empty() { end } else { flow.take_trailing_spaces(source, end) };
            page.leaves.push(Leaf { span: range.start..end, flow, kind: Kind::Text { block: range } });
            Shape::Text(page.leaves.len() - 1)
        }
        None => Shape::Other,
    }
}

/// A list's items as rows, what's nested in each after it: more
/// paragraphs, code, quotes, lists. `quote`: the quote the list is in.
/// `None` when an item holds something else (a table, HTML…).
fn list_rows(page: &mut Page, source: &str, list: &List, depth: usize, quote: Option<(usize, bool)>, rows: &mut Vec<Row>) -> Option<()> {
    let mut number = list.start.unwrap_or(1);
    for child in &list.children {
        let Node::ListItem(item) = child else { return None };
        number = item_row(page, source, item, list.ordered, number, depth, quote, rows)?;
    }
    Some(())
}

/// One list item as rows, and the number the next ordered item takes.
/// `None` when the item holds something with no line of its own (a
/// table, a rule, HTML…): its caller keeps the leaves it made so far
/// out by truncating back to before the item.
fn item_row(
    page: &mut Page,
    source: &str,
    item: &ListItem,
    ordered: bool,
    number: u32,
    depth: usize,
    quote: Option<(usize, bool)>,
    rows: &mut Vec<Row>,
) -> Option<u32> {
    let leaf = item_leaf(source, item)?;
    let task = match &leaf.leaf.kind {
        Kind::Item(item) => item.checkbox.as_ref().map(|(_, done)| *done),
        _ => None,
    };
    page.leaves.push(leaf.leaf);
    let marker = match task {
        Some(done) => Marker::Task(done),
        None if ordered => Marker::Number(number),
        None => Marker::Bullet,
    };
    rows.push(Row { leaf: page.leaves.len() - 1, depth, marker, quote });
    let first_is_text = matches!(item.children.first(), Some(Node::Paragraph(_)));
    for nested in item.children.iter().skip(usize::from(first_is_text)) {
        match nested {
            Node::List(nested) => list_rows(page, source, nested, depth + 1, quote, rows)?,
            Node::Paragraph(p) => {
                let leaf = paragraph_leaf(source, p)?;
                page.leaves.push(leaf);
                rows.push(Row { leaf: page.leaves.len() - 1, depth, marker: Marker::Continue, quote });
            }
            Node::Code(code) => {
                page.leaves.push(code_leaf(source, code)?);
                rows.push(Row { leaf: page.leaves.len() - 1, depth, marker: Marker::Continue, quote });
            }
            Node::Blockquote(inner) => quote_rows(page, source, inner, depth, true, rows)?,
            _ => return None,
        }
    }
    Some(number + 1)
}

/// A list whose items don't all become rows: each run of items that do
/// is a list on the page, and each item that doesn't is drawn whole on
/// its own, so one rule or table in an item doesn't take the list down.
fn list_item_segments(page: &mut Page, source: &str, list: &List, depth: usize, quote: Option<(usize, bool)>) -> Vec<(Range<usize>, Shape)> {
    let mut segments = Vec::new();
    let mut rows = Vec::new();
    let (mut start, mut end) = (None::<usize>, 0);
    let mut number = list.start.unwrap_or(1);
    for child in &list.children {
        let Node::ListItem(item) = child else { continue };
        let Some(at) = item.position.as_ref() else { continue };
        let item_range = at.start.offset..at.end.offset;
        let mark = page.leaves.len();
        let mut tried = Vec::new();
        match item_row(page, source, item, list.ordered, number, depth, quote, &mut tried) {
            Some(next) => {
                number = next;
                if start.is_none() {
                    start = Some(item_range.start);
                }
                end = item_range.end;
                rows.extend(tried);
            }
            None => {
                page.leaves.truncate(mark);
                // The item still takes its number: the next one counts on.
                number += 1;
                if let Some(from) = start.take() {
                    segments.push((from..end, Shape::List(std::mem::take(&mut rows))));
                }
                segments.push((item_range, Shape::Other));
            }
        }
    }
    if let Some(from) = start {
        segments.push((from..end, Shape::List(rows)));
    }
    segments
}

/// A paragraph in a container, as a line that keeps the container's lead.
fn paragraph_leaf(source: &str, p: &markdown::mdast::Paragraph) -> Option<Leaf> {
    let at = p.position.as_ref()?;
    let mut flow = flow::from_inline(source, None, &p.children, at.end.offset)?;
    let end = flow.take_trailing_spaces(source, at.end.offset);
    Some(Leaf { span: at.start.offset..end, flow, kind: Kind::Quote { lead: lead_of(source, at.start.offset) } })
}

/// A quote's lines as rows: paragraphs, lists, code. `depth` and `in_item`
/// say where it starts (at a list item's text, or the page's edge).
fn quote_rows(page: &mut Page, source: &str, quote: &markdown::mdast::Blockquote, depth: usize, in_item: bool, rows: &mut Vec<Row>) -> Option<()> {
    let at = Some((depth, in_item));
    for child in &quote.children {
        match child {
            Node::Paragraph(p) => {
                page.leaves.push(paragraph_leaf(source, p)?);
                let marker = if in_item { Marker::Continue } else { Marker::Nothing };
                rows.push(Row { leaf: page.leaves.len() - 1, depth, marker, quote: at });
            }
            Node::Code(code) => {
                page.leaves.push(code_leaf(source, code)?);
                let marker = if in_item { Marker::Continue } else { Marker::Nothing };
                rows.push(Row { leaf: page.leaves.len() - 1, depth, marker, quote: at });
            }
            Node::List(list) => list_rows(page, source, list, depth + usize::from(in_item), at, rows)?,
            _ => return None,
        }
    }
    Some(())
}

/// A paragraph in a quote, as a line that keeps the quote's lead.
fn quote_para_leaf(source: &str, p: &markdown::mdast::Paragraph) -> Option<Leaf> {
    let at = p.position.as_ref()?;
    let mut flow = flow::from_inline(source, None, &p.children, at.end.offset)?;
    let end = flow.take_trailing_spaces(source, at.end.offset);
    Some(Leaf { span: at.start.offset..end, flow, kind: Kind::Quote { lead: lead_of(source, at.start.offset) } })
}

/// A quote whose lines don't all become rows or quote paragraphs: each
/// run of paragraphs is a quote on the page, lists and code are rows,
/// and anything else (a heading, a table…) is drawn whole on its own,
/// so it doesn't take the quote down with it.
fn quote_child_segments(page: &mut Page, source: &str, quote: &markdown::mdast::Blockquote) -> Vec<(Range<usize>, Shape)> {
    fn flush(segments: &mut Vec<(Range<usize>, Shape)>, leaves: &mut Vec<usize>, start: &mut Option<usize>, end: usize) {
        if let Some(from) = start.take() {
            segments.push((from..end, Shape::Quote(std::mem::take(leaves))));
        }
    }
    let mut segments = Vec::new();
    let mut leaves = Vec::new();
    let (mut start, mut end) = (None::<usize>, 0);
    for child in &quote.children {
        let Some(at) = child.position() else { continue };
        let range = at.start.offset..at.end.offset;
        match child {
            Node::Paragraph(p) => match quote_para_leaf(source, p) {
                Some(leaf) => {
                    page.leaves.push(leaf);
                    if start.is_none() {
                        start = Some(range.start);
                    }
                    end = range.end;
                    leaves.push(page.leaves.len() - 1);
                }
                None => {
                    flush(&mut segments, &mut leaves, &mut start, end);
                    segments.push((range, Shape::Other));
                }
            },
            Node::List(list) => {
                flush(&mut segments, &mut leaves, &mut start, end);
                let mark = page.leaves.len();
                let mut rows = Vec::new();
                if list_rows(page, source, list, 0, Some((0, false)), &mut rows).is_some() && !rows.is_empty() {
                    segments.push((range, Shape::List(rows)));
                } else {
                    page.leaves.truncate(mark);
                    let mut inner = list_item_segments(page, source, list, 0, Some((0, false)));
                    if inner.is_empty() {
                        inner.push((range, Shape::Other));
                    }
                    segments.extend(inner);
                }
            }
            Node::Code(code) => {
                flush(&mut segments, &mut leaves, &mut start, end);
                match code_leaf(source, code) {
                    Some(leaf) => {
                        page.leaves.push(leaf);
                        let leaf = page.leaves.len() - 1;
                        segments.push((
                            range,
                            Shape::List(vec![Row { leaf, depth: 0, marker: Marker::Nothing, quote: Some((0, false)) }]),
                        ));
                    }
                    None => segments.push((range, Shape::Other)),
                }
            }
            _ => {
                flush(&mut segments, &mut leaves, &mut start, end);
                segments.push((range, Shape::Other));
            }
        }
    }
    flush(&mut segments, &mut leaves, &mut start, end);
    segments
}

struct ItemLeaf {
    leaf: Leaf,
}

fn item_leaf(source: &str, item: &ListItem) -> Option<ItemLeaf> {
    let position = item.position.as_ref()?;
    let range = position.start.offset..position.end.offset;
    let line_start = source[..range.start].rfind('\n').map_or(0, |i| i + 1);
    let mut paragraph = match item.children.first() {
        Some(Node::Paragraph(p)) => Some(p),
        Some(Node::List(_)) | None => None,
        Some(_) => return None,
    };
    // `- [ ] ` with nothing typed yet reads as text "[ ]": it's an empty task.
    let mut checked = item.checked;
    if checked.is_none()
        && let Some(p) = paragraph
        && let Some(at) = p.position.as_ref()
    {
        let raw = source[at.start.offset..at.end.offset].trim();
        if matches!(raw, "[ ]" | "[x]" | "[X]") {
            checked = Some(raw != "[ ]");
            paragraph = None;
        }
    }
    // The text starts after the marker and checkbox.
    let content_start = match paragraph.and_then(|p| p.position.as_ref()) {
        Some(p) => {
            // A task with its first word on the next line still has an
            // editable row immediately after the checkbox.
            let prefix = &source[range.start..p.start.offset];
            range.start + prefix.find(['\r', '\n']).unwrap_or(prefix.len())
        }
        None => {
            // An empty item: just after its marker (and checkbox), on its line.
            let line_end = source[range.start..].find('\n').map_or(source.len(), |i| range.start + i);
            line_end.min(range.end.max(range.start)).max(range.start)
        }
    };
    let prefix = range.start..content_start;
    let marker_text = &source[prefix.clone()];
    let checkbox = checked.and_then(|done| {
        let open = marker_text.find('[')?;
        Some((range.start + open..range.start + open + 3, done))
    });
    // The marker itself (`-`, `*`, `1.`), for the next item.
    let marker = marker_text.split_whitespace().next().unwrap_or("-");
    let next_marker = match marker.trim_end_matches(['.', ')']).parse::<u32>() {
        Ok(n) => format!("{}{}", n + 1, &marker[marker.len() - 1..]),
        Err(_) => marker.to_string(),
    };
    let indent_text = &source[line_start..range.start];
    let next_prefix = format!(
        "{indent_text}{next_marker} {}",
        if checkbox.is_some() { "[ ] " } else { "" }
    );
    let mut flow = match paragraph {
        Some(p) => flow::from_inline(source, None, &p.children, content_start)?,
        None => Flow::empty(content_start),
    };
    let span_end = paragraph
        .and_then(|p| p.position.as_ref())
        .map_or(content_start, |p| p.end.offset);
    let span_end = if paragraph.is_some() { flow.take_trailing_spaces(source, span_end) } else { span_end };
    Some(ItemLeaf {
        leaf: Leaf {
            span: content_start..span_end,
            flow,
            kind: Kind::Item(Item {
                line_start,
                prefix,
                checkbox,
                next_prefix,
                indent: marker.len() + 1,
                range,
            }),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_block_marker_keeps_plain_text_after_tasks_at_the_margin() {
        for source in ["- [ ] Well hello\nNext", "- [x] Done\r\nNext", "- [ ]\nNext"] {
            let page = Page::read(source);
            assert_eq!(page.blocks.len(), 2, "{source:?}");
            assert!(matches!(page.blocks[1].1, Shape::Text(_)));
            assert_eq!(page.leaves[1].flow.source_for(0), source.find("Next").unwrap());
        }
        for source in ["- [ ] Task\n  Next", "- [x] Done  \nNext", "- [ ] **two\nlines**"] {
            assert_eq!(Page::read(source).blocks.len(), 1, "{source:?}");
        }
    }

    #[test]
    fn live_block_marker_keeps_an_empty_task_row_before_continuation_text() {
        let page = Page::read("- [ ]\n  Next");
        let leaf = &page.leaves[0];
        assert_eq!(leaf.flow.text, "\nNext");
        assert_eq!(leaf.flow.source_for(0), 5);
        assert_eq!(leaf.flow.source_for(1), 8);
        assert_eq!(page.leaf_at(5), Some(0));
    }

    #[test]
    fn live_block_marker_separates_only_unindented_tables() {
        for above in ["- Item", "- [x] Item", "> Quote", "## Heading"] {
            let source = format!("{above}\r\n| A | B |\r\n| --- | :--- |\r\n| x | y |");
            let page = Page::read(&source);
            assert_eq!(page.blocks.len(), 2, "{above}");
            assert_eq!(&source[page.blocks[0].0.clone()], above);
            assert!(matches!(page.blocks[1].1, Shape::Table { .. }));
        }
        for source in ["- Item\n| plain |\n| text |", "- Item\n  | A |\n  | --- |", "> Quote\n> | A |\n> | --- |"] {
            let page = Page::read(source);
            assert!(!page.blocks.iter().any(|(_, shape)| matches!(shape, Shape::Table { .. })));
        }
    }

    #[test]
    fn callouts_stay_drawn_as_callouts() {
        let page = Page::read("> [!NOTE]\n> Remember this.\n\n> A plain quote.\n");
        assert!(matches!(page.blocks[0].1, Shape::Other));
        assert!(matches!(page.blocks[1].1, Shape::Quote(_)));
    }

    #[test]
    fn nested_blocks_become_rows() {
        let source = "> A quote with a list:\n>\n> - item one\n> - item two\n\n- A list item with code:\n\n  ```sh\n  cargo run\n  cargo test\n  ```\n\n- A list item with a quote:\n\n  > quoted inside\n  > the item\n\n  And more text.\n";
        let page = Page::read(source);
        let texts: Vec<_> = page.leaves.iter().map(|l| l.flow.text.as_str()).collect();
        assert_eq!(
            texts,
            ["A quote with a list:", "item one", "item two", "A list item with code:", "cargo run\ncargo test", "A list item with a quote:", "quoted inside\nthe item", "And more text."]
        );
        let Shape::List(rows) = &page.blocks[0].1 else { panic!("{:?}", page.blocks[0].1) };
        assert!(matches!(rows[0].marker, Marker::Nothing) && rows[0].quote == Some((0, false)));
        assert!(matches!(rows[1].marker, Marker::Bullet) && rows[1].quote == Some((0, false)));
        let Kind::Item(item) = &page.leaves[1].kind else { panic!() };
        assert_eq!(item.next_prefix, "> - ");
        // Code in an item: its indent isn't drawn, and goes with the break.
        let code = &page.leaves[4];
        assert!(matches!(&code.kind, Kind::Code { lead, .. } if lead == "  "));
        let at = code.flow.text.find('\n').unwrap();
        assert_eq!(&source[code.flow.delete_after(at).unwrap()], "\n  ");
        let quote = &page.leaves[6].flow;
        assert_eq!(&source[quote.delete_after("quoted inside".len()).unwrap()], "\n  > ");
        // A quote in an item, and a later paragraph of it.
        assert!(matches!(&page.leaves[6].kind, Kind::Quote { lead } if lead == "  > "));
        assert!(matches!(&page.leaves[7].kind, Kind::Quote { lead } if lead == "  "));
        let Shape::List(rows) = &page.blocks[1].1 else { panic!() };
        assert_eq!(rows[3].quote, Some((0, true)));
        assert!(matches!(rows[4].marker, Marker::Continue) && rows[4].quote.is_none());
    }

    #[test]
    fn checkbox_updates_match_a_full_parse_and_reject_other_edits() {
        for source in ["- [ ] task\n", "- [ ]\n", "> - [ ] quoted\n", "- parent\n  - [ ] nested\n", "A [link][r].\n\n- [ ] task\n\n[r]: /target\n"] {
            let mut page = Page::read(source);
            let checked = source.replacen("[ ]", "[x]", 1);
            assert!(page.update_checkbox(source, &checked));
            assert_eq!(format!("{page:?}"), format!("{:?}", Page::read(&checked)));
            assert!(page.update_checkbox(&checked, source));
            assert_eq!(format!("{page:?}"), format!("{:?}", Page::read(source)));
            assert!(!page.update_checkbox(source, &source.replace("task", "work")));
            assert!(!page.update_checkbox(source, &source.replace("[ ]", "[?]")));
        }
    }

    #[test]
    fn chunked_parsing_preserves_markdown_context() {
        let cases = [
            ("multiline references", "A [link][a b].\n\n[A   B]:\n  /target\n  \"The title\"\n"),
            ("definition in code", "```md\n[fake]: /wrong\n```\n\nA [fake].\n"),
            ("footnotes", "A note.[^ONE]\n\n[^one]: First.\n\n    Second paragraph.\n"),
            ("HTML across blank lines", "<script>\nlet x = 1;\n\nlet y = 2;\n</script>\n\nAfter.\n"),
            ("HTML comments", "<!-- a comment\n\n# not a heading\n-->\n\nAfter.\n"),
            ("loose list after heading", "# Heading\n- one\n\n- two\n\nAfter.\n"),
            ("nested fences", "- outer\n  - inner\n\n    ```rust\n    fn a() {}\n\n    fn b() {}\n    ```\n\n- next\n"),
            ("mixed fence characters", "```~~~\nnot code\n\na paragraph\n\n~~~\ncode\n\nmore\n~~~\n"),
            ("CRLF and Unicode", "# नेपाली\r\n\r\nA café 😀.\r\n\r\n- first\r\n\r\n- second\r\n"),
            ("nested quotes", "> - one\n>\n>   ```sh\n>   run\n>\n>   more\n>   ```\n\nAfter.\n"),
            ("math and inline HTML", "A <b>word</b> and $x^2$.\n\n$$\nx+y\n\nz\n$$\n\nAfter.\n"),
        ];
        let options = crate::parse_options();
        let mut failed = Vec::new();
        for (name, source) in cases {
            let whole = markdown::to_mdast(source, &options).unwrap();
            let parts = parse(source);
            if whole.children() != parts.children() { failed.push(name); }
        }
        assert!(failed.is_empty(), "context changed in {failed:?}");
    }

    #[test]
    fn adjacent_chunk_boundaries_preserve_structure_and_positions() {
        let fragments = [
            "A **paragraph** with café and 😀.", "# Heading", "# Heading\n- one",
            "- one\n\n- two", "1. one\n2. two", "- outer\n  - inner",
            "> quote\n>\n> more", "    indented\n\n    code", "Setext\n------",
            "| a | b |\n|---|---|\n| 1 | 2 |", "```rust\nfn a() {}\n\nfn b() {}\n```",
            "~~~text\ncode\n\nmore\n~~~", "```unclosed\ncode", "$$\nx^2\n\ny\n$$",
            "---", "-", "1.", "- item\n\n  continuation", "> - item\n>   more",
        ];
        let options = crate::parse_options();
        for first in fragments {
            for second in fragments {
                let source = format!("{first}\n\n{second}\n\nEnd.\n");
                let whole = markdown::to_mdast(&source, &options).unwrap();
                let parts = parse(&source);
                assert_eq!(parts.children(), whole.children(), "boundary in {source:?}");
            }
        }
    }

    #[test]
    fn parsing_in_parts_reads_as_the_whole() {
        let source = "# Title\n\nA [ref link][gfm] and a note.[^1]\n\n```rust\nfn a() {}\n\nfn b() {}\n```\n\n$$\nx^2\n\ny\n$$\n\n- one\n\n- two\n  more of two\n\n  ```sh\n  run\n  ```\n- three\n\n1. first\n2. second\n\n> quote\n>\n> more\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n<div>\nhtml\n</div>\n\n    indented code\n\n    more of it\n\nSetext\n------\n\n[gfm]: https://github.github.com/gfm/\n\n[^1]: The note,\n    on two lines.\n\nEnd.\n";
        let options = crate::parse_options();
        let whole = markdown::to_mdast(source, &options).unwrap();
        let parts = parse(source);
        let shape = |tree: &Node| -> Vec<(String, usize, usize)> {
            tree.children()
                .unwrap()
                .iter()
                .map(|n| {
                    let p = n.position().unwrap();
                    (format!("{:?}", std::mem::discriminant(n)), p.start.offset, p.end.offset)
                })
                .collect()
        };
        assert_eq!(shape(&parts), shape(&whole));
        // Reference links and footnotes still find what they refer to.
        let page = Page::read(source);
        let linked = page.leaves.iter().find(|l| l.flow.text.contains("ref link")).unwrap();
        assert!(linked.flow.link_at(3).is_some());
        assert!(linked.flow.text.contains('¹'));
    }

    #[test]
    #[ignore]
    fn timing_reading_large_pages() {
        let unit = "# Heading\n\nSome **bold** and *italic* text with a [link](https://x.y) and `code`.\n\n- [ ] a task\n- item two\n\n> a quote\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n```rust\nfn main() {}\n```\n\n";
        for kb in [256usize, 1024, 4096] {
            let source = unit.repeat(kb * 1024 / unit.len());
            let started = std::time::Instant::now();
            let page = Page::read(&source);
            eprintln!("{kb} KB: {} blocks, {} leaves, read in {:?}", page.blocks.len(), page.leaves.len(), started.elapsed());
        }
    }

    #[test]
    fn unsupported_parts_fall_back_on_their_own() {
        // A rule inside one list item: that item is drawn whole, the
        // items either side stay rows, and ordered numbers keep counting.
        let page = Page::read("1. one\n\n2. two\n\n   ---\n\n3. three\n");
        assert!(matches!(page.blocks[0].1, Shape::List(_)));
        assert!(matches!(page.blocks[1].1, Shape::Other));
        assert!(matches!(page.blocks[2].1, Shape::List(_)));
        let texts: Vec<_> = page.leaves.iter().map(|l| l.flow.text.as_str()).collect();
        assert_eq!(texts, ["one", "three"]);
        let Shape::List(rows) = &page.blocks[2].1 else { panic!("{:?}", page.blocks[2].1) };
        assert!(matches!(rows[0].marker, Marker::Number(3)), "{:?}", rows[0].marker);
        // A heading in a quote: the heading is drawn whole, the quote's
        // text stays a quote.
        let page = Page::read("> # Head\n> text\n");
        assert!(matches!(page.blocks[0].1, Shape::Other));
        assert!(matches!(page.blocks[1].1, Shape::Quote(_)));
        assert_eq!(page.leaves[0].flow.text, "text");
        // A footnote of two paragraphs: the first under its number, the
        // second as its own line.
        let page = Page::read("Mark.[^1]\n\n[^1]: First.\n\n    Second para.\n");
        assert!(matches!(page.blocks[1].1, Shape::Note { .. }));
        assert!(matches!(page.blocks[2].1, Shape::Text(_)));
        assert_eq!(page.leaves[2].flow.text, "Second para.");
        // A definition is not a block on the page.
        let page = Page::read("Body.\n\n[gfm]: https://example.com\n");
        assert_eq!(page.blocks.len(), 1);
        assert!(matches!(page.blocks[0].1, Shape::Text(_)));
        // Blocks never overlap, wherever they fell back.
        for source in [
            "1. one\n\n2. two\n\n   ---\n\n3. three\n",
            "> # Head\n> text\n",
            "Mark.[^1]\n\n[^1]: First.\n\n    Second para.\n",
        ] {
            let page = Page::read(source);
            let mut previous = 0;
            for (range, _) in &page.blocks {
                assert!(previous <= range.start && range.start <= range.end && range.end <= source.len(), "{range:?}");
                previous = range.end;
            }
        }
    }

    #[test]
    fn definition_and_fence_edits_require_full_context() {
        for (before, after) in [
            ("See [it][a]\n\nHello\n\nMore\n\n[a]: old", "See [it][a]\n\nHello\n\nMore\n\n[a]: new"),
            ("``\n\nx\n\ny\n\nz", "```\n\nx\n\ny\n\nz"),
            ("~~\n\nx\n\ny\n\nz", "~~~\n\nx\n\ny\n\nz"),
            ("$\n\nx\n\ny\n\nz", "$$\n\nx\n\ny\n\nz"),
        ] {
            assert!(!Page::read(before).update_incremental(before, after));
            assert!(!Page::read(after).update_incremental(after, before));
        }
    }

    #[test]
    fn incremental_edits_at_unicode_block_ends() {
        for (old, new) in [("a", "aé"), ("你好", "你"), ("A👩‍💻", "A👩‍"), ("- item", "- item🙂")] {
            let mut page = Page::read(old);
            assert!(page.update_incremental(old, new));
            let full = Page::read(new);
            assert_eq!(page.blocks[0].0, full.blocks[0].0);
            assert_eq!(page.leaves[0].flow.text, full.leaves[0].flow.text);
        }
    }

    #[test]
    fn incremental_reads_match_whole_reads() {
        fn range_same(a: &Range<usize>, b: &Range<usize>, source: &str) -> bool {
            // Ranges may differ only by trailing newlines (a fragment
            // read ends its blocks a line earlier or later).
            let trim = |mut end: usize| {
                end = end.min(source.len());
                while end > 0 && source.as_bytes()[end - 1] == b'\n' {
                    end -= 1;
                }
                end
            };
            a.start == b.start && trim(a.end) == trim(b.end)
        }
        fn kind_same(a: &Kind, b: &Kind, source: &str) -> bool {
            match (a, b) {
                (Kind::Text { block: x }, Kind::Text { block: y }) => range_same(x, y, source),
                (Kind::Item(x), Kind::Item(y)) => {
                    x.line_start == y.line_start
                        && range_same(&x.prefix, &y.prefix, source)
                        && x.checkbox == y.checkbox
                        && x.next_prefix == y.next_prefix
                        && x.indent == y.indent
                        && range_same(&x.range, &y.range, source)
                }
                (Kind::Quote { lead: x }, Kind::Quote { lead: y }) => x == y,
                (Kind::Code { lang: x, lead: y }, Kind::Code { lang: z, lead: w }) => x == z && y == w,
                (Kind::Cell { row: x, col: y }, Kind::Cell { row: z, col: w }) => x == z && y == w,
                _ => false,
            }
        }
        fn same(a: &Page, b: &Page, source: &str) -> bool {
            a.blocks.len() == b.blocks.len()
                && a.blocks.iter().zip(&b.blocks).all(|((ra, sa), (rb, sb))| {
                    range_same(ra, rb, source) && format!("{sa:?}") == format!("{sb:?}")
                })
                && a.leaves.len() == b.leaves.len()
                && a.leaves.iter().zip(&b.leaves).all(|(x, y)| {
                    x.span == y.span && x.flow.text == y.flow.text && kind_same(&x.kind, &y.kind, source)
                })
        }
        let mut source = "# Title\n\nFirst para with a [link][gfm] and a note.[^1] More text here.\n\n- [ ] task one\n- item two\n\n> a quote\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n```rust\nlet x = 1;\n```\n\nLast para to edit in.\n\n[gfm]: https://example.com\n\n[^1]: The footnote text.\n".to_string();
        let mut page = Page::read(&source);
        // (replace range in the text, replacement)
        let edits: Vec<(Range<usize>, &str)> = vec![
            (source.find("More text").unwrap()..source.find("More text").unwrap(), "some "),
            (source.find("item two").unwrap() + 4..source.find("item two").unwrap() + 4, "X"),
            (source.find("a quote").unwrap()..source.find("a quote").unwrap() + 1, "A"),
            (source.find("| 2 |").unwrap() + 2..source.find("| 2 |").unwrap() + 3, "7"),
            (source.find("let x").unwrap() + 6..source.find("let x").unwrap() + 7, "2"),
            (source.find("Last para").unwrap()..source.find("Last para").unwrap(), "Inserted before. "),
        ];
        for (range, text) in edits {
            let old = source.clone();
            source.replace_range(range.clone(), text);
            assert!(page.update_incremental(&old, &source), "incremental refused {range:?} {text:?}");
            let whole = Page::read(&source);
            assert!(same(&page, &whole, &source), "edits diverged at {range:?} {text:?}:\n{source}");
        }
        // A reference link and a footnote number survive edits elsewhere.
        let linked = page.leaves.iter().find(|l| l.flow.text.contains("link")).unwrap();
        assert!(linked.flow.link_at(linked.flow.text.find("link").unwrap()).is_some());
        let noted = page.leaves.iter().find(|l| l.flow.text.contains("note.")).unwrap();
        assert!(noted.flow.text.contains('¹'));
        // Splitting and joining blocks (still one stretch at a time).
        for step in 0..2 {
            let at = if step == 0 {
                source.find("Last para").unwrap()
            } else {
                source.find("New para.\n\n").unwrap()
            };
            let range = if step == 0 { at..at } else { at..at + 11 };
            let text = if step == 0 { "New para.\n\n" } else { "" };
            let old = source.clone();
            source.replace_range(range.clone(), text);
            assert!(page.update_incremental(&old, &source), "split/join refused {range:?}");
            let whole = Page::read(&source);
            assert!(same(&page, &whole, &source), "split/join diverged:\n{source}");
        }
    }

    #[test]
    fn lists_become_rows_of_leaves() {
        let source = "# Plan\n\n- [ ] pack **bags**\n- [x] book\n  - nested\n1. one\n\n| a |\n|---|\n";
        let page = Page::read(source);
        let texts: Vec<_> = page.leaves.iter().map(|l| l.flow.text.as_str()).collect();
        assert_eq!(texts, ["Plan", "pack bags", "book", "nested", "one", "a"]);
        let Shape::List(rows) = &page.blocks[1].1 else { panic!("{:?}", page.blocks[1].1) };
        assert!(matches!(rows[0].marker, Marker::Task(false)));
        assert!(matches!(rows[1].marker, Marker::Task(true)));
        assert_eq!(rows[2].depth, 1);
        // The table's cells are lines of their own.
        assert!(matches!(page.blocks.last().unwrap().1, Shape::Table { .. }));
        let Kind::Item(item) = &page.leaves[1].kind else { panic!() };
        assert_eq!(&source[item.checkbox.clone().unwrap().0], "[ ]");
        assert_eq!(item.next_prefix, "- [ ] ");
        // The caret in an item's text finds that item.
        let at = source.find("bags").unwrap();
        assert_eq!(page.leaf_at(at), Some(1));
    }
}
