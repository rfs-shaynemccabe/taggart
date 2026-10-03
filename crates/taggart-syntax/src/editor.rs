//! Editor support, for the language server: tokens, the span of each term,
//! and a parse that carries on past errors.
//!
//! Tokens come from pest's parse tree, so an editor colours text the way the
//! store reads it. A block that does not parse is lexed roughly instead, so
//! one typo does not blank the rest of the file.

use pest::iterators::Pair;
use pest::Parser;
use taggart_model::Span;

use crate::ast::Document;
use crate::claim_grammar::{ClaimParser, Rule as C};
use crate::error::SyntaxError;
use crate::rule_grammar::{Rule as R, RuleParser};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum TokenKind {
    Comment,
    /// A `$label` used as a term.
    Label,
    /// A `$label:` that names the claim it starts.
    LabelDecl,
    Name,
    Verb,
    Modality,
    Negation,
    /// `HAS`, `UNLESS`.
    Keyword,
    /// The attribute of `HAS attr:`.
    Attribute,
    Tag,
    Context,
    Confidence,
    /// A double-quoted or backquoted literal.
    String,
    Number,
    Var,
    Operator,
    /// A call or shared-node head in rule text: `integrate(...)`, `Domain[...]`, `max(...)`.
    Function,
    /// `$(` and `)`.
    Punctuation,
}

/// A token, by byte offsets into the text lexed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Token {
    pub kind: TokenKind,
    pub start: u32,
    pub end: u32,
}

/// The part a term plays in its predicate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// The `$label:` a header declares.
    Label,
    Subject,
    /// The verb, or the attribute of `HAS attr:`.
    Relation,
    /// The object at this position of a comma list, or the value of a `HAS`.
    Object(usize),
}

/// Where a term of the document is: in block `block`, on its header line
/// (`entry` is `None`) or its indented line `entry`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TermSpan {
    pub block: usize,
    pub entry: Option<usize>,
    pub role: Role,
    pub start: u32,
    pub end: u32,
}

/// Claim text parsed for an editor: the blocks that parse, their tokens and
/// term spans, and an error for each block that does not.
#[derive(Clone, Debug)]
pub struct Parsed {
    pub document: Document,
    pub tokens: Vec<Token>,
    pub terms: Vec<TermSpan>,
    pub errors: Vec<SyntaxError>,
}

/// Parses claim text, carrying on past errors: the whole text if it parses,
/// else each block on its own. Tokens are sorted and cover comments too.
pub fn parse(src: &str) -> Parsed {
    let mut out = Parsed { document: Document { blocks: Vec::new() }, tokens: Vec::new(), terms: Vec::new(), errors: Vec::new() };
    if chunk(src, 0, 0, &mut out).is_err() {
        for (start, end, lines_before) in chunks(src) {
            let text = &src[start..end];
            if let Err(mut e) = chunk(text, start as u32, lines_before, &mut out) {
                e.span.start += start as u32;
                e.span.end += start as u32;
                e.span.line += lines_before;
                out.errors.push(e);
                rough(text, start as u32, &mut out.tokens);
            }
        }
    }
    finish(src, &mut out.tokens);
    out
}

/// The tokens of claim text, as [`parse`] finds them.
pub fn lex(src: &str) -> Vec<Token> {
    parse(src).tokens
}

/// The tokens of rule text (the content of a `HAS rule:` literal), and the
/// error if it does not parse, in which case the tokens are a rough lexing.
pub fn lex_rule(src: &str) -> (Vec<Token>, Option<SyntaxError>) {
    lex_rule_text(src, R::rule_text)
}

/// [`lex_rule`] for a query pattern: rule body text with no heads.
pub fn lex_pattern(src: &str) -> (Vec<Token>, Option<SyntaxError>) {
    lex_rule_text(src, R::pattern_text)
}

fn lex_rule_text(src: &str, entry: R) -> (Vec<Token>, Option<SyntaxError>) {
    let mut tokens = Vec::new();
    let error = match RuleParser::parse(entry, src) {
        Ok(pairs) => {
            for p in pairs {
                rule_leaf(p, &mut tokens);
            }
            let semantic = match entry {
                R::rule_text => crate::lower::rule(src).err(),
                _ => crate::lower::pattern(src).err(),
            };
            let mut arrows = Vec::new();
            gaps(src, &tokens, |start, text| {
                for (i, _) in text.match_indices("=>") {
                    arrows.push(Token { kind: TokenKind::Operator, start: (start + i) as u32, end: (start + i + 2) as u32 });
                }
            });
            tokens.extend(arrows);
            semantic
        }
        Err(e) => {
            rough(src, 0, &mut tokens);
            Some(SyntaxError::from_pest(e))
        }
    };
    tokens.sort_by_key(|t| (t.start, t.end));
    (tokens, error)
}

