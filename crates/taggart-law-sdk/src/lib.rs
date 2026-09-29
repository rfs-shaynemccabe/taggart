//! Guest side of the law boundary (`wit/law.wit`).
//!
//! A law package implements [`Laws`] and calls [`laws!`]. The SDK converts the
//! typed WIT records to and from `taggart-model` types and wraps the `query`
//! import, so a law body works on model types only.
//!
//! ```ignore
//! struct Package;
//! impl taggart_law_sdk::Laws for Package {
//!     fn admit(law: &str, input: AdmitInput) -> Result<Verdict, Failure> { ... }
//! }
//! taggart_law_sdk::laws!(Package);
//! ```

#![no_std]

extern crate alloc;
extern crate self as taggart_law_sdk;

use alloc::string::{String, ToString};
use alloc::vec::Vec;

use taggart_model::io::*;
use taggart_model::query::{
    FreshnessInfo, GrantInfo, LineageInfo, OwnerInfo, RelationInfo, RevisionCheck, RuleGraph, SourceAssertion, SourceInfo,
};
use taggart_model::{ClaimId, Confidence, Modality, Verdict};

pub use taggart_model::wit::Failure;

#[doc(hidden)]
pub use wit_bindgen;

#[doc(hidden)]
pub mod bindings {
    wit_bindgen::generate!({
        path: "../../wit",
        world: "law-package",
        pub_export_macro: true,
        export_macro_name: "__export_law_package",
        default_bindings_module: "taggart_law_sdk::bindings",
        runtime_path: "taggart_law_sdk::wit_bindgen::rt",
    });
}

taggart_model::wit_conversions!(crate::bindings::taggart::law::types);

/// A failure for a law this package does not have.
pub fn unknown(law: &str) -> Failure {
    Failure::UnknownLaw(law.to_string())
}

/// A failure the law reports.
pub fn error(message: impl Into<String>) -> Failure {
    Failure::LawError(message.into())
}

/// The laws in one package, dispatched by `#export` name, one method per hook
/// entry point. A package reports every law it lacks as unknown.
pub trait Laws {
    fn parse(law: &str, input: ParseInput) -> Result<ParseOutput, Failure> {
        let _ = input;
        Err(unknown(law))
    }

    fn key(law: &str, input: KeyInput) -> Result<KeyOutput, Failure> {
        let _ = input;
        Err(unknown(law))
    }

    fn register(law: &str, input: Declaration) -> Result<Verdict, Failure> {
        let _ = input;
        Err(unknown(law))
    }

    fn rank(law: &str, input: FireInput) -> Result<Modality, Failure> {
        let _ = input;
        Err(unknown(law))
    }

    fn confidence(law: &str, input: FireInput) -> Result<Confidence, Failure> {
        let _ = input;
        Err(unknown(law))
    }

    fn confront(law: &str, input: ConfrontInput) -> Result<ConfrontOutput, Failure> {
        let _ = input;
        Err(unknown(law))
    }

    fn admit(law: &str, input: AdmitInput) -> Result<Verdict, Failure> {
        let _ = input;
        Err(unknown(law))
    }

    fn support(law: &str, input: CommitInput) -> Result<Existence, Failure> {
        let _ = input;
        Err(unknown(law))
    }

    fn visibility(law: &str, input: CommitInput) -> Result<ValidTime, Failure> {
        let _ = input;
        Err(unknown(law))
    }

    fn replay(law: &str, input: ReplayInput) -> Result<ReplayCheck, Failure> {
        let _ = input;
        Err(unknown(law))
    }

    fn belief(law: &str, input: ResolveInput) -> Result<Belief, Failure> {
        let _ = input;
        Err(unknown(law))
    }

    fn projection(law: &str, input: ResolveInput) -> Result<Projection, Failure> {
        let _ = input;
        Err(unknown(law))
    }

    fn freshness(law: &str, input: FreshnessInput) -> Result<FreshnessOutput, Failure> {
        let _ = input;
        Err(unknown(law))
    }
}

