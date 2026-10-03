//! Byte offsets to LSP positions and back. LSP counts columns in UTF-16
//! code units; the parsers count bytes.

use lsp_types::{Position, Range};

#[derive(Clone, Debug)]
pub struct LineIndex {
    starts: Vec<u32>,
    text: String,
}

impl LineIndex {
    pub fn new(text: &str) -> LineIndex {
        let starts = std::iter::once(0).chain(text.match_indices('\n').map(|(i, _)| i as u32 + 1)).collect();
        LineIndex { starts, text: text.to_string() }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// The 0-based line holding byte `offset`.
    pub fn line_of(&self, offset: u32) -> u32 {
        (self.starts.partition_point(|&s| s <= offset) - 1) as u32
    }

    /// The byte offset line `line` starts at.
    pub fn line_start(&self, line: u32) -> u32 {
        self.starts.get(line as usize).copied().unwrap_or(self.text.len() as u32)
    }

    /// The byte offset line `line` ends at, before its line break.
    pub fn line_end(&self, line: u32) -> u32 {
        let end = self.starts.get(line as usize + 1).map_or(self.text.len() as u32, |&s| s - 1);
        let start = self.line_start(line);
        if end > start && self.text.as_bytes()[end as usize - 1] == b'\r' {
            end - 1
        } else {
            end
        }
    }

    pub fn line_count(&self) -> u32 {
        self.starts.len() as u32
    }

    pub fn position(&self, offset: u32) -> Position {
        let offset = offset.min(self.text.len() as u32);
        let line = self.line_of(offset);
        let start = self.starts[line as usize] as usize;
        let character = self.text[start..floor_char(&self.text, offset as usize)].encode_utf16().count() as u32;
        Position { line, character }
    }

    pub fn range(&self, start: u32, end: u32) -> Range {
        Range { start: self.position(start), end: self.position(end) }
    }

    pub fn offset(&self, position: Position) -> u32 {
        let start = self.line_start(position.line) as usize;
        let end = self.line_end(position.line) as usize;
        let mut units = 0;
        for (i, c) in self.text[start..end].char_indices() {
            if units >= position.character {
                return (start + i) as u32;
            }
            units += c.len_utf16() as u32;
        }
        end as u32
    }

    /// UTF-16 length of `text[start..end]`.
    pub fn utf16_len(&self, start: u32, end: u32) -> u32 {
        self.text[start as usize..end as usize].encode_utf16().count() as u32
    }
}

fn floor_char(text: &str, mut i: usize) -> usize {
    while !text.is_char_boundary(i) {
        i -= 1;
    }
    i
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn positions_count_utf16() {
        let idx = LineIndex::new("a é\r\nb 𝄞 c\n");
        assert_eq!(idx.position(4), Position { line: 0, character: 3 });
        assert_eq!(idx.line_end(0), 4);
        assert_eq!(idx.position(12), Position { line: 1, character: 4 });
        assert_eq!(idx.offset(Position { line: 1, character: 4 }), 12);
        assert_eq!(idx.offset(Position { line: 1, character: 99 }), idx.line_end(1));
    }
}