// ---------------------------------------------------------------- claims

fn chunk(text: &str, offset: u32, lines_before: u32, out: &mut Parsed) -> Result<(), SyntaxError> {
    let mut document = crate::lower::document(text)?;
    let file = ClaimParser::parse(C::file, text).expect("text that lowered parses").next().expect("file pair");
    let base = out.document.blocks.len();
    let mut walk = Walk { offset, tokens: &mut out.tokens, terms: &mut out.terms };
    for (i, block) in file.into_inner().filter(|p| p.as_rule() == C::block).enumerate() {
        walk.block(block, base + i);
    }
    for block in &mut document.blocks {
        shift(&mut block.span, offset, lines_before);
        shift(&mut block.header.predicate.span, offset, lines_before);
        for entry in &mut block.entries {
            shift(&mut entry.span, offset, lines_before);
        }
    }
    out.document.blocks.extend(document.blocks);
    Ok(())
}

fn shift(span: &mut Span, offset: u32, lines_before: u32) {
    span.start += offset;
    span.end += offset;
    span.line += lines_before;
}

/// Each block's text: from a line that starts a header to the next one,
/// outside quotes. Comments and blank lines stay with the block above.
/// Returns `(start, end, lines before start)`.
fn chunks(src: &str) -> Vec<(usize, usize, u32)> {
    let mut starts = vec![(0usize, 0u32)];
    let mut quote: Option<u8> = None;
    let mut line_start = 0usize;
    for (n, line) in src.split_inclusive('\n').enumerate() {
        let first = line.as_bytes().first().copied();
        let header = quote.is_none() && !matches!(first, None | Some(b' ' | b'\t' | b';' | b'\r' | b'\n'));
        if header && line_start > 0 {
            starts.push((line_start, n as u32));
        }
        for &b in line.as_bytes() {
            match quote {
                Some(q) if b == q => quote = None,
                Some(_) => {}
                None if b == b';' => break,
                None if b == b'"' || b == b'`' => quote = Some(b),
                None => {}
            }
        }
        line_start += line.len();
    }
    let mut out = Vec::new();
    for (i, &(start, lines)) in starts.iter().enumerate() {
        let end = starts.get(i + 1).map_or(src.len(), |s| s.0);
        out.push((start, end, lines));
    }
    out
}

struct Walk<'a> {
    offset: u32,
    tokens: &'a mut Vec<Token>,
    terms: &'a mut Vec<TermSpan>,
}

