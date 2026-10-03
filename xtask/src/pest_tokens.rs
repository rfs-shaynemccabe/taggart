//! Pest token rules as regexes, for the tree-sitter and TextMate emitters.
//!
//! An atomic rule, with the rules it calls inlined, reads as one regex:
//! inside a token, `!X ~ ANY` over single characters becomes a negated
//! character class, and a leading or trailing `!X` is a keyword boundary,
//! which the caller supplies (tree-sitter by longest match, TextMate by
//! lookaround). Lookahead in the middle of a token, the stack and
//! case-insensitive strings are rejected.

use std::collections::HashMap;

use anyhow::{anyhow, bail, Context, Result};
use pest_meta::ast::{Expr, Rule as AstRule};
use pest_meta::parser::{self, Rule as MetaRule};

pub fn parse_rules(pest_source: &str) -> Result<Vec<AstRule>> {
    let pairs = parser::parse(MetaRule::grammar_rules, pest_source)
        .map_err(|e| anyhow!("pest grammar does not parse: {e}"))?;
    parser::consume_rules(pairs).map_err(|errs| {
        anyhow!("pest grammar is invalid: {}", errs.iter().map(|e| e.to_string()).collect::<Vec<_>>().join("; "))
    })
}

pub struct Tokens<'a> {
    pub rules: HashMap<&'a str, &'a AstRule>,
}

impl<'a> Tokens<'a> {
    pub fn new(rules: &'a [AstRule]) -> Self {
        Tokens { rules: rules.iter().map(|r| (r.name.as_str(), r)).collect() }
    }

    fn rule(&self, name: &str) -> Result<&'a AstRule> {
        self.rules.get(name).copied().ok_or_else(|| anyhow!("unknown rule `{name}`"))
    }

    /// The regex a rule's expression reads as.
    pub fn rule_regex(&self, name: &str) -> Result<String> {
        Ok(self.token(&self.rule(name)?.expr, 0).with_context(|| format!("in token rule `{name}`"))?.regex())
    }

    /// The characters a rule of single-character choices matches, as a class body.
    pub fn class(&self, name: &str) -> Result<String> {
        match self.token(&self.rule(name)?.expr, 0)? {
            Tok::Class(ranges, false) => Ok(class_body(&ranges)),
            other => bail!("`{name}` is not a character class: {other:?}"),
        }
    }

    /// An expression inside a token rule, with called rules inlined.
    pub fn token(&self, expr: &Expr, depth: usize) -> Result<Tok> {
        if depth > 32 {
            bail!("token rules recurse");
        }
        Ok(match expr {
            Expr::Str(s) => Tok::Str(s.clone()),
            Expr::Range(a, b) => Tok::Class(vec![(first(a)?, first(b)?)], false),
            Expr::Ident(name) => match name.as_str() {
                "NEWLINE" => Tok::Choice(vec![Tok::Str("\n".into()), Tok::Str("\r\n".into()), Tok::Str("\r".into())]),
                "ANY" => Tok::Class(Vec::new(), true),
                _ => match builtin_class(name) {
                    Some(class) => Tok::Class(class, false),
                    None => self.token(&self.rule(name)?.expr, depth + 1)?,
                },
            },
            Expr::Seq(..) => {
                let items = flatten_seq(expr);
                let mut out: Vec<Tok> = Vec::new();
                let mut i = 0;
                while i < items.len() {
                    match items[i] {
                        Expr::NegPred(excluded) if matches!(items.get(i + 1), Some(Expr::Ident(n)) if n == "ANY") => {
                            let chars = self.char_set(excluded)?;
                            out.push(Tok::Class(chars, true));
                            i += 2;
                        }
                        // A boundary at either end of the token: the caller supplies it.
                        Expr::NegPred(_) if i == 0 || i == items.len() - 1 => i += 1,
                        Expr::NegPred(_) | Expr::PosPred(_) => {
                            bail!("lookahead in the middle of a token is outside the subset")
                        }
                        e => {
                            out.push(self.token(e, depth)?);
                            i += 1;
                        }
                    }
                }
                if out.len() == 1 {
                    out.pop().unwrap()
                } else {
                    Tok::Seq(out)
                }
            }
            Expr::Choice(..) => {
                let alts = flatten_choice(expr).into_iter().map(|e| self.token(e, depth)).collect::<Result<Vec<_>>>()?;
                merge_classes(alts)
            }
            Expr::Opt(e) => Tok::Opt(Box::new(self.token(e, depth)?)),
            Expr::Rep(e) => Tok::Rep(Box::new(self.token(e, depth)?)),
            Expr::RepOnce(e) => Tok::Rep1(Box::new(self.token(e, depth)?)),
            Expr::NegPred(_) | Expr::PosPred(_) => bail!("a bare lookahead is outside the subset"),
            other => bail!("`{other:?}` is outside the translatable subset"),
        })
    }

    /// The characters excluded by `!X ~ ANY`.
    fn char_set(&self, expr: &Expr) -> Result<Vec<(char, char)>> {
        Ok(match expr {
            Expr::Str(s) => s.chars().map(|c| (c, c)).collect(),
            Expr::Range(a, b) => vec![(first(a)?, first(b)?)],
            Expr::Choice(..) => {
                let mut out = Vec::new();
                for e in flatten_choice(expr) {
                    out.extend(self.char_set(e)?);
                }
                out
            }
            Expr::Ident(n) if n == "NEWLINE" => vec![('\n', '\n'), ('\r', '\r')],
            Expr::Ident(n) => match builtin_class(n) {
                Some(class) => class,
                None => self.char_set(&self.rule(n)?.expr)?,
            },
            other => bail!("`!{other:?} ~ ANY` must exclude single characters"),
        })
    }
}

