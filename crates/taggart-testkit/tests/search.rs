//! Search (kernel/search): the head revisions of indexed types' nodes,
//! chunked and embedded, ranked against a query. The harness's embedder
//! hashes words, so a query finds the texts that share its words.

use taggart_testkit::{Harness, OWNER};

const SEARCH: &str = include_str!("../../taggart-kernel/kernel-search.tg");
const NOTES: &str = "dialect/notes MUST IS Dialect
  HAS gloss: \"Notes, which are indexed for search, and memos, which are not\"
  EXTENDS kernel/search
Note MUST IS Type
  HAS gloss: \"A note\"
  HAS index: embedding
Memo MUST IS Type
  HAS gloss: \"A memo\"
UNDER MUST IS Relation
  HAS gloss: \"Note S sits under note O\"
  DOMAIN Note
  RANGE Note
title MUST IS Attribute
  HAS gloss: \"A note's title\"
  DOMAIN Note
  RANGE Text
  HAS property: functional
Note MUST HAS index-context: UNDER
";

fn notes() -> Harness {
    let mut h = Harness::dialect();
    for (label, text) in [("kernel/search", SEARCH), ("dialect/notes", NOTES)] {
        let outcomes = h.install(label, text);
        assert!(outcomes.iter().all(|o| o.is_committed()), "{label}: {outcomes:#?}");
    }
    h.declare("note:pick MUST IS Note\nnote:pack MUST IS Note\nmemo:pick MUST IS Memo");
    h
}

fn drain(h: &mut Harness) -> Vec<(String, Option<String>, usize)> {
    let mut out = Vec::new();
    while let Some(r) = h.engine.index_next() {
        let r = r.expect("indexing succeeds");
        out.push((r.node, r.rev, r.chunks));
    }
    out
}

fn record(h: &mut Harness, node: &str, rev: &str, parents: &[&str], text: &str) {
    h.engine.record_revision(node, rev, parents, text.as_bytes()).unwrap();
}

#[test]
fn an_indexed_head_is_found_and_others_are_not() {
    let mut h = notes();
    record(&mut h, "note:pick", "r1", &[], "# Picking\n\nPick order walks the picker through the bins of a sales order.");
    record(&mut h, "note:pack", "r1", &[], "# Packing\n\nThe pack station prints shipping labels for cartons.");
    record(&mut h, "memo:pick", "r1", &[], "pick order bins sales order");
    assert_eq!(h.engine.index_pending(), 2, "a memo is not of an indexed type");
    assert_eq!(drain(&mut h), [("note:pack".into(), Some("r1".into()), 1), ("note:pick".into(), Some("r1".into()), 1)]);
    let hits = h.engine.search("pick order bins", 5, &[]).unwrap();
    let nodes: Vec<&str> = hits.iter().map(|h| h.node.as_str()).collect();
    assert_eq!(nodes[0], "note:pick", "{hits:#?}");
    assert!(!nodes.contains(&"memo:pick"));
    assert_eq!((hits[0].rev.as_str(), hits[0].chunk, hits[0].heading.as_str()), ("r1", 0, "Picking"));
    assert!(hits[0].text.contains("sales order"));
    assert!(hits[0].score > hits.last().unwrap().score || hits.len() == 1);
}

#[test]
fn a_new_head_replaces_the_old_ones_chunks() {
    let mut h = notes();
    record(&mut h, "note:pick", "r1", &[], "# Picking\n\nPick order walks the picker through the bins of a sales order.");
    drain(&mut h);
    record(&mut h, "note:pick", "r2", &["r1"], "# Picking\n\nNow it only mentions cartons and labels.");
    assert_eq!(drain(&mut h), [("note:pick".into(), Some("r2".into()), 1)]);
    let hits = h.engine.search("bins of a sales order", 5, &[]).unwrap();
    assert!(hits.iter().all(|hit| hit.rev == "r2"), "r1's chunks are gone: {hits:#?}");
    assert_eq!(drain(&mut h), [], "indexing is done until the head moves");
}

#[test]
fn search_keeps_to_the_types_asked_for() {
    let mut h = notes();
    record(&mut h, "note:pick", "r1", &[], "# Picking\n\nPick order walks the picker through the bins.");
    drain(&mut h);
    assert_eq!(h.engine.search("pick order", 5, &["Note".into()]).unwrap().len(), 1);
    assert!(h.engine.search("pick order", 5, &["Memo".into()]).unwrap().is_empty());
    assert_eq!(h.engine.search("pick order", 5, &["Thing".into()]).unwrap().len(), 1, "supertypes count");
}

