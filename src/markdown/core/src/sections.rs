//! Bounded, source-preserving section indexing for large Markdown documents.
use std::ops::Range;

pub const SECTION_BYTES: usize = 2048;
const EXTENSION_BYTES: usize = 16 * 1024;

/// Look ahead only at extension openers, within a fixed parsing budget.
fn extension_end(source: &str, offset: usize) -> Option<usize> {
    let rest = &source[offset..];
    let first = rest.split_inclusive('\n').next()?;
    let trimmed = first.trim();
    if trimmed.starts_with("$$") {
        if trimmed.len() > 4 && trimmed[2..].contains("$$") {
            return Some(offset + first.len());
        }
        let mut bytes = first.len();
        for line in rest[first.len()..].split_inclusive('\n') {
            bytes += line.len();
            if bytes > EXTENSION_BYTES {
                return None;
            }
            if line.trim_start().starts_with("$$") {
                return Some(offset + bytes);
            }
        }
    } else if let Some(marker) = trimmed.strip_prefix("> [!") {
        let end = marker.find(']')?;
        crate::callout::Kind::parse(&marker[..end])?;
        let mut bytes = first.len();
        for line in rest[first.len()..].split_inclusive('\n') {
            if !line.trim_start().starts_with('>') {
                break;
            }
            bytes += line.len();
            if bytes > EXTENSION_BYTES {
                return None;
            }
        }
        return Some(offset + bytes);
    }
    None
}

pub struct Section {
    pub range: Range<usize>,
    pub prefix: String,
    pub suffix: String,
}

/// Indexing runs on the file-loading worker; no Markdown AST is constructed.
pub fn index(source: &str) -> Vec<Section> {
    let mut sections = Vec::new();
    let mut start = 0;
    let mut offset = 0;
    let mut fence: Option<(char, usize, String)> = None;
    let mut prefix = String::new();
    let mut protected_end = 0;
    for line in source.split_inclusive('\n') {
        if offset >= protected_end && fence.is_none() {
            if let Some(end) = extension_end(source, offset) {
                // Keep an equation or small callout in one parsing unit.
                if offset > start {
                    sections.push(Section {
                        range: start..offset,
                        prefix,
                        suffix: String::new(),
                    });
                    prefix = String::new();
                    start = offset;
                }
                protected_end = end;
            }
        }
        // Flush before the next line exceeds the synchronous parsing budget.
        // Prefer paragraph boundaries below, but never require an enormous
        // paragraph or a single long line to be laid out as one element.
        if offset >= protected_end && offset > start && offset - start + line.len() > SECTION_BYTES
        {
            let suffix = fence
                .as_ref()
                .map(|(c, n, _)| format!("\n{}\n", c.to_string().repeat(*n)))
                .unwrap_or_default();
            sections.push(Section {
                range: start..offset,
                prefix,
                suffix,
            });
            prefix = fence
                .as_ref()
                .map(|(_, _, opening)| format!("{opening}\n"))
                .unwrap_or_default();
            start = offset;
        }
        let trimmed = line.trim_start_matches(' ');
        if line.len() - trimmed.len() <= 3 {
            let marker = trimmed.chars().next().unwrap_or(' ');
            if marker == '`' || marker == '~' {
                let count = trimmed.chars().take_while(|c| *c == marker).count();
                if count >= 3 && count <= 128 {
                    match &fence {
                        Some((open, length, _))
                            if *open == marker
                                && count >= *length
                                && trimmed[count..].trim().is_empty() =>
                        {
                            fence = None
                        }
                        None => {
                            fence = Some((
                                marker,
                                count,
                                trimmed.trim_end().chars().take(256).collect(),
                            ))
                        }
                        _ => {}
                    }
                }
            }
        }
        let end = offset + line.len();
        while offset >= protected_end && end - start > SECTION_BYTES {
            let mut boundary = start + SECTION_BYTES;
            while !source.is_char_boundary(boundary) {
                boundary -= 1;
            }
            let suffix = fence
                .as_ref()
                .map(|(c, n, _)| format!("\n{}\n", c.to_string().repeat(*n)))
                .unwrap_or_default();
            sections.push(Section {
                range: start..boundary,
                prefix,
                suffix,
            });
            prefix = fence
                .as_ref()
                .map(|(_, _, opening)| format!("{opening}\n"))
                .unwrap_or_default();
            start = boundary;
        }
        offset = end;
        if offset >= protected_end
            && offset - start >= SECTION_BYTES / 2
            && line.trim().is_empty()
            && fence.is_none()
        {
            sections.push(Section {
                range: start..offset,
                prefix,
                suffix: String::new(),
            });
            prefix = String::new();
            start = offset;
        }
    }
    if start < source.len() {
        sections.push(Section {
            range: start..source.len(),
            prefix,
            suffix: String::new(),
        });
    }
    sections
}
