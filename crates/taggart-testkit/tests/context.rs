//! `HAS context: inputs`: an extractor that declares it reads, with a
//! revision, the revisions that revision was produced from; any other reads
//! the revision alone.

use taggart_testkit::taggart_runner::Sources;
use taggart_testkit::Harness;

#[test]
fn an_extractor_that_reads_inputs_gets_the_revisions_its_input_was_produced_from() {
    let mut h = Harness::dialect();
    h.declare("context MUST IS Attribute\ncontext MUST DOMAIN Extractor\nextractor:lsp-json MUST HAS context: inputs");
    h.engine.record_revision("repo:x", "abc", &[], b"the tree").unwrap();
    h.engine.record_produced("link:x/a", "l1", &[], b"{}", "extractor:segment", "f00d", &[("repo:x", "abc")]).unwrap();

    let input = Sources::input(&h.engine, "extractor:lsp-json", "link:x/a", None).unwrap();
    assert_eq!(input.rev, "l1");
    let context: Vec<(&str, &str, &[u8])> = input.context.iter().map(|r| (r.node.as_str(), r.rev.as_str(), r.content.as_slice())).collect();
    assert_eq!(context, [("repo:x", "abc", b"the tree".as_slice())]);

    let plain = Sources::input(&h.engine, "extractor:lsp", "link:x/a", None).unwrap();
    assert!(plain.context.is_empty(), "extractor:lsp does not declare it");
}