#[test]
fn reindex_takes_in_nodes_typed_after_their_revisions() {
    let mut h = notes();
    record(&mut h, "note:late", "r1", &[], "# Late\n\nWritten before anyone said it was a note.");
    assert_eq!(h.engine.index_pending(), 0, "not yet a note");
    h.declare("note:late MUST IS Note");
    record(&mut h, "note:pick", "r1", &[], "# Picking\n\nPick order.");
    drain(&mut h);
    assert!(h.engine.search("written before anyone said", 5, &[]).unwrap().iter().all(|hit| hit.node != "note:late"));
    assert_eq!(h.engine.reindex(), 2, "every note with a revision");
    assert_eq!(drain(&mut h).len(), 2);
    assert_eq!(h.engine.search("written before anyone said", 1, &[]).unwrap()[0].node, "note:late");
}

#[test]
fn a_node_is_indexed_as_it_says_in_place_of_its_type() {
    let mut h = notes();
    record(&mut h, "note:pick", "r1", &[], "# Picking\n\nPick order walks the picker through the bins.");
    record(&mut h, "memo:pick", "r1", &[], "# Memo\n\nPick order walks the picker through the bins.");
    drain(&mut h);
    let found = |h: &Harness| -> Vec<String> { h.engine.search("pick order bins", 5, &[]).unwrap().into_iter().map(|hit| hit.node).collect() };
    assert_eq!(found(&h), ["note:pick"]);

    h.declare("note:pick MUST HAS index-as: unindexed");
    assert!(found(&h).is_empty(), "search passes it over before the queue drops it");
    assert_eq!(drain(&mut h), [("note:pick".into(), None, 0)], "the queue drops it");
    assert_eq!(h.engine.reindex(), 1, "reindex looks at it, and drops it again");
    drain(&mut h);
    assert!(found(&h).is_empty());

    assert!(h.say_one(OWNER, "note:pick MUST HAS index-as: unindexed @ 0%").is_committed());
    assert_eq!(drain(&mut h), [("note:pick".into(), Some("r1".into()), 1)], "retracted, its type indexes it again");

    h.declare("memo:pick MUST HAS index-as: embedding");
    assert_eq!(drain(&mut h), [("memo:pick".into(), Some("r1".into()), 1)], "a memo that says so is indexed");
    assert_eq!(found(&h).len(), 2);
}

#[test]
fn chunks_are_embedded_under_the_titles_above_them() {
    let mut h = notes();
    h.declare("note:receive MUST IS Note\nnote:design MUST IS Note\nnote:design MUST UNDER note:receive");
    record(&mut h, "note:design", "r1", &[], "# Design Decisions\n\nRfsMath rounds quantities.");
    record(&mut h, "note:pick", "r1", &[], "# Picking\n\nPick order walks the picker through the bins.");
    drain(&mut h);
    let rank = |h: &Harness, node: &str| {
        let hits = h.engine.search("receive order", 5, &[]).unwrap();
        hits.iter().position(|hit| hit.node == node).unwrap_or(usize::MAX)
    };
    assert!(rank(&h, "note:pick") < rank(&h, "note:design"), "untitled, note:receive adds nothing yet");

    h.declare("note:receive MUST HAS title: `Receive Order`");
    record(&mut h, "note:receive", "r1", &[], "# Receive Order\n\nReceiving against purchase orders.");
    assert_eq!(
        drain(&mut h),
        [("note:receive".into(), Some("r1".into()), 1), ("note:design".into(), Some("r1".into()), 1)],
        "indexing note:receive takes in the note under it, whose context changed"
    );
    assert!(rank(&h, "note:design") < rank(&h, "note:pick"), "now embedded under Receive Order");
    let after = h.engine.search("receive order", 5, &[]).unwrap();
    let design = after.iter().find(|hit| hit.node == "note:design").unwrap();
    assert_eq!(design.text, "# Design Decisions\n\nRfsMath rounds quantities.", "the context is embedded, not stored as the chunk's text");

    record(&mut h, "note:receive", "r2", &["r1"], "# Receive Order\n\nNow also transfer orders.");
    assert_eq!(drain(&mut h), [("note:receive".into(), Some("r2".into()), 1), ("note:design".into(), None, 0)], "same title, so the note under it is unchanged");
}
