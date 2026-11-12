//! `@rfsmart/taggart-kernel-laws`: the root laws of `kernel@1` for the first milestone.
//!
//! One component; the host passes the law's `#export` name and this package
//! dispatches on it. Every law is a pure function of its input and the store
//! state it reads through the shapes it declares in `HAS reads`.

mod admit;
mod commit;
mod confront;
mod fire;
mod key;
mod parse;
mod register;
mod resolve;
mod social;

use taggart_law_sdk::{unknown, Failure, Laws};
use taggart_model::io::*;
use taggart_model::{Confidence, Modality, Verdict};

struct KernelLaws;

impl Laws for KernelLaws {
    fn parse(law: &str, input: ParseInput) -> Result<ParseOutput, Failure> {
        match law {
            "grammar/claim" => Ok(parse::claim(input)),
            "grammar/rule" => Ok(parse::rule(input)),
            _ => Err(unknown(law)),
        }
    }

    fn key(law: &str, input: KeyInput) -> Result<KeyOutput, Failure> {
        match law {
            "law/claim-key" => Ok(key::claim_key(input)),
            _ => Err(unknown(law)),
        }
    }

    fn register(law: &str, d: Declaration) -> Result<Verdict, Failure> {
        Ok(match law {
            "law/install" => register::install(d),
            "law/expects" => register::expects(d),
            "law/closure" => register::closure(d),
            "law/grant-kind" => register::grant_kind(d),
            "law/grant-admissibility" => register::grant_admissibility(d),
            "law/rule-authority" => register::rule_authority(d),
            "law/type-check-declare" => register::type_check_declare(d),
            "law/chain" => register::chain(d),
            _ => return Err(unknown(law)),
        })
    }

    fn rank(law: &str, input: FireInput) -> Result<Modality, Failure> {
        match law {
            "law/rank" => Ok(fire::rank(input)),
            _ => Err(unknown(law)),
        }
    }

    fn confidence(law: &str, input: FireInput) -> Result<Confidence, Failure> {
        match law {
            "law/confidence" => Ok(fire::confidence(input)),
            _ => Err(unknown(law)),
        }
    }

    fn confront(law: &str, input: ConfrontInput) -> Result<ConfrontOutput, Failure> {
        match law {
            "law/confront" => confront::confront(input),
            "law/independence" => social::independence(input),
            _ => Err(unknown(law)),
        }
    }

    fn admit(law: &str, a: AdmitInput) -> Result<Verdict, Failure> {
        Ok(match law {
            "law/genesis" => admit::genesis(a),
            "law/admits" => admit::admits(a),
            "law/type-check" => admit::type_check(a),
            "law/exists" => admit::exists(a),
            "law/acyclic" => admit::acyclic(a),
            "law/normative-write" => admit::normative_write(a),
            "law/delegation" => admit::delegation(a),
            "law/lineage" => admit::lineage(a),
            "law/continuity-norms" => social::continuity_norms(a),
            "law/review" => social::review(a),
            _ => return Err(unknown(law)),
        })
    }

    fn support(law: &str, input: CommitInput) -> Result<Existence, Failure> {
        match law {
            "law/existence" => Ok(commit::existence(input)),
            _ => Err(unknown(law)),
        }
    }

    fn visibility(law: &str, input: CommitInput) -> Result<ValidTime, Failure> {
        match law {
            "law/valid-time" => Ok(commit::valid_time(input)),
            _ => Err(unknown(law)),
        }
    }

    fn replay(law: &str, input: ReplayInput) -> Result<ReplayCheck, Failure> {
        match law {
            "law/replay" => Ok(commit::replay(input)),
            _ => Err(unknown(law)),
        }
    }

    fn belief(law: &str, input: ResolveInput) -> Result<Belief, Failure> {
        match law {
            "law/belief" => Ok(resolve::belief(input)),
            _ => Err(unknown(law)),
        }
    }

    fn projection(law: &str, input: ResolveInput) -> Result<Projection, Failure> {
        match law {
            "law/projection" => Ok(resolve::projection(input)),
            _ => Err(unknown(law)),
        }
    }
}

taggart_law_sdk::laws!(KernelLaws);