/// Store state through the shapes a law declares in `HAS reads`. Calling an
/// undeclared shape traps the evaluation.
pub mod query {
    use super::*;
    use crate::bindings::taggart::law::query as q;

    pub fn relation(name: &str) -> Option<RelationInfo> {
        q::relation(name).map(wit_conv::from_relation_info)
    }

    pub fn types(node: &str) -> Vec<String> {
        q::types(node)
    }

    pub fn extends(a: &str, b: &str) -> bool {
        q::extends(a, b)
    }

    pub fn grants(relation: &str) -> Vec<GrantInfo> {
        q::grants(relation).into_iter().map(wit_conv::from_grant_info).collect()
    }

    pub fn owner() -> Option<String> {
        q::owner()
    }

    pub fn existence(node: &str) -> Option<ClaimId> {
        q::existence(node).map(ClaimId)
    }

    pub fn rules() -> Vec<RuleGraph> {
        q::rules().into_iter().map(wit_conv::from_rule_graph).collect()
    }

    pub fn depth_limit() -> Option<u32> {
        q::depth_limit()
    }

    pub fn policy(attribute: &str) -> Option<String> {
        q::policy(attribute)
    }

    pub fn descends(node: &str, ancestor: &str, descendant: &str) -> bool {
        q::descends(node, ancestor, descendant)
    }

    pub fn ancestors(node: &str, along: &str) -> Vec<String> {
        q::ancestors(node, along)
    }

    pub fn owners(scope: &str) -> Vec<OwnerInfo> {
        q::owners(scope).into_iter().map(wit_conv::from_owner_info).collect()
    }

    pub fn lineage(node: &str, rev: &str) -> LineageInfo {
        wit_conv::from_lineage_info(q::lineage(node, rev))
    }

    pub fn source(node: &str) -> SourceInfo {
        wit_conv::from_source_info(q::source(node))
    }

    pub fn assertions(claim: &ClaimId) -> Vec<SourceAssertion> {
        q::assertions(&claim.0).into_iter().map(wit_conv::from_source_assertion).collect()
    }

    pub fn review_load(principal: &str, scope: &str) -> u32 {
        q::review_load(principal, scope)
    }

    pub fn pinned(node: &str) -> Vec<ClaimId> {
        q::pinned(node).into_iter().map(ClaimId).collect()
    }

    pub fn attr(node: &str, name: &str) -> Vec<String> {
        q::attr(node, name)
    }

    pub fn freshness(node: &str) -> Option<FreshnessInfo> {
        q::freshness(node).map(wit_conv::from_freshness_info)
    }

    pub fn embedding_check(node: &str, rev: &str) -> Option<RevisionCheck> {
        q::embedding_check(node, rev).map(wit_conv::from_revision_check)
    }

    pub fn refresh_load(principal: &str) -> u32 {
        q::refresh_load(principal)
    }
}

#[doc(hidden)]
pub mod __private {
    pub use super::wit_conv as conv;
    pub use crate::bindings::exports::taggart::law::{admit, commit, confront, fire, key, parse, register, replay, resolve};
    pub use crate::bindings::taggart::law::types as w;
    use super::*;

    pub fn invalid(e: String) -> w::Failure {
        w::Failure::InvalidInput(e)
    }

    pub fn fail(f: Failure) -> w::Failure {
        conv::to_failure(f)
    }

    pub fn verdict_error(e: String) -> w::Failure {
        w::Failure::LawError(e)
    }
}

