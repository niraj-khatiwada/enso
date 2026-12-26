//! GitHub alerts and Obsidian callouts, parsed once with shared semantics for
//! the native reader and both export formats.
use markdown::mdast::Node;
use std::ops::Range;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Note,
    Tip,
    Important,
    Warning,
    Caution,
}
impl Kind {
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value.to_ascii_lowercase().as_str() {
            "note" | "info" | "todo" => Self::Note,
            "tip" | "hint" | "success" | "check" | "done" => Self::Tip,
            "important" | "abstract" | "summary" | "example" => Self::Important,
            "warning" | "attention" | "question" | "help" => Self::Warning,
            "caution" | "danger" | "error" | "failure" | "bug" => Self::Caution,
            _ => return None,
        })
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::Note => "note",
            Self::Tip => "tip",
            Self::Important => "important",
            Self::Warning => "warning",
            Self::Caution => "caution",
        }
    }
    pub fn title(self) -> &'static str {
        match self {
            Self::Note => "Note",
            Self::Tip => "Tip",
            Self::Important => "Important",
            Self::Warning => "Warning",
            Self::Caution => "Caution",
        }
    }
    pub fn accent(self, dark: bool) -> u32 {
        match (self, dark) {
            (Self::Note, false) => 0x0969da,
            (Self::Note, true) => 0x4493f8,
            (Self::Tip, false) => 0x1a7f37,
            (Self::Tip, true) => 0x3fb950,
            (Self::Important, false) => 0x8250df,
            (Self::Important, true) => 0xa371f7,
            (Self::Warning, false) => 0x9a6700,
            (Self::Warning, true) => 0xd29922,
            (Self::Caution, false) => 0xcf222e,
            (Self::Caution, true) => 0xf85149,
        }
    }
    pub fn rgb(self) -> (u8, u8, u8) {
        let n = self.accent(false);
        ((n >> 16) as u8, (n >> 8) as u8, n as u8)
    }
    pub fn tint(self) -> (u8, u8, u8) {
        let (r, g, b) = self.rgb();
        let mix = |v: u8| 255 - ((255 - v) as f32 * 0.07).round() as u8;
        (mix(r), mix(g), mix(b))
    }
}
#[derive(Clone)]
pub struct Callout {
    pub kind: Kind,
    pub title: String,
    pub children: Vec<Node>,
}
impl Callout {
    pub fn parse(node: &Node) -> Option<Self> {
        let Node::Blockquote(quote) = node else {
            return None;
        };
        let Node::Paragraph(paragraph) = quote.children.first()? else {
            return None;
        };
        let Node::Text(first) = paragraph.children.first()? else {
            return None;
        };
        let line = first.value.lines().next()?.trim();
        let content = line.strip_prefix("[!")?;
        let end = content.find(']')?;
        let kind = Kind::parse(&content[..end])?;
        let title = content[end + 1..].trim_start_matches(['+', '-']).trim();
        let title = if title.is_empty() {
            kind.title().into()
        } else {
            title.into()
        };
        let mut children = quote.children.clone();
        if let Node::Paragraph(p) = &mut children[0] {
            if let Node::Text(t) = &mut p.children[0] {
                t.value = t
                    .value
                    .split_once('\n')
                    .map_or("", |(_, rest)| rest)
                    .to_owned();
                if t.value.is_empty() {
                    p.children.remove(0);
                }
            }
            if p.children.is_empty() {
                children.remove(0);
            }
        }
        Some(Self {
            kind,
            title,
            children,
        })
    }
}

/// Strip one quote level and the marker line, recording every removed byte so
/// controls inside the panel still edit the correct original source ranges.
pub fn body_source(source: &str) -> (String, Vec<(Range<usize>, Range<usize>)>) {
    let mut text = String::new();
    let mut edits = Vec::new();
    let mut offset = 0;
    for (i, line) in source.split_inclusive('\n').enumerate() {
        let cut = if i == 0 {
            line.len()
        } else {
            let indent = line.bytes().take_while(|c| *c == b' ').count().min(3);
            if line.as_bytes().get(indent) == Some(&b'>') {
                indent + 1 + usize::from(line.as_bytes().get(indent + 1) == Some(&b' '))
            } else {
                0
            }
        };
        if cut > 0 {
            edits.push((text.len()..text.len(), offset..offset + cut));
        }
        text.push_str(&line[cut..]);
        offset += line.len();
    }
    (text, edits)
}
