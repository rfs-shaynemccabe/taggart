//! Core types shared by the engine, the syntax crate, and the law packages.
//!
//! Everything here crosses the law boundary as postcard bytes (see `codec`), so
//! it must stay deterministic: ordered collections only, no floats in keys.

pub mod claim;
pub mod codec;
pub mod generative;
pub mod independence;
pub mod io;
pub mod key;
pub mod modality;
pub mod query;
pub mod rule;
pub mod term;
pub mod verdict;
pub mod wit;
pub mod write;

pub use claim::{Claim, ClaimPattern, Confidence, Span, FULL_CONFIDENCE};
pub use key::{sha256_hex, ClaimId, ClaimKey, KeyObject};
pub use modality::{Class, Modality};
pub use rule::{Cond, Head, HeadClaim, HeadMod, Premise, PremiseMod, RTerm, Rule};
pub use term::Term;
pub use verdict::Verdict;
pub use write::{Derivation, Write, WriteContext};

/// The principal that owns `kernel@1` and writes only the genesis claim.
pub const SYSTEM_PRINCIPAL: &str = "system:principal";
/// The scope whose `MUST OWNS` is meta-authority over the store.
pub const STORE_SCOPE: &str = "store";