impl Walk<'_> {
    fn token(&mut self, kind: TokenKind, start: usize, end: usize) {
        self.tokens.push(Token { kind, start: self.offset + start as u32, end: self.offset + end as u32 });
    }

    fn term<T: pest::RuleType>(&mut self, block: usize, entry: Option<usize>, role: Role, pair: &Pair<'_, T>) {
        let s = pair.as_span();
        self.terms.push(TermSpan { block, entry, role, start: self.offset + s.start() as u32, end: self.offset + s.end() as u32 });
    }

    fn block(&mut self, pair: Pair<'_, C>, block: usize) {
        let mut entry = 0;
        for p in pair.into_inner() {
            match p.as_rule() {
                C::header => {
                    for h in p.into_inner() {
                        match h.as_rule() {
                            C::label_decl => {
                                let label = h.into_inner().next().expect("label_decl holds a label");
                                self.term(block, None, Role::Label, &label);
                                let s = label.as_span();
                                self.token(TokenKind::LabelDecl, s.start(), s.end());
                            }
                            C::predicate => self.predicate(h, block, None),
                            _ => {
                                self.term(block, None, Role::Subject, &h);
                                self.leaf(h);
                            }
                        }
                    }
                }
                C::entry => {
                    let pred = p.into_inner().next().expect("entry holds a predicate");
                    self.predicate(pred, block, Some(entry));
                    entry += 1;
                }
                _ => {}
            }
        }
    }

    fn predicate(&mut self, pair: Pair<'_, C>, block: usize, entry: Option<usize>) {
        for p in pair.into_inner() {
            match p.as_rule() {
                C::has_pred => {
                    for (i, x) in p.into_inner().enumerate() {
                        match x.as_rule() {
                            C::name if i == 1 => {
                                self.term(block, entry, Role::Relation, &x);
                                let s = x.as_span();
                                self.token(TokenKind::Attribute, s.start(), s.end());
                            }
                            C::values => {
                                for (j, v) in x.into_inner().enumerate() {
                                    self.term(block, entry, Role::Object(j), &v);
                                    for atom in v.into_inner() {
                                        self.leaf(atom);
                                    }
                                }
                            }
                            _ => self.leaf(x),
                        }
                    }
                }
                C::verb_pred => {
                    for x in p.into_inner() {
                        match x.as_rule() {
                            C::verb => {
                                self.term(block, entry, Role::Relation, &x);
                                self.leaf(x);
                            }
                            _ => {
                                for (j, o) in x.into_inner().enumerate() {
                                    self.term(block, entry, Role::Object(j), &o);
                                    self.leaf(o);
                                }
                            }
                        }
                    }
                }
                _ => self.leaf(p),
            }
        }
    }

    fn leaf(&mut self, pair: Pair<'_, C>) {
        let s = pair.as_span();
        let kind = match pair.as_rule() {
            C::name => TokenKind::Name,
            C::label => TokenKind::Label,
            C::tag => TokenKind::Tag,
            C::var => TokenKind::Var,
            C::backtick | C::string => TokenKind::String,
            C::number => TokenKind::Number,
            C::op => TokenKind::Operator,
            C::verb => TokenKind::Verb,
            C::modality => TokenKind::Modality,
            C::negation => TokenKind::Negation,
            C::has_kw => TokenKind::Keyword,
            C::context => TokenKind::Context,
            C::confidence => TokenKind::Confidence,
            C::claim_ref => {
                self.token(TokenKind::Punctuation, s.start(), s.start() + 2);
                for p in pair.into_inner() {
                    self.leaf(p);
                }
                self.token(TokenKind::Punctuation, s.end() - 1, s.end());
                return;
            }
            _ => {
                for p in pair.into_inner() {
                    self.leaf(p);
                }
                return;
            }
        };
        self.token(kind, s.start(), s.end());
    }
}

// ---------------------------------------------------------------- rules

fn rule_leaf(pair: Pair<'_, R>, out: &mut Vec<Token>) {
    let s = pair.as_span();
    let mut push = |kind, start: usize, end: usize| out.push(Token { kind, start: start as u32, end: end as u32 });
    let kind = match pair.as_rule() {
        R::var => TokenKind::Var,
        R::name => TokenKind::Name,
        R::verb => TokenKind::Verb,
        R::modality => TokenKind::Modality,
        R::has_kw | R::unless_kw => TokenKind::Keyword,
        R::cmp => TokenKind::Operator,
        R::backtick | R::string => TokenKind::String,
        R::number => TokenKind::Number,
        R::applied | R::shared => {
            let mut inner = pair.into_inner();
            if let Some(name) = inner.next() {
                let n = name.as_span();
                push(TokenKind::Function, n.start(), n.end());
            }
            for p in inner {
                rule_leaf(p, out);
            }
            return;
        }
        R::max_mod => {
            push(TokenKind::Function, s.start(), s.start() + 3);
            for p in pair.into_inner() {
                rule_leaf(p, out);
            }
            return;
        }
        R::claim_ref => {
            push(TokenKind::Punctuation, s.start(), s.start() + 2);
            push(TokenKind::Punctuation, s.end() - 1, s.end());
            for p in pair.into_inner() {
                rule_leaf(p, out);
            }
            return;
        }
        _ => {
            for p in pair.into_inner() {
                rule_leaf(p, out);
            }
            return;
        }
    };
    push(kind, s.start(), s.end());
}

// ---------------------------------------------------------------- shared

/// Calls `f` with each stretch of `src` no token covers.
fn gaps(src: &str, tokens: &[Token], mut f: impl FnMut(usize, &str)) {
    let mut sorted: Vec<&Token> = tokens.iter().collect();
    sorted.sort_by_key(|t| t.start);
    let mut at = 0usize;
    for t in sorted {
        let start = t.start as usize;
        if start > at {
            f(at, &src[at..start]);
        }
        at = at.max(t.end as usize);
    }
    if at < src.len() {
        f(at, &src[at..]);
    }
}

