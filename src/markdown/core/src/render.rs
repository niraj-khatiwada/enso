//! GPUI text nodes and caret geometry for editable Markdown.
use crate::Flow;
use gpui_kit::base::text::editor_host::{BlockNode, InlineNode, LeafGeometry, Paragraph};
use gpui_kit::component::text::TextView;
use gpui_kit::{Bounds, DefiniteLength, ElementId, Pixels, SharedString, Styled, Window, px, size};
use std::ops::Range;

/// A selectable Markdown view. Give each instance a stable ID within its
/// parent. Hosts can attach their own link handlers, plugins and typography.
pub fn view(id: impl Into<ElementId>, source: impl Into<SharedString>) -> TextView {
    TextView::markdown(id, source).w_full().selectable(true)
}

/// A line of text drawn from its flow, reporting its layout under `key`
/// so clicks, the caret and the selection can find its letters.
pub fn flow_node(flow: &Flow, key: u64) -> BlockNode {
    flow_node_selected(flow, key, None, px(680.), false)
}

/// The same, with drawn text `selected` selected: its highlight (a
/// `<mark>` colour) drops out there, or it would hide the selection.
pub fn flow_node_selected(
    flow: &Flow,
    key: u64,
    selected: Option<&Range<usize>>,
    line: Pixels,
    done: bool,
) -> BlockNode {
    let mut marks = Vec::new();
    for (range, mark) in &flow.marks {
        match selected
            .filter(|s| mark.highlight.is_some() && s.start < range.end && range.start < s.end)
        {
            Some(s) => {
                let mut plain = mark.clone();
                plain.highlight = None;
                if range.start < s.start {
                    marks.push((range.start..s.start, mark.clone()));
                }
                marks.push((range.start.max(s.start)..range.end.min(s.end), plain));
                if s.end < range.end {
                    marks.push((s.end..range.end, mark.clone()));
                }
            }
            None => marks.push((range.clone(), mark.clone())),
        }
    }
    if done {
        // Marks only cover styled runs. Fill the plain portions too.
        let strike = gpui_kit::base::text::editor_host::TextMark {
            strikethrough: true,
            ..Default::default()
        };
        let mut from = 0;
        let mut plain = Vec::new();
        for (run, mark) in &mut marks {
            if from < run.start {
                plain.push((from..run.start, strike.clone()));
            }
            mark.strikethrough = true;
            from = from.max(run.end);
        }
        if from < flow.text.len() {
            plain.push((from..flow.text.len(), strike));
        }
        marks.extend(plain);
        marks.sort_by_key(|(r, _)| r.start);
    }
    marks.retain(|(r, m)| {
        !r.is_empty() && *m != gpui_kit::base::text::editor_host::TextMark::default()
    });
    let mut paragraph = Paragraph::default();
    // Text, and images in it: each run of text with its own marks.
    let mut from = 0;
    let run = |paragraph: &mut Paragraph, range: Range<usize>| {
        if range.is_empty() {
            return;
        }
        let marks = marks
            .iter()
            .filter(|(r, _)| r.start < range.end && range.start < r.end)
            .map(|(r, m)| {
                (
                    r.start.max(range.start) - range.start..r.end.min(range.end) - range.start,
                    m.clone(),
                )
            })
            .collect();
        paragraph.push(InlineNode::new(flow.text[range].to_string()).marks(marks));
    };
    // Pixels, or `50%` of the line (in pixels: a relative size would be
    // of the image's own box).
    let length = |value: &Option<String>| -> Option<DefiniteLength> {
        let value = value.as_deref()?.trim();
        match value.strip_suffix('%') {
            Some(percent) => percent
                .trim()
                .parse::<f32>()
                .ok()
                .map(|p| (line * (p / 100.)).into()),
            None => value
                .trim_end_matches("px")
                .parse::<f32>()
                .ok()
                .map(|p| px(p).min(line).into()),
        }
    };
    for picture in &flow.images {
        run(&mut paragraph, from..picture.shown.start);
        let mut image = gpui_kit::base::text::editor_host::ImageNode::default();
        image.url = picture.url.clone().into();
        image.alt = (!picture.alt.is_empty()).then(|| picture.alt.clone().into());
        image.width = length(&picture.width);
        image.height = length(&picture.height);
        // Its own size, at most the line's width (a photo is often far
        // wider).
        if image.width.is_none() && image.height.is_none() {
            image.width = Some(line.min(px(240.)).into());
        }
        paragraph.push(InlineNode::image(image));
        from = picture.shown.end;
    }
    run(&mut paragraph, from..flow.text.len());
    let paragraph = paragraph.with_leaf_key(key);
    match flow.heading {
        Some(level) => BlockNode::Heading {
            level,
            children: paragraph,
            span: None,
        },
        None => BlockNode::Paragraph(paragraph),
    }
}
/// A blank line has no glyphs, so the platform may report an estimated
/// caret height. Measure the same font the first character will use.
#[derive(Clone, Copy, Default)]
pub struct CaretMetrics {
    body_height: Pixels,
}

impl CaretMetrics {
    pub fn for_body(window: &Window, family: SharedString, size: Pixels) -> Self {
        let mut run = window.text_style().to_run(1);
        run.font.family = family;
        let line = window
            .text_system()
            .shape_line("a".into(), size, &[run], None);
        Self {
            body_height: line.ascent + line.descent,
        }
    }

    /// Use the same rectangle for painting, scrolling and IME placement.
    pub fn bounds(self, geometry: &LeafGeometry, index: usize) -> Bounds<Pixels> {
        let line = geometry.line_height();
        let height = if geometry.is_empty() && self.body_height > px(0.) {
            self.body_height.min(line)
        } else {
            geometry.caret_height()
        };
        let mut top = geometry.position_for_index(index);
        top.y += (line - height) / 2.;
        Bounds::new(top, size(px(1.5), height))
    }
}