/// Exports a [`Laws`] implementation as the package's component exports.
#[macro_export]
macro_rules! laws {
    ($package:ty) => {
        const _: () = {
            use $crate::__private as __p;
            use __p::{conv, w};
            extern crate alloc as __alloc;
            type S = __alloc::string::String;
            type L<T> = ::core::result::Result<T, w::Failure>;

            struct __LawExports;

            impl __p::parse::Guest for __LawExports {
                fn evaluate(law: S, input: w::ParseInput) -> L<w::ParseOutput> {
                    let out = <$package as $crate::Laws>::parse(&law, conv::from_parse_input(input)).map_err(__p::fail)?;
                    Ok(conv::to_parse_output(&out))
                }
            }

            impl __p::key::Guest for __LawExports {
                fn evaluate(law: S, input: w::KeyInput) -> L<w::KeyOutput> {
                    let input = conv::from_key_input(input).map_err(__p::invalid)?;
                    let out = <$package as $crate::Laws>::key(&law, input).map_err(__p::fail)?;
                    Ok(conv::to_key_output(&out))
                }
            }

            impl __p::register::Guest for __LawExports {
                fn evaluate(law: S, input: w::Declaration) -> L<w::RegisterVerdict> {
                    let input = conv::from_declaration(input).map_err(__p::invalid)?;
                    let v = <$package as $crate::Laws>::register(&law, input).map_err(__p::fail)?;
                    conv::to_register_verdict(v).map_err(__p::verdict_error)
                }
            }

            impl __p::fire::Guest for __LawExports {
                fn rank(law: S, input: w::FireInput) -> L<w::Modality> {
                    let m = <$package as $crate::Laws>::rank(&law, conv::from_fire_input(input)).map_err(__p::fail)?;
                    Ok(conv::to_modality(m))
                }

                fn confidence(law: S, input: w::FireInput) -> L<u16> {
                    <$package as $crate::Laws>::confidence(&law, conv::from_fire_input(input)).map_err(__p::fail)
                }
            }

            impl __p::confront::Guest for __LawExports {
                fn evaluate(law: S, input: w::ConfrontInput) -> L<w::ConfrontOutput> {
                    let input = conv::from_confront_input(input).map_err(__p::invalid)?;
                    let out = <$package as $crate::Laws>::confront(&law, input).map_err(__p::fail)?;
                    Ok(conv::to_confront_output(&out))
                }
            }

            impl __p::admit::Guest for __LawExports {
                fn evaluate(law: S, input: w::AdmitInput) -> L<w::AdmitVerdict> {
                    let input = conv::from_admit_input(input).map_err(__p::invalid)?;
                    let v = <$package as $crate::Laws>::admit(&law, input).map_err(__p::fail)?;
                    conv::to_admit_verdict(v).map_err(__p::verdict_error)
                }
            }

            impl __p::commit::Guest for __LawExports {
                fn support(law: S, input: w::CommitInput) -> L<w::Existence> {
                    let input = conv::from_commit_input(input).map_err(__p::invalid)?;
                    let out = <$package as $crate::Laws>::support(&law, input).map_err(__p::fail)?;
                    Ok(conv::to_existence(&out))
                }

                fn visibility(law: S, input: w::CommitInput) -> L<w::ValidTime> {
                    let input = conv::from_commit_input(input).map_err(__p::invalid)?;
                    let out = <$package as $crate::Laws>::visibility(&law, input).map_err(__p::fail)?;
                    Ok(conv::to_valid_time(&out))
                }
            }

            impl __p::replay::Guest for __LawExports {
                fn evaluate(law: S, input: w::ReplayInput) -> L<w::ReplayCheck> {
                    let out = <$package as $crate::Laws>::replay(&law, conv::from_replay_input(input)).map_err(__p::fail)?;
                    Ok(conv::to_replay_check(&out))
                }
            }

            impl __p::resolve::Guest for __LawExports {
                fn rank(law: S, input: w::ResolveInput) -> L<w::Belief> {
                    let out = <$package as $crate::Laws>::belief(&law, conv::from_resolve_input(input)).map_err(__p::fail)?;
                    Ok(conv::to_belief(&out))
                }

                fn project(law: S, input: w::ResolveInput) -> L<w::Projection> {
                    let out =
                        <$package as $crate::Laws>::projection(&law, conv::from_resolve_input(input)).map_err(__p::fail)?;
                    Ok(conv::to_projection(&out))
                }

                fn freshness(law: S, input: w::FreshnessInput) -> L<w::FreshnessOutput> {
                    let out =
                        <$package as $crate::Laws>::freshness(&law, conv::from_freshness_input(input)).map_err(__p::fail)?;
                    Ok(conv::to_freshness_output(&out))
                }
            }

            $crate::bindings::__export_law_package!(__LawExports);
        };
    };
}
