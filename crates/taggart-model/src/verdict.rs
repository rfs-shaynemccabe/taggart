use serde::{Deserialize, Serialize};

use crate::modality::Modality;

/// One law evaluation returns exactly one verdict (`grammar/verdict`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Verdict {
    Pass,
    /// Lower the write's modality; the capped write re-enters admit.
    Cap { modality: Modality, why: Vec<String> },
    /// Commit, tagged (for example `#suggested`): not a belief until promoted.
    Demote { tag: String, why: Vec<String> },
    /// Park in a review queue.
    Hold { queue: String, why: Vec<String> },
    Reject { why: Vec<String> },
    /// The subject is composite under this law. Each part is evaluated again
    /// by the same law; parts are canonical bytes of strictly smaller inputs.
    Split { parts: Vec<Vec<u8>>, why: Vec<String> },
}

impl Verdict {
    /// `reject > hold > demote > cap > pass`. A split's severity is its parts'.
    pub fn severity(&self) -> u8 {
        match self {
            Verdict::Pass => 0,
            Verdict::Cap { .. } => 1,
            Verdict::Demote { .. } => 2,
            Verdict::Hold { .. } => 3,
            Verdict::Reject { .. } => 4,
            Verdict::Split { .. } => 0,
        }
    }

    pub fn why(&self) -> &[String] {
        match self {
            Verdict::Pass => &[],
            Verdict::Cap { why, .. }
            | Verdict::Demote { why, .. }
            | Verdict::Hold { why, .. }
            | Verdict::Reject { why }
            | Verdict::Split { why, .. } => why,
        }
    }

    pub fn reject(why: impl Into<String>) -> Verdict {
        Verdict::Reject { why: vec![why.into()] }
    }

    pub fn name(&self) -> &'static str {
        match self {
            Verdict::Pass => "pass",
            Verdict::Cap { .. } => "cap",
            Verdict::Demote { .. } => "demote",
            Verdict::Hold { .. } => "hold",
            Verdict::Reject { .. } => "reject",
            Verdict::Split { .. } => "split",
        }
    }
}
