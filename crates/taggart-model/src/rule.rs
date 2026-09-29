use serde::{Deserialize, Serialize};

use crate::modality::Modality;

/// A deductive rule: `premises [UNLESS conds] => heads` (`grammar/rule`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rule {
    pub body: Vec<Cond>,
    pub unless: Vec<Cond>,
    pub heads: Vec<Head>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Cond {
    Premise(Premise),
    Compare { left: RTerm, op: CmpOp, right: RTerm },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CmpOp {
    Gt,
    Ge,
    Lt,
    Le,
    Eq,
    Ne,
}

impl CmpOp {
    pub fn from_token(tok: &str) -> Option<CmpOp> {
        Some(match tok {
            ">" => CmpOp::Gt,
            ">=" => CmpOp::Ge,
            "<" => CmpOp::Lt,
            "<=" => CmpOp::Le,
            "=" => CmpOp::Eq,
            "!=" => CmpOp::Ne,
            _ => return None,
        })
    }

    pub fn token(self) -> &'static str {
        match self {
            CmpOp::Gt => ">",
            CmpOp::Ge => ">=",
            CmpOp::Lt => "<",
            CmpOp::Le => "<=",
            CmpOp::Eq => "=",
            CmpOp::Ne => "!=",
        }
    }

    pub fn holds(self, a: f64, b: f64) -> bool {
        match self {
            CmpOp::Gt => a > b,
            CmpOp::Ge => a >= b,
            CmpOp::Lt => a < b,
            CmpOp::Le => a <= b,
            CmpOp::Eq => a == b,
            CmpOp::Ne => a != b,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Premise {
    pub subject: RTerm,
    pub modality: PremiseMod,
    pub relation: String,
    pub object: RTerm,
    pub via_has: bool,
}

/// Bare matches observed only; `LIKELY` matches empirical only; `?m` ranges
/// over the epistemic class and binds the matched modality.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PremiseMod {
    Bare,
    Fixed(Modality),
    Var(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RTerm {
    Var(String),
    Node(String),
    Text(String),
    Number(String),
    /// `Finding(?a, ?b)`: a per-rule node, keyed by the rule label, type, and arguments.
    Apply { name: String, args: Vec<RTerm> },
    /// `Type[?k]`: a shared accumulator, keyed by type and arguments only.
    Shared { ty: String, args: Vec<RTerm> },
    /// `$(?a LIKELY REQUIRES ?b)`: the canonical id of the claim this pattern
    /// keys to, once its variables are bound (D3).
    ClaimRef(Box<HeadClaim>),
}

impl RTerm {
    pub fn vars(&self, out: &mut Vec<String>) {
        match self {
            RTerm::Var(v) => {
                if !out.contains(v) {
                    out.push(v.clone());
                }
            }
            RTerm::Apply { args, .. } | RTerm::Shared { args, .. } => {
                for a in args {
                    a.vars(out);
                }
            }
            RTerm::ClaimRef(c) => {
                c.subject.vars(out);
                c.object.vars(out);
            }
            _ => {}
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Head {
    Claim(HeadClaim),
    /// `name(args…)`: the generic call form. A kernel gives it meaning; the core
    /// records it as a derivation dependency and runs nothing (N13).
    Call { name: String, args: Vec<RTerm> },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeadClaim {
    pub subject: RTerm,
    pub modality: HeadMod,
    pub relation: String,
    pub object: RTerm,
    pub via_has: bool,
}

/// The head's stated modality: bare, fixed, a premise variable, or `max(?m, ?n)`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum HeadMod {
    Bare,
    Fixed(Modality),
    Var(String),
    Max(Vec<String>),
}

impl Rule {
    pub fn premises(&self) -> impl Iterator<Item = &Premise> {
        self.body.iter().filter_map(|c| match c {
            Cond::Premise(p) => Some(p),
            _ => None,
        })
    }

    pub fn unless_premises(&self) -> impl Iterator<Item = &Premise> {
        self.unless.iter().filter_map(|c| match c {
            Cond::Premise(p) => Some(p),
            _ => None,
        })
    }

    pub fn head_claims(&self) -> impl Iterator<Item = &HeadClaim> {
        self.heads.iter().filter_map(|h| match h {
            Head::Claim(c) => Some(c),
            _ => None,
        })
    }
}
