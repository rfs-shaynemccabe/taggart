use serde::{Deserialize, Serialize};

/// A claim's modality. Each modality is its own claim key (D2).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Modality {
    /// A bare verb.
    Observed,
    /// `LIKELY`.
    Empirical,
    Must,
    Should,
    May,
    ShouldNot,
    MustNot,
}

/// The class a modality belongs to; the confront table is keyed by class pairs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Class {
    Observed,
    Empirical,
    Normative,
}

impl Modality {
    pub const ALL: [Modality; 7] = [
        Modality::Observed,
        Modality::Empirical,
        Modality::Must,
        Modality::Should,
        Modality::May,
        Modality::ShouldNot,
        Modality::MustNot,
    ];

    pub fn class(self) -> Class {
        match self {
            Modality::Observed => Class::Observed,
            Modality::Empirical => Class::Empirical,
            _ => Class::Normative,
        }
    }

    /// Epistemic rank: observed is 0 (most certain), empirical is 1. Norms have none.
    pub fn epistemic_rank(self) -> Option<u8> {
        match self {
            Modality::Observed => Some(0),
            Modality::Empirical => Some(1),
            _ => None,
        }
    }

    pub fn from_epistemic_rank(rank: u8) -> Modality {
        if rank == 0 {
            Modality::Observed
        } else {
            Modality::Empirical
        }
    }

    pub fn is_normative(self) -> bool {
        self.class() == Class::Normative
    }

    /// A norm's strength: `MUST` and `MUST-NOT` 3, `SHOULD` and `SHOULD-NOT` 2,
    /// `MAY` 1. Epistemic modalities have none.
    pub fn strength(self) -> Option<u8> {
        match self {
            Modality::Must | Modality::MustNot => Some(3),
            Modality::Should | Modality::ShouldNot => Some(2),
            Modality::May => Some(1),
            _ => None,
        }
    }

    /// A norm requires its claim (`MUST`, `SHOULD`, `MAY`) or forbids it.
    pub fn is_negative(self) -> bool {
        matches!(self, Modality::ShouldNot | Modality::MustNot)
    }

    /// The norm of this strength and polarity. `MAY` has no negative form, so
    /// a negative norm is at least `SHOULD-NOT`.
    pub fn from_strength(strength: u8, negative: bool) -> Modality {
        match (strength.clamp(1, 3), negative) {
            (3, false) => Modality::Must,
            (2, false) => Modality::Should,
            (_, false) => Modality::May,
            (3, true) => Modality::MustNot,
            (_, true) => Modality::ShouldNot,
        }
    }

    /// The surface keyword, or `None` for a bare (observed) verb.
    pub fn keyword(self) -> Option<&'static str> {
        match self {
            Modality::Observed => None,
            Modality::Empirical => Some("LIKELY"),
            Modality::Must => Some("MUST"),
            Modality::Should => Some("SHOULD"),
            Modality::May => Some("MAY"),
            Modality::ShouldNot => Some("SHOULD-NOT"),
            Modality::MustNot => Some("MUST-NOT"),
        }
    }

    pub fn from_keyword(word: &str) -> Option<Modality> {
        Some(match word {
            "LIKELY" => Modality::Empirical,
            "MUST" => Modality::Must,
            "SHOULD" => Modality::Should,
            "MAY" => Modality::May,
            "SHOULD-NOT" => Modality::ShouldNot,
            "MUST-NOT" => Modality::MustNot,
            _ => return None,
        })
    }

    /// The name used in claims about modalities (`ADMITS observed, MUST`, `@modality:empirical`).
    pub fn name(self) -> &'static str {
        match self {
            Modality::Observed => "observed",
            Modality::Empirical => "empirical",
            other => other.keyword().unwrap_or("observed"),
        }
    }

    pub fn from_name(name: &str) -> Option<Modality> {
        match name {
            "observed" => Some(Modality::Observed),
            "empirical" => Some(Modality::Empirical),
            other => Modality::from_keyword(other),
        }
    }
}

impl Class {
    pub fn name(self) -> &'static str {
        match self {
            Class::Observed => "observed",
            Class::Empirical => "empirical",
            Class::Normative => "normative",
        }
    }

    pub fn from_name(name: &str) -> Option<Class> {
        match name {
            "observed" => Some(Class::Observed),
            "empirical" => Some(Class::Empirical),
            "normative" => Some(Class::Normative),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_round_trip() {
        for m in Modality::ALL {
            assert_eq!(Modality::from_name(m.name()), Some(m));
            if let Some(k) = m.keyword() {
                assert_eq!(Modality::from_keyword(k), Some(m));
            }
        }
    }

    #[test]
    fn strength_round_trips() {
        for m in Modality::ALL.into_iter().filter(|m| m.is_normative()) {
            assert_eq!(Modality::from_strength(m.strength().unwrap(), m.is_negative()), m);
        }
    }
}
