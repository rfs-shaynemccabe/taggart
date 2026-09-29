//! Pattern queries: a rule body with no heads, matched the way rules match.
//!
//! `?a REQUIRES ?c, ?b PROVIDES ?c UNLESS ?a DEPENDS-ON ?b` returns each set
//! of bindings and the claims the premises matched. Like a rule, a pattern
//! sees live claims that are neither negated nor `#suggested`; it does not go
//! through `law/belief` or `law/projection`, as `Engine::find` does.

use std::collections::BTreeMap;

use taggart_model::{ClaimId, Cond};
use taggart_ports::Backend;

use crate::eval::Val;
use crate::schema;
use crate::Engine;

/// One match of a pattern.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    /// Each variable, without its `?`, as canonical text: a node, a literal,
    /// a claim reference, or a modality keyword.
    pub bindings: BTreeMap<String, String>,
    /// The claim each premise matched, in the order the premises are written.
    pub claims: Vec<ClaimId>,
}

impl<B: Backend> Engine<B> {
    pub fn query(&self, pattern: &str) -> Result<Vec<Row>, String> {
        let mut rule = taggart_syntax::parse_pattern(pattern).map_err(|e| e.to_string())?;
        if rule.premises().next().is_none() {
            return Err("a pattern needs at least one premise".into());
        }
        let view = self.view();
        for c in rule.body.iter_mut().chain(rule.unless.iter_mut()) {
            if let Cond::Premise(p) = c {
                p.relation = schema::canonical(&view, &p.relation);
            }
        }
        drop(view);
        let mut rows: Vec<Row> = self
            .solve(&rule)
            .into_iter()
            .map(|(b, claims)| Row {
                bindings: b
                    .into_iter()
                    .map(|(k, v)| {
                        let text = match v {
                            Val::Term(t) => t.canonical(),
                            Val::Mod(m) => m.keyword().unwrap_or("observed").to_string(),
                        };
                        (k, text)
                    })
                    .collect(),
                claims,
            })
            .collect();
        rows.sort_by(|a, b| a.bindings.cmp(&b.bindings));
        rows.dedup();
        Ok(rows)
    }
}