/// Adds a token for each comment, which pest skips, and sorts.
fn finish(src: &str, tokens: &mut Vec<Token>) {
    let mut comments = Vec::new();
    gaps(src, tokens, |start, text| {
        let mut from = 0;
        while let Some(i) = text[from..].find(';') {
            let begin = from + i;
            let end = text[begin..].find('\n').map_or(text.len(), |j| begin + j);
            let end = if text[..end].ends_with('\r') { end - 1 } else { end };
            comments.push(Token { kind: TokenKind::Comment, start: (start + begin) as u32, end: (start + end) as u32 });
            from = end.max(begin + 1);
        }
    });
    tokens.extend(comments);
    tokens.sort_by_key(|t| (t.start, t.end));
}

fn name_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'/' | b'.' | b'@' | b'~' | b'#' | b'*')
}

/// A rough lexing of text that does not parse: the same token shapes, with
/// verbs told from names by case alone. Comments are left for [`finish`].
fn rough(src: &str, offset: u32, out: &mut Vec<Token>) {
    let b = src.as_bytes();
    let mut push = |kind, start: usize, end: usize| {
        out.push(Token { kind, start: offset + start as u32, end: offset + end as u32 });
    };
    let take = |mut i: usize, colon: bool| {
        while i < b.len() && (name_byte(b[i]) || (colon && b[i] == b':' && b.get(i + 1).is_some_and(|&c| name_byte(c)))) {
            i += 1;
        }
        i
    };
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        match c {
            b';' => {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
            }
            b'"' | b'`' => {
                let end = b[i + 1..].iter().position(|&x| x == c).map_or(b.len(), |j| i + j + 2);
                push(TokenKind::String, i, end);
                i = end;
            }
            b'$' if b.get(i + 1) == Some(&b'(') => {
                push(TokenKind::Punctuation, i, i + 2);
                i += 2;
            }
            b')' => {
                push(TokenKind::Punctuation, i, i + 1);
                i += 1;
            }
            b'$' | b'#' | b'?' => {
                let end = take(i + 1, c == b'$');
                let kind = match c {
                    b'$' if b.get(end) == Some(&b':') => TokenKind::LabelDecl,
                    b'$' => TokenKind::Label,
                    b'#' => TokenKind::Tag,
                    _ => TokenKind::Var,
                };
                push(kind, i, end.max(i + 1));
                i = end.max(i + 1);
            }
            b'@' => {
                let mut j = i + 1;
                while j < b.len() && (b[j] == b' ' || b[j] == b'\t') {
                    j += 1;
                }
                if b.get(j).is_some_and(u8::is_ascii_digit) {
                    let end = b[j..].iter().position(|&x| x == b'%').map_or(b.len(), |k| j + k + 1);
                    push(TokenKind::Confidence, i, end);
                    i = end;
                } else {
                    let end = take(i + 1, true);
                    push(TokenKind::Context, i, end.max(i + 1));
                    i = end.max(i + 1);
                }
            }
            b'0'..=b'9' => {
                let end = take(i, false);
                let end = if b.get(end) == Some(&b'%') { end + 1 } else { end };
                push(TokenKind::Number, i, end);
                i = end;
            }
            b'-' if b.get(i + 1).is_some_and(u8::is_ascii_digit) => {
                let end = take(i + 1, false);
                push(TokenKind::Number, i, end);
                i = end;
            }
            b'=' | b'>' | b'<' | b'+' | b'!' | b'-' => {
                let two = matches!(&b[i..(i + 2).min(b.len())], b"->" | b"=>" | b">=" | b"<=" | b"!=");
                let end = if two { i + 2 } else { i + 1 };
                push(TokenKind::Operator, i, end);
                i = end;
            }
            c if c.is_ascii_alphabetic() || c == b'_' => {
                let end = take(i, true);
                let word = &src[i..end];
                let kind = match word {
                    "NOT" => TokenKind::Negation,
                    "HAS" | "UNLESS" => TokenKind::Keyword,
                    w if taggart_model::Modality::from_keyword(w).is_some() => TokenKind::Modality,
                    w if w.as_bytes()[0].is_ascii_uppercase()
                        && w.bytes().all(|x| x.is_ascii_uppercase() || x.is_ascii_digit() || x == b'-') =>
                    {
                        TokenKind::Verb
                    }
                    _ => TokenKind::Name,
                };
                push(kind, i, end);
                i = end;
            }
            _ => i += 1,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(src: &str, tokens: &[Token]) -> Vec<(TokenKind, String)> {
        tokens.iter().map(|t| (t.kind, src[t.start as usize..t.end as usize].to_string())).collect()
    }

    #[test]
    fn tokens_follow_the_grammar() {
        let src = "; a dialect\n$d: dialect/x MUST IS Dialect ; trailing\n  HAS gloss: \"x y\" @kernel:k #t\n  NOT REQUIRES cap:x, $(a IS B) @ 80%\n";
        let p = parse(src);
        assert!(p.errors.is_empty(), "{:?}", p.errors);
        use TokenKind::*;
        assert_eq!(
            kinds(src, &p.tokens),
            [
                (Comment, "; a dialect".into()),
                (LabelDecl, "$d".into()),
                (Name, "dialect/x".into()),
                (Modality, "MUST".into()),
                (Verb, "IS".into()),
                (Name, "Dialect".into()),
                (Comment, "; trailing".into()),
                (Keyword, "HAS".into()),
                (Attribute, "gloss".into()),
                (String, "\"x y\"".into()),
                (Context, "@kernel:k".into()),
                (Tag, "#t".into()),
                (Negation, "NOT".into()),
                (Verb, "REQUIRES".into()),
                (Name, "cap:x".into()),
                (Punctuation, "$(".into()),
                (Name, "a".into()),
                (Verb, "IS".into()),
                (Name, "B".into()),
                (Punctuation, ")".into()),
                (Confidence, "@ 80%".into()),
            ]
        );
    }

    #[test]
    fn term_spans_name_each_role() {
        let src = "mod:a MUST REQUIRES cap:x, cap:y\n  HAS gloss: \"g\"\n";
        let p = parse(src);
        let terms: Vec<(Option<usize>, Role, &str)> =
            p.terms.iter().map(|t| (t.entry, t.role, &src[t.start as usize..t.end as usize])).collect();
        assert_eq!(
            terms,
            [
                (None, Role::Subject, "mod:a"),
                (None, Role::Relation, "REQUIRES"),
                (None, Role::Object(0), "cap:x"),
                (None, Role::Object(1), "cap:y"),
                (Some(0), Role::Relation, "gloss"),
                (Some(0), Role::Object(0), "\"g\""),
            ]
        );
    }

    #[test]
    fn a_bad_block_does_not_hide_the_others() {
        let src = "mod:a MUST IS Module\n\nmod:b MUST\nmod:c IS Module\n  HAS x: `a\nb`\nmod:d FOO\n";
        let p = parse(src);
        assert_eq!(p.errors.iter().map(|e| e.span.line).collect::<Vec<_>>(), [3, 7]);
        let subjects: Vec<String> = p.document.blocks.iter().map(|b| b.header.subject.canonical()).collect();
        assert_eq!(subjects, ["mod:a", "mod:c"]);
        assert_eq!(p.document.blocks[1].span.line, 4);
        assert_eq!(&src[p.document.blocks[1].span.start as usize..][..5], "mod:c");
        let b_line = &p.tokens.iter().find(|t| &src[t.start as usize..t.end as usize] == "mod:b");
        assert!(b_line.is_some_and(|t| t.kind == TokenKind::Name), "the bad block is still lexed");
    }

    #[test]
    fn rule_text_has_its_own_tokens() {
        let src = "?a ?m REQUIRES ?c, ?b PROVIDES ?c UNLESS ?a IS X => ?a max(?m) DEPENDS-ON ?b, f(Domain[?a])";
        let (tokens, err) = lex_rule(src);
        assert!(err.is_none(), "{err:?}");
        let k = kinds(src, &tokens);
        assert!(k.contains(&(TokenKind::Keyword, "UNLESS".into())));
        assert!(k.contains(&(TokenKind::Operator, "=>".into())));
        assert!(k.contains(&(TokenKind::Function, "max".into())));
        assert!(k.contains(&(TokenKind::Function, "f".into())));
        assert!(k.contains(&(TokenKind::Function, "Domain".into())));
        assert!(k.contains(&(TokenKind::Verb, "DEPENDS-ON".into())));
        let (tokens, err) = lex_rule("?a REQUIRES");
        assert!(err.is_some());
        assert!(!tokens.is_empty());
    }
}
