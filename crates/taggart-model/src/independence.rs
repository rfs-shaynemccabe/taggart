//! Independence partitions (README 8.4): which of a claim's sources count as
//! separate evidence. Sources answering to the same human principal are one
//! partition, and so are sources whose write contexts are near-identical.

use serde::{Deserialize, Serialize};

use crate::claim::Confidence;
use crate::query::SourceAssertion;

/// Sources that count as one piece of evidence.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Partition {
    /// The accountable principal, if any member has one; otherwise the first source.
    pub label: String,
    pub sources: Vec<String>,
    /// The polarity of the partition's most confident assertion.
    pub negated: bool,
    pub confidence: Confidence,
}

/// The assertions grouped into partitions, most confident first. Two sources
/// join when they share a principal, or when their contexts are at least
/// `merge` permille similar. A `merge` of 0 never merges on context.
pub fn partitions(assertions: &[SourceAssertion], merge: Confidence) -> Vec<Partition> {
    let n = assertions.len();
    let mut parent: Vec<usize> = (0..n).collect();
    fn root(parent: &mut [usize], mut i: usize) -> usize {
        while parent[i] != i {
            parent[i] = parent[parent[i]];
            i = parent[i];
        }
        i
    }
    for i in 0..n {
        for j in i + 1..n {
            let (a, b) = (&assertions[i], &assertions[j]);
            let same_principal = a.principal.is_some() && a.principal == b.principal;
            let same_context = merge > 0
                && match (&a.context, &b.context) {
                    (Some(x), Some(y)) => x.similarity(y) >= merge,
                    _ => false,
                };
            if same_principal || same_context {
                let (ri, rj) = (root(&mut parent, i), root(&mut parent, j));
                parent[rj] = ri;
            }
        }
    }
    let mut groups: Vec<(usize, Vec<&SourceAssertion>)> = Vec::new();
    for i in 0..n {
        let r = root(&mut parent, i);
        match groups.iter_mut().find(|(g, _)| *g == r) {
            Some((_, members)) => members.push(&assertions[i]),
            None => groups.push((r, vec![&assertions[i]])),
        }
    }
    let mut out: Vec<Partition> = groups
        .into_iter()
        .map(|(_, mut members)| {
            members.sort_by(|a, b| b.confidence.cmp(&a.confidence).then_with(|| a.source.cmp(&b.source)));
            let mut sources: Vec<String> = members.iter().map(|a| a.source.clone()).collect();
            sources.sort();
            let label = members
                .iter()
                .filter_map(|a| a.principal.clone())
                .min()
                .unwrap_or_else(|| sources[0].clone());
            Partition { label, sources, negated: members[0].negated, confidence: members[0].confidence }
        })
        .collect();
    out.sort_by(|a, b| b.confidence.cmp(&a.confidence).then_with(|| a.label.cmp(&b.label)));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::WriteContext;

    fn said(source: &str, principal: Option<&str>, rules: &str) -> SourceAssertion {
        SourceAssertion {
            source: source.into(),
            principal: principal.map(Into::into),
            negated: false,
            confidence: 800,
            context: Some(WriteContext { rules: vec![rules.into()], ..WriteContext::default() }),
        }
    }

    #[test]
    fn one_principal_is_one_partition() {
        let p = partitions(&[said("agent:a", Some("user:x"), "one two three"), said("agent:b", Some("user:x"), "four five six")], 950);
        assert_eq!(p.len(), 1);
        assert_eq!(p[0].label, "user:x");
    }

    #[test]
    fn near_identical_contexts_are_one_partition() {
        let p = partitions(&[said("agent:a", None, "check the billing module"), said("agent:b", None, "check the billing module")], 950);
        assert_eq!(p.len(), 1);
        assert_eq!(p[0].sources, vec!["agent:a", "agent:b"]);
    }

    #[test]
    fn independent_sources_are_separate() {
        let p = partitions(&[said("agent:a", Some("user:x"), "one two three"), said("agent:b", Some("user:y"), "four five six")], 950);
        assert_eq!(p.len(), 2);
    }
}
