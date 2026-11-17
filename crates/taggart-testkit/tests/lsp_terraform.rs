//! `extractor:lsp-terraform` end to end, with dialect/terraform and the real
//! artifacts: a repository's commit read in segments, as the hub's ingest
//! path runs it, and a snapshot read in one pass. Every claim is admitted,
//! and the modules depend on each other as their references say.

use std::path::Path;

use taggart_lsp_extractor::segment;
use taggart_testkit::taggart_engine::{RunReport, SubmitOutcome};
use taggart_testkit::taggart_model::Modality::Observed;
use taggart_testkit::{fixture, fixtures_dir, sources, Harness};

const REPO: &str = "repo:infra";

fn record(h: &mut Harness, node: &str, dir: &Path) {
    let tree = taggart_testkit::taggart_runner::pack::pack(dir).unwrap();
    h.engine.record_revision(node, "r1", &[], &tree).unwrap();
}

fn committed(report: Result<RunReport, String>, what: &str) -> usize {
    let report = report.unwrap_or_else(|e| panic!("{what}: {e}"));
    let refused: Vec<&SubmitOutcome> = report.outcomes.iter().filter(|o| !o.is_committed()).collect();
    assert!(report.refused.is_none() && refused.is_empty(), "{what}: {report:#?}");
    report.outcomes.len()
}

fn harness() -> Harness {
    let mut h = Harness::dialect();
    for (label, file) in [("dialect/ingest", "dialect-ingest.tg"), ("dialect/terraform", "dialect-terraform.tg")] {
        let refused: Vec<SubmitOutcome> = h.install(label, &fixture(file)).into_iter().filter(|o| !o.is_committed()).collect();
        assert!(refused.is_empty(), "{label}: {refused:#?}");
    }
    h
}

#[test]
fn a_terraform_repository_read_in_segments_is_admitted_whole() {
    let mut h = harness();
    let mut s = sources("e2e-lsp-terraform");
    s.sync(&mut h.engine);
    record(&mut h, REPO, &fixtures_dir().join("tf-infra"));
    committed(s.extract(&mut h.engine, "extractor:segment", REPO, None), "the cut");
    let cut: Vec<String> = h.engine.query("?s IS Segment").unwrap().into_iter().map(|r| r.bindings["s"].clone()).collect();
    assert!(cut.iter().any(|n| n.starts_with("seg:repo:infra/terraform/")), "{cut:#?}");
    for prefix in ["seg:", "link:"] {
        for node in cut.iter().filter(|n| n.starts_with(prefix)) {
            committed(s.extract(&mut h.engine, &segment::extractor(node, REPO).unwrap(), node, None), node);
        }
    }

    let m = |p: &str| format!("mod:repo:infra/{p}");
    let root = "tfmod:repo:infra/.";
    let bucket = "tfmod:repo:infra/modules/bucket";
    let role = "tfres:repo:infra/.#aws_iam_role.replication";
    assert!(h.holds(root, Observed, "IS", "TerraformModule"));
    assert!(h.holds(&m("iam.tf"), Observed, "PART-OF", root));
    assert!(h.holds(role, Observed, "IS", "TerraformResource"));
    assert!(h.holds(role, Observed, "PART-OF", root));
    assert!(h.holds(&m("iam.tf"), Observed, "PROVIDES", role));
    assert!(h.holds(&m("main.tf"), Observed, "REQUIRES", "pkg:terraform/hashicorp/aws"));
    assert!(h.holds("tfcall:repo:infra/.#vpc", Observed, "INSTANTIATES", "pkg:terraform/terraform-aws-modules/vpc/aws"));
    assert!(h.holds("tfcall:repo:infra/.#logs", Observed, "INSTANTIATES", bucket));
    assert!(h.holds("tfcall:repo:infra/envs/prod#infra", Observed, "INSTANTIATES", root), "a call up the tree");
    assert!(h.holds("tfcall:repo:infra/.#logs", Observed, "REFERENCES", "tfvar:repo:infra/modules/bucket#name"));
    assert!(h.holds("tfcall:repo:infra/.#replica", Observed, "REFERENCES", "tfprov:repo:infra/.#aws.replica"));
    assert!(h.holds("tfout:repo:infra/.#logs_bucket", Observed, "REFERENCES", "tfout:repo:infra/modules/bucket#arn"));
    assert!(h.holds("tfout:repo:infra/envs/prod#logs", Observed, "REFERENCES", "tfout:repo:infra/.#logs_bucket"));
    assert!(h.holds(&m("outputs.tf"), Observed, "REQUIRES", role));
    assert!(h.holds(&m("outputs.tf"), Observed, "DEPENDS-ON", &m("iam.tf")), "rule/satisfaction derives it");
    assert!(h.holds(&m("main.tf"), Observed, "DEPENDS-ON", &m("modules/bucket/variables.tf")), "a call depends on the variables it sets");
    assert!(h.holds(&m("envs/prod/main.tf"), Observed, "DEPENDS-ON", &m("outputs.tf")));
}

#[test]
fn a_terraform_snapshot_read_in_one_pass_is_admitted_whole() {
    let mut h = harness();
    let mut s = sources("e2e-lsp-terraform-single");
    s.sync(&mut h.engine);
    record(&mut h, "snapshot:infra", &fixtures_dir().join("tf-infra"));
    assert!(committed(s.extract(&mut h.engine, "extractor:lsp-terraform", "snapshot:infra", None), "extractor:lsp-terraform") > 0);
    assert!(h.holds("tfcall:snapshot:infra/.#logs", Observed, "INSTANTIATES", "tfmod:snapshot:infra/modules/bucket"));
    assert!(h.holds("mod:snapshot:infra/outputs.tf", Observed, "DEPENDS-ON", "mod:snapshot:infra/iam.tf"));
}
