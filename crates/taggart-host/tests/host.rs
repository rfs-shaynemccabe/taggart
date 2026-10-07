use std::sync::OnceLock;

use taggart_host::entry::{Admit, Key, Parse, Register};
use taggart_host::{Call, Failure, Host, LawError, LoadError, NoQueries, Package, QueryProvider, Read};
use taggart_model::codec::decode;
use taggart_model::io::{AdmitInput, KeyInput, ParseInput, WriteView};
use taggart_model::query::{shape, Answer, Query, RelationInfo};
use taggart_model::{Claim, ClaimKey, KeyObject, Modality, Term, Verdict};

fn built() -> &'static (Vec<u8>, String) {
    static BUILT: OnceLock<(Vec<u8>, String)> = OnceLock::new();
    BUILT.get_or_init(|| {
        let b = taggart_lawbuild::build("test-laws").expect("building test-laws");
        (b.bytes().unwrap(), b.fingerprint)
    })
}

fn host() -> &'static Host {
    static HOST: OnceLock<Host> = OnceLock::new();
    HOST.get_or_init(|| Host::new().unwrap())
}

fn package() -> Package {
    let (bytes, fp) = built();
    host().load(bytes, fp).unwrap()
}

fn claim(subject: Term, relation: &str, object: Term) -> Claim {
    Claim::new(subject, Modality::Observed, relation, object)
}

fn key_input(subject: Term, relation: &str, object: Term) -> KeyInput {
    KeyInput { claim: claim(subject, relation, object) }
}

fn admit_input(tags: &[&str]) -> AdmitInput {
    let mut c = claim(Term::node("a"), "USES", Term::node("b"));
    c.tags = tags.iter().map(|t| t.to_string()).collect();
    let key = ClaimKey {
        subject: "a".into(),
        relation: "USES".into(),
        modality: Modality::Observed,
        object: KeyObject::Node("b".into()),
        contexts: vec![],
    };
    AdmitInput {
        write: WriteView {
            claim: c,
            id: key.id(),
            key,
            source: "agent:x".into(),
            source_types: vec![],
            deterministic: false,
            lineage: true,
            anchor: Some(taggart_model::io::RevPoint::new("mod:a", "r1")),
            derived: false,
            because: vec![],
            capped: false,
            retract: false,
        },
    }
}

#[test]
fn verdict_laws_run() {
    let p = package();
    let pass = p.evaluate::<Admit>(host(), Call::new("law/test-pass"), &admit_input(&[]), &mut NoQueries);
    assert_eq!(pass.result, Ok(Verdict::Pass));
    let reject = p.evaluate::<Admit>(host(), Call::new("law/test-reject"), &admit_input(&[]), &mut NoQueries);
    assert_eq!(reject.result, Ok(Verdict::reject("law/test-reject rejects everything")));
    assert!(reject.fuel_used > 0, "calls are metered");
}

#[test]
fn unknown_laws_fail() {
    let p = package();
    let out = p.evaluate::<Admit>(host(), Call::new("law/nope"), &admit_input(&[]), &mut NoQueries);
    assert_eq!(out.result, Err(LawError::Failure(Failure::UnknownLaw("law/nope".into()))));
    let decl = taggart_model::io::Declaration {
        writer: "agent:x".into(),
        kernel: "kernel@1".into(),
        kind: taggart_model::io::DeclKind::Grant { relation: "USES".into(), grantee: "agent:x".into(), modality: Modality::Must },
    };
    let out = p.evaluate::<Register>(host(), Call::new("law/test-pass"), &decl, &mut NoQueries);
    assert!(matches!(out.result, Err(LawError::Failure(Failure::UnknownLaw(_)))), "hooks are separate");
}

#[test]
fn a_fingerprint_mismatch_refuses_the_artifact() {
    let (bytes, _) = built();
    let wrong = "0".repeat(64);
    assert!(matches!(host().load(bytes, &wrong), Err(LoadError::FingerprintMismatch { .. })));
    let mut tampered = bytes.clone();
    *tampered.last_mut().unwrap() ^= 1;
    let (_, fp) = built();
    assert!(matches!(host().load(&tampered, fp), Err(LoadError::FingerprintMismatch { .. })));
}

