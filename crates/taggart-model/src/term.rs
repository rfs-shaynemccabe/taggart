extern crate alloc;

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use serde::{Deserialize, Serialize};

use crate::claim::ClaimPattern;

/// A subject or object position in a claim.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Term {
    /// A node name: `sym:Foo`, `kernel@1`, `Module`.
    Node(String),
    /// An opaque literal, from backticks or double quotes. Holds the content only.
    Text(String),
    /// A number or quantity token: `0.95`, `2k`, `80%`.
    Number(String),
    /// A rule variable, without the `?`.
    Var(String),
    /// A label or canonical id, without the `$`: `my-label`, `sha256:ab12…`.
    Label(String),
    /// A tag used as a subject, without the `#`.
    Tag(String),
    /// An inline claim reference, `$(S VERB O)`.
    ClaimRef(Box<ClaimPattern>),
    /// A multi-atom attribute value, such as `2k tokens`.
    Words(Vec<Term>),
}

/// A node name with a final `/**` names the subtree scope of its directory:
/// `path:x/**` is the scope node `path:x/` (M14). No other wildcard is legal;
/// importers expand patterns into subtree scopes.
pub fn scope_node(name: &str) -> Result<String, String> {
    if !name.contains('*') {
        return Ok(name.into());
    }
    match name.strip_suffix("/**") {
        Some(dir) if !dir.contains('*') => Ok(format!("{dir}/")),
        _ => Err(format!("`{name}`: only a final `/**` segment is a wildcard; it names the subtree scope of that directory")),
    }
}

impl Term {
    pub fn node(name: impl Into<String>) -> Term {
        Term::Node(name.into())
    }

    /// A reference to a claim by its canonical id.
    pub fn claim_id(id: &str) -> Term {
        Term::Label(format!("sha256:{id}"))
    }

    /// The canonical surface text of the term. Keys and node ids are built from it.
    pub fn canonical(&self) -> String {
        match self {
            Term::Node(n) => n.clone(),
            Term::Text(t) => format!("`{t}`"),
            Term::Number(n) => n.clone(),
            Term::Var(v) => format!("?{v}"),
            Term::Label(l) => format!("${l}"),
            Term::Tag(t) => format!("#{t}"),
            Term::ClaimRef(p) => format!("$({})", p.canonical()),
            Term::Words(ws) => {
                let parts: Vec<String> = ws.iter().map(Term::canonical).collect();
                parts.join(" ")
            }
        }
    }

    /// True for values whose type comes from the position they fill (opaque literals).
    pub fn is_literal(&self) -> bool {
        matches!(self, Term::Text(_) | Term::Number(_) | Term::Words(_))
    }

    /// The node name, for `Node` terms.
    pub fn as_node(&self) -> Option<&str> {
        match self {
            Term::Node(n) => Some(n),
            _ => None,
        }
    }

    /// The literal content, for `Text`, `Number`, and `Words` terms.
    pub fn literal_text(&self) -> Option<String> {
        match self {
            Term::Text(t) | Term::Number(t) => Some(t.clone()),
            Term::Words(_) => Some(self.canonical()),
            _ => None,
        }
    }
}