#[derive(Debug)]
pub enum Tok {
    Str(String),
    /// Character ranges; `true` means negated.
    Class(Vec<(char, char)>, bool),
    Seq(Vec<Tok>),
    Choice(Vec<Tok>),
    Opt(Box<Tok>),
    Rep(Box<Tok>),
    Rep1(Box<Tok>),
}

impl Tok {
    pub fn regex(&self) -> String {
        match self {
            Tok::Str(s) => s.chars().map(regex_char).collect(),
            Tok::Class(ranges, negated) => {
                if ranges.is_empty() && *negated {
                    return "[\\s\\S]".into();
                }
                format!("[{}{}]", if *negated { "^" } else { "" }, class_body(ranges))
            }
            Tok::Seq(items) => items.iter().map(Tok::atom).collect(),
            Tok::Choice(items) => items.iter().map(Tok::regex).collect::<Vec<_>>().join("|"),
            Tok::Opt(t) => format!("{}?", t.atom()),
            Tok::Rep(t) => format!("{}*", t.atom()),
            Tok::Rep1(t) => format!("{}+", t.atom()),
        }
    }

    /// The regex, grouped when it would not bind as one unit.
    fn atom(&self) -> String {
        match self {
            Tok::Class(..) => self.regex(),
            Tok::Str(s) if s.chars().count() == 1 => self.regex(),
            _ => format!("({})", self.regex()),
        }
    }
}

fn class_body(ranges: &[(char, char)]) -> String {
    let mut s = String::new();
    for &(a, b) in ranges {
        s.push_str(&class_char(a));
        if a != b {
            s.push('-');
            s.push_str(&class_char(b));
        }
    }
    s
}

fn regex_char(c: char) -> String {
    match c {
        '\n' => "\\n".into(),
        '\r' => "\\r".into(),
        '\t' => "\\t".into(),
        '\\' | '.' | '+' | '*' | '?' | '(' | ')' | '[' | ']' | '{' | '}' | '|' | '^' | '$' | '/' | '-' => {
            format!("\\{c}")
        }
        c => c.to_string(),
    }
}

pub fn class_char(c: char) -> String {
    match c {
        '\n' => "\\n".into(),
        '\r' => "\\r".into(),
        '\t' => "\\t".into(),
        '\\' | ']' | '[' | '^' | '-' | '/' => format!("\\{c}"),
        c => c.to_string(),
    }
}

/// Fold single characters and positive classes in a choice into one class.
fn merge_classes(alts: Vec<Tok>) -> Tok {
    let mut ranges = Vec::new();
    let mut rest = Vec::new();
    for alt in alts {
        match alt {
            Tok::Class(r, false) => ranges.extend(r),
            Tok::Str(s) if s.chars().count() == 1 => {
                let c = s.chars().next().unwrap();
                ranges.push((c, c));
            }
            other => rest.push(other),
        }
    }
    if !ranges.is_empty() {
        rest.push(Tok::Class(ranges, false));
    }
    if rest.len() == 1 {
        rest.pop().unwrap()
    } else {
        Tok::Choice(rest)
    }
}

pub fn builtin_class(name: &str) -> Option<Vec<(char, char)>> {
    Some(match name {
        "ASCII_DIGIT" => vec![('0', '9')],
        "ASCII_ALPHA" => vec![('a', 'z'), ('A', 'Z')],
        "ASCII_ALPHA_UPPER" => vec![('A', 'Z')],
        "ASCII_ALPHA_LOWER" => vec![('a', 'z')],
        "ASCII_ALPHANUMERIC" => vec![('a', 'z'), ('A', 'Z'), ('0', '9')],
        "ASCII_HEX_DIGIT" => vec![('0', '9'), ('a', 'f'), ('A', 'F')],
        _ => return None,
    })
}

pub fn flatten_seq(expr: &Expr) -> Vec<&Expr> {
    match expr {
        Expr::Seq(a, b) => {
            let mut v = flatten_seq(a);
            v.extend(flatten_seq(b));
            v
        }
        e => vec![e],
    }
}

pub fn flatten_choice(expr: &Expr) -> Vec<&Expr> {
    match expr {
        Expr::Choice(a, b) => {
            let mut v = flatten_choice(a);
            v.extend(flatten_choice(b));
            v
        }
        e => vec![e],
    }
}

pub fn first(s: &str) -> Result<char> {
    s.chars().next().ok_or_else(|| anyhow!("empty range bound"))
}