fn load_wat(wat: &str) -> Result<Package, LoadError> {
    let wasm = wat::parse_str(wat).unwrap();
    let fp = taggart_model::sha256_hex(&wasm);
    host().load(&wasm, &fp)
}

#[test]
fn only_the_taggart_law_imports_are_allowed() {
    let err = load_wat(
        r#"(component
             (import "taggart:law/query@1.0.0" (instance))
             (import "wasi:clocks/wall-clock@0.2.0" (instance)))"#,
    )
    .err()
    .expect("an extra import is refused");
    assert_eq!(err, LoadError::ForbiddenImport("wasi:clocks/wall-clock@0.2.0".into()));
}

#[test]
fn a_package_built_for_another_abi_is_refused() {
    let err = load_wat(r#"(component (import "taggart:law/query@0.1.0" (instance)))"#).err().unwrap();
    assert_eq!(err, LoadError::AbiMismatch("taggart:law/query@0.1.0".into()));
}

#[test]
fn running_out_of_fuel_fails_the_call_only() {
    let p = package();
    let out = p.evaluate::<Admit>(host(), Call::new("law/test-spin").fuel(1_000_000), &admit_input(&[]), &mut NoQueries);
    assert_eq!(out.result, Err(LawError::OutOfFuel));
    assert_eq!(out.fuel_used, 1_000_000);
    let next = p.evaluate::<Admit>(host(), Call::new("law/test-pass"), &admit_input(&[]), &mut NoQueries);
    assert_eq!(next.result, Ok(Verdict::Pass), "the package still works afterwards");
}

/// Instances come from a pool, so slots are reused, many more times than
/// the pool has slots; none keeps what an earlier call left in it.
#[test]
fn every_call_sees_a_fresh_instance() {
    let p = package();
    let trap = ParseInput { part: "claim".into(), text: "a USES b".into() };
    for n in 0..300 {
        if n % 50 == 0 {
            let out = p.evaluate::<Parse>(host(), Call::new("law/test-trap"), &trap, &mut NoQueries);
            assert!(matches!(out.result, Err(LawError::Trap(_))));
        }
        let out = p.evaluate::<Admit>(host(), Call::new("law/test-stateful"), &admit_input(&[]), &mut NoQueries);
        assert_eq!(out.result, Ok(Verdict::reject("call 1")), "call {n}");
    }
}

#[test]
fn a_trap_fails_the_call() {
    let p = package();
    let input = ParseInput { part: "claim".into(), text: "a USES b".into() };
    let out = p.evaluate::<Parse>(host(), Call::new("law/test-trap"), &input, &mut NoQueries);
    assert!(matches!(out.result, Err(LawError::Trap(_))), "{:?}", out.result);
}

struct Relations(Vec<String>);

impl QueryProvider for Relations {
    fn answer(&mut self, query: &Query) -> Result<Answer, String> {
        let Query::Relation(name) = query else { panic!("{query:?}") };
        self.0.push(name.clone());
        Ok(Answer::Relation(Some(RelationInfo { name: name.clone(), canonical: "REQUIRES".into(), ..Default::default() })))
    }
}

#[test]
fn queries_are_limited_to_declared_shapes_and_recorded() {
    let p = package();
    let reads = vec![shape::RELATION.to_string()];
    let mut provider = Relations(Vec::new());
    let input = key_input(Term::node("a"), "NEEDS", Term::node("b"));
    let out = p.evaluate::<Key>(host(), Call::new("law/test-query").reads(&reads), &input, &mut provider);
    assert_eq!(out.result.unwrap().key.relation, "REQUIRES");
    assert_eq!(provider.0, vec!["NEEDS".to_string()]);
    assert_eq!(out.reads, vec![Read { shape: "relation".into(), bindings: vec!["NEEDS".into()] }]);

    let out = p.evaluate::<Key>(host(), Call::new("law/test-sneaky").reads(&reads), &input, &mut provider);
    assert_eq!(out.result, Err(LawError::UndeclaredQuery("owner".into())));
    assert!(out.reads.is_empty(), "an undeclared read is not recorded as a read");

    let out = p.evaluate::<Key>(host(), Call::new("law/test-query"), &input, &mut provider);
    assert_eq!(out.result, Err(LawError::UndeclaredQuery("relation".into())), "no reads declared, none allowed");
}

/// The computing hooks share an instance between calls, yet each call asks
/// its own provider, records only its own reads, and gets its own fuel; a
/// call that fails leaves no instance behind for the next.
#[test]
fn computing_hooks_keep_an_instance_between_calls() {
    let p = package();
    let reads = vec![shape::RELATION.to_string()];
    let input = key_input(Term::node("a"), "NEEDS", Term::node("b"));
    let call = || Call::new("law/test-query").reads(&reads);
    let first = p.evaluate::<Key>(host(), call(), &input, &mut Relations(Vec::new())).fuel_used;
    for n in 0..300 {
        let mut provider = Relations(Vec::new());
        let out = p.evaluate::<Key>(host(), call(), &input, &mut provider);
        assert_eq!(out.result.unwrap().key.relation, "REQUIRES", "call {n}");
        assert_eq!(provider.0, vec!["NEEDS".to_string()], "call {n} asks its own provider");
        assert_eq!(out.reads, vec![Read { shape: "relation".into(), bindings: vec!["NEEDS".into()] }], "call {n}");
        assert!(out.fuel_used > 0 && out.fuel_used < first * 2, "call {n} is metered on its own: {} after {first}", out.fuel_used);
        if n % 50 == 0 {
            let out = p.evaluate::<Key>(host(), Call::new("law/test-sneaky").reads(&reads), &input, &mut provider);
            assert_eq!(out.result, Err(LawError::UndeclaredQuery("owner".into())), "call {n}");
            let out = p.evaluate::<Key>(host(), call().fuel(first / 2), &input, &mut Relations(Vec::new()));
            assert_eq!(out.result, Err(LawError::OutOfFuel), "call {n} has only its own budget");
        }
    }
}

#[test]
fn nans_are_canonical() {
    let p = package();
    let input = key_input(Term::Number("0".into()), "RATIO", Term::Number("0".into()));
    let out = p.evaluate::<Key>(host(), Call::new("law/test-nan"), &input, &mut NoQueries);
    let bits = u64::from_str_radix(&out.result.unwrap().key.subject, 16).unwrap();
    assert_eq!(bits, 0x7ff8_0000_0000_0000, "0/0 is the canonical NaN on every CPU");
}

#[test]
fn split_verdicts_carry_parts() {
    let p = package();
    let out = p.evaluate::<Admit>(host(), Call::new("law/test-split"), &admit_input(&["1", "2", "3"]), &mut NoQueries);
    let Ok(Verdict::Split { parts, .. }) = out.result else { panic!("{:?}", out.result) };
    let parts: Vec<Vec<String>> = parts.iter().map(|b| decode::<AdmitInput>(b).unwrap().write.claim.tags).collect();
    assert_eq!(parts, vec![vec!["1".to_string()], vec!["2".to_string(), "3".to_string()]]);
}

#[test]
fn compiled_code_is_cached_on_disk() {
    let (bytes, fp) = built();
    let dir = std::env::temp_dir().join(format!("taggart-host-cache-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    Host::new().unwrap().with_cache_dir(&dir).load(bytes, fp).unwrap();
    let files: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(files.len(), 1, "one cache entry per (fingerprint, engine)");
    assert!(files[0].to_string_lossy().starts_with(fp.as_str()));
    let fresh = Host::new().unwrap().with_cache_dir(&dir);
    let p = fresh.load(bytes, fp).unwrap();
    let out = p.evaluate::<Admit>(&fresh, Call::new("law/test-pass"), &admit_input(&[]), &mut NoQueries);
    assert_eq!(out.result, Ok(Verdict::Pass));
    let _ = std::fs::remove_dir_all(&dir);
}
