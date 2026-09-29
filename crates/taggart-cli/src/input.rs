//! Splitting input into blocks.
//!
//! A block is one command or one piece of claim text. An unindented line
//! starts a block and the indented lines under it belong to it, so a claim
//! header and its entries are one write. `:{` ... `:}` takes lines verbatim:
//! right after a command that takes content (`:commit`, `:observe`) they are
//! its content, and anywhere else they are one block of claim text. Blank
//! lines end a block; unindented `;` lines are comments.

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Block {
    /// The 1-based line the block starts on.
    pub line: usize,
    pub head: String,
    pub body: Vec<String>,
}

impl Block {
    pub fn text(&self) -> String {
        let mut out = self.head.clone();
        for l in &self.body {
            out.push('\n');
            out.push_str(l);
        }
        out
    }

    pub fn takes_content(&self) -> bool {
        takes_content(&self.head)
    }
}

/// Whether a command line takes a content block.
pub fn takes_content(head: &str) -> bool {
    matches!(head.split_whitespace().next(), Some(":commit" | ":observe" | ":refresh"))
}

fn indented(line: &str) -> bool {
    line.starts_with(' ') || line.starts_with('\t')
}

pub fn split(text: &str) -> Result<Vec<Block>, String> {
    let mut blocks: Vec<Block> = Vec::new();
    // Whether indented lines still continue the last block.
    let mut open = false;
    let mut raw: Option<(usize, Vec<String>)> = None;
    for (i, line) in text.lines().enumerate() {
        let n = i + 1;
        let trimmed = line.trim();
        if let Some((start, lines)) = &mut raw {
            if trimmed != ":}" {
                lines.push(line.to_string());
                continue;
            }
            let (start, lines) = (*start, std::mem::take(lines));
            raw = None;
            match blocks.last_mut() {
                Some(b) if open && b.takes_content() && b.body.is_empty() => b.body = lines,
                _ => {
                    let mut lines = lines.into_iter().skip_while(|l| l.trim().is_empty());
                    if let Some(head) = lines.next() {
                        blocks.push(Block { line: start + 1, head, body: lines.collect() });
                    }
                }
            }
            open = false;
            continue;
        }
        if trimmed.is_empty() || (!indented(line) && trimmed.starts_with(';')) {
            open = false;
            continue;
        }
        if trimmed == ":{" {
            raw = Some((n, Vec::new()));
            continue;
        }
        if trimmed == ":}" {
            return Err(format!("line {n}: `:}}` without `:{{`"));
        }
        if indented(line) {
            match blocks.last_mut() {
                Some(b) if open => b.body.push(line.trim_end().to_string()),
                _ => return Err(format!("line {n}: an indented line with no header above it")),
            }
            continue;
        }
        blocks.push(Block { line: n, head: line.trim_end().to_string(), body: Vec::new() });
        open = true;
    }
    if let Some((start, _)) = raw {
        return Err(format!("line {start}: `:{{` is never closed"));
    }
    Ok(blocks)
}

/// Whether interactive input so far is unfinished: inside `:{`, or a
/// command that takes content whose content has not ended with `:}` or a
/// blank line.
pub fn needs_more(buffer: &str) -> bool {
    let mut depth = false;
    for l in buffer.lines() {
        match l.trim() {
            ":{" if !depth => depth = true,
            ":}" if depth => depth = false,
            _ => {}
        }
    }
    if depth {
        return true;
    }
    let last = buffer.lines().last().unwrap_or("");
    if last.trim() == ":}" || last.trim().is_empty() {
        return false;
    }
    match split(buffer).ok().and_then(|b| b.last().cloned()) {
        Some(b) => b.takes_content(),
        None => false,
    }
}

/// Lines with their common leading indentation removed.
pub fn dedent(lines: &[String]) -> String {
    let margin =
        lines.iter().filter(|l| !l.trim().is_empty()).map(|l| l.len() - l.trim_start().len()).min().unwrap_or(0);
    let body: Vec<&str> = lines.iter().map(|l| if l.len() >= margin { &l[margin..] } else { l.trim_start() }).collect();
    body.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn heads(text: &str) -> Vec<String> {
        split(text).unwrap().into_iter().map(|b| b.head).collect()
    }

    #[test]
    fn a_header_and_its_indented_lines_are_one_block() {
        let blocks = split("mod:a MUST IS Module\n  HAS gloss: \"a\"\n  REQUIRES cap:x\nmod:b IS Module\n").unwrap();
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0].text(), "mod:a MUST IS Module\n  HAS gloss: \"a\"\n  REQUIRES cap:x");
        assert_eq!(blocks[1].line, 4);
    }

    #[test]
    fn blank_lines_and_comments_separate_blocks() {
        assert_eq!(heads("; a comment\n:find a B c\n\nmod:a IS Module\n"), vec![":find a B c", "mod:a IS Module"]);
        assert!(split("mod:a IS Module\n\n  REQUIRES cap:x\n").is_err(), "a blank line closes the block");
    }

    #[test]
    fn braces_give_a_content_command_its_content() {
        let blocks = split(":commit mod:a\n:{\nmod:a IS Module\n\nmod:a REQUIRES cap:x\n:}\n:jobs\n").unwrap();
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0].body, vec!["mod:a IS Module", "", "mod:a REQUIRES cap:x"]);
        assert_eq!(blocks[1].head, ":jobs");
    }

    #[test]
    fn braces_elsewhere_are_one_block_of_claim_text() {
        let blocks = split(":jobs\n:{\nmod:a IS Module\nmod:a REQUIRES cap:x\n:}\n").unwrap();
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[1].text(), "mod:a IS Module\nmod:a REQUIRES cap:x");
        assert_eq!(blocks[1].line, 3);
    }

    #[test]
    fn indented_content_is_dedented() {
        let blocks = split(":observe mod:a\n  mod:a IS Module\n    HAS gloss: \"x\"\n").unwrap();
        assert_eq!(dedent(&blocks[0].body), "mod:a IS Module\n  HAS gloss: \"x\"");
    }

    #[test]
    fn unbalanced_braces_are_errors() {
        assert!(split(":{\nmod:a IS Module\n").unwrap_err().contains("never closed"));
        assert!(split(":}\n").is_err());
        assert!(split("  REQUIRES cap:x\n").is_err());
    }

    #[test]
    fn interactive_input_waits_for_content_and_closing_braces() {
        assert!(!needs_more("mod:a IS Module\n"));
        assert!(!needs_more(":jobs\n"));
        assert!(needs_more(":commit mod:a\n"));
        assert!(needs_more(":commit mod:a\n  mod:a IS Module\n"));
        assert!(!needs_more(":commit mod:a\n  mod:a IS Module\n\n"));
        assert!(needs_more(":{\nmod:a IS Module\n"));
        assert!(!needs_more(":commit mod:a\n:{\nmod:a IS Module\n:}\n"));
    }
}
