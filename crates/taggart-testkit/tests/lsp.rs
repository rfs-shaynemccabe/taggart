//! `extractor:lsp` end to end: a TypeScript source tree, recorded as a
//! revision, read by the real artifact (TypeScript's own language server
//! behind the `taggart-lsp` process) and committed through the pipeline.

use std::path::{Path, PathBuf};

use taggart_testkit::taggart_engine::SubmitOutcome;
use taggart_testkit::taggart_model::io::RevPoint;
use taggart_testkit::taggart_model::sha256_hex;
use taggart_testkit::taggart_model::Modality::Observed;
use taggart_testkit::taggart_ports::{BlobPort, LogPort, LogRecord};
use taggart_testkit::{built_source, fixtures_dir, sources, Harness};

/// Records `dir` as the next revision of `node`: its canonical pack.
fn snapshot(h: &mut Harness, node: &str, rev: &str, parents: &[&str], dir: &Path) {
    let tree = taggart_testkit::taggart_runner::pack::pack(dir).unwrap();
    h.engine.record_revision(node, rev, parents, &tree).unwrap();
}

/// A copy of a fixture to edit, in the test's scratch directory.
fn copy(test: &str, fixture: &str) -> PathBuf {
    let tree = taggart_testkit::taggart_runner::scratch(test).join("tree");
    let _ = std::fs::remove_dir_all(&tree);
    taggart_testkit::taggart_runner::pack::copy_dir(&fixtures_dir().join(fixture), &tree).unwrap();
    tree
}

/// `@src:` of a file's lines, in the revision its content names.
fn src(file: &str, text: &[u8], lines: (u32, u32)) -> String {
    format!("{file}@f{}#L{}-L{}", &sha256_hex(text)[..12], lines.0, lines.1)
}

const LEDGER: &str = "mod:app:shop/src/billing/ledger.ts";
const SERVICE: &str = "mod:app:shop/src/checkout/service.ts";

#[test]
fn a_typescript_tree_is_read_through_its_language_server() {
    let mut h = Harness::dialect();
    let mut s = sources("e2e-lsp");
    s.sync(&mut h.engine);
    let status = s.status().into_iter().find(|st| st.name == "extractor:lsp").unwrap();
    assert_eq!(status.fingerprint.as_deref(), Some(built_source("lsp-process").fingerprint.as_str()), "{status:?}");
    assert_eq!(status.runs_as, Some("process"));

    snapshot(&mut h, "app:shop", "r1", &[], &fixtures_dir().join("ts-shop"));
    let report = s.extract(&mut h.engine, "extractor:lsp", "app:shop", None).unwrap();
    let refused: Vec<&SubmitOutcome> = report.outcomes.iter().filter(|o| !o.is_committed()).collect();
    assert!(report.refused.is_none() && refused.is_empty(), "{report:#?}");

    for m in ["src/billing/index.ts", "src/billing/ledger.ts", "src/checkout/cart.ts", "src/checkout/service.ts"] {
        assert!(h.holds(&format!("mod:app:shop/{m}"), Observed, "IS", "Module"), "{m}");
    }
    assert!(h.holds("class:app:shop/src/billing/ledger.ts#MemoryLedger", Observed, "IMPLEMENTS", "interface:app:shop/src/billing/ledger.ts#Ledger"));
    assert!(h.holds("class:app:shop/src/checkout/service.ts#Checkout", Observed, "IMPLEMENTS", "interface:app:shop/src/checkout/service.ts#PaymentService"));
    assert!(h.holds(LEDGER, Observed, "PROVIDES", "cap:app:shop/src/billing/ledger.ts#Ledger"));
    assert!(
        h.get(LEDGER, Observed, "PROVIDES", "cap:app:shop/src/billing/ledger.ts#audit").is_none(),
        "a declaration that is not exported is no capability"
    );
    assert!(
        h.holds(SERVICE, Observed, "REQUIRES", "cap:app:shop/src/billing/ledger.ts#Ledger"),
        "an import through the barrel resolves to the declaring module"
    );
    assert!(h.holds(SERVICE, Observed, "DEPENDS-ON", LEDGER), "rule/satisfaction derives the module dependency");
    assert!(h.holds(SERVICE, Observed, "DEPENDS-ON", "mod:app:shop/src/checkout/cart.ts"));
    assert!(h.get(SERVICE, Observed, "DEPENDS-ON", "mod:app:shop/src/billing/index.ts").is_none());

    let ledger = std::fs::read(fixtures_dir().join("ts-shop/src/billing/ledger.ts")).unwrap();
    let service = std::fs::read(fixtures_dir().join("ts-shop/src/checkout/service.ts")).unwrap();
    let at = |s: &str, r: &str, o: &str| h.get(s, Observed, r, o).unwrap().claim.context("src").map(str::to_string);
    assert_eq!(at("class:app:shop/src/billing/ledger.ts#MemoryLedger", "IS", "Class"), Some(src(LEDGER, &ledger, (5, 11))), "a declaration's lines");
    assert_eq!(at(SERVICE, "REQUIRES", "cap:app:shop/src/billing/ledger.ts#Ledger"), Some(src(SERVICE, &service, (9, 9))),
        "the first use the server finds: an import through a barrel is the barrel's"
    );
    assert_eq!(at(LEDGER, "IS", "Module"), Some(src(LEDGER, &ledger, (1, 17))), "the whole file");
}

#[test]
fn each_file_is_a_revision_of_its_module() {
    let mut h = Harness::dialect();
    let mut s = sources("e2e-lsp-files");
    s.sync(&mut h.engine);
    snapshot(&mut h, "app:shop", "r1", &[], &fixtures_dir().join("ts-shop"));
    s.extract(&mut h.engine, "extractor:lsp", "app:shop", None).unwrap();

    let text = std::fs::read(fixtures_dir().join("ts-shop/src/billing/ledger.ts")).unwrap();
    let head = h.engine.stores().log.head_revision(LEDGER).expect("a revision of the module").revision;
    assert_eq!(head.rev, format!("f{}", &sha256_hex(&text)[..12]), "named by its content");
    assert_eq!(h.engine.stores().blobs.get(&head.content_hash), Some(text));
    assert_eq!(head.author.as_deref(), Some("extractor:lsp"));
    assert_eq!(head.inputs, Some(vec![RevPoint::new("app:shop", "r1")]), "it read the tree");

    let seq = h.engine.stores().log.head();
    snapshot(&mut h, "app:shop", "r2", &["r1"], &fixtures_dir().join("ts-shop"));
    s.extract(&mut h.engine, "extractor:lsp", "app:shop", None).unwrap();
    let revisions = h.engine.stores().log.since(seq).into_iter().filter(|(_, r)| matches!(r, LogRecord::Revision(r) if r.node.starts_with("mod:"))).count();
    assert_eq!(revisions, 0, "the same tree records no new file revisions");
}

#[test]
fn a_changed_tree_retracts_what_the_server_no_longer_finds() {
    let mut h = Harness::dialect();
    let mut s = sources("e2e-lsp-change");
    s.sync(&mut h.engine);
    snapshot(&mut h, "app:shop", "r1", &[], &fixtures_dir().join("ts-shop"));
    s.extract(&mut h.engine, "extractor:lsp", "app:shop", None).unwrap();
    assert!(h.holds(SERVICE, Observed, "DEPENDS-ON", "mod:app:shop/src/checkout/cart.ts"));

    let tree = copy("e2e-lsp-change", "ts-shop");
    let service = tree.join("src/checkout/service.ts");
    let text = std::fs::read_to_string(&service).unwrap();
    let text = text.replace("import { Cart } from \"./cart\";\n", "").replace("cart: Cart", "cart: { total(): number }");
    std::fs::write(&service, text).unwrap();
    snapshot(&mut h, "app:shop", "r2", &["r1"], &tree);

    let before = |h: &Harness, m: &str| h.engine.stores().log.head_revision(m).unwrap().revision;
    let (service, ledger) = (before(&h, SERVICE), before(&h, LEDGER));
    let report = s.extract(&mut h.engine, "extractor:lsp", "app:shop", None).unwrap();
    assert!(report.retracted.iter().all(SubmitOutcome::is_committed) && !report.retracted.is_empty(), "{report:#?}");
    let changed = before(&h, SERVICE);
    assert_ne!(changed.rev, service.rev, "the edited file is a new revision");
    assert_eq!(changed.parents, [service.rev], "whose parent is the one before");
    assert_eq!(before(&h, LEDGER), ledger, "an unchanged file keeps its revision");
    assert!(h.get(SERVICE, Observed, "REQUIRES", "cap:app:shop/src/checkout/cart.ts#Cart").is_none());
    assert!(h.get(SERVICE, Observed, "DEPENDS-ON", "mod:app:shop/src/checkout/cart.ts").is_none(), "the derived dependency goes with it");
    assert!(h.holds(SERVICE, Observed, "DEPENDS-ON", LEDGER));
}

#[test]
fn a_moved_declaration_moves_its_span_and_nothing_else() {
    let mut h = Harness::dialect();
    let mut s = sources("e2e-lsp-move");
    s.sync(&mut h.engine);
    snapshot(&mut h, "app:shop", "r1", &[], &fixtures_dir().join("ts-shop"));
    s.extract(&mut h.engine, "extractor:lsp", "app:shop", None).unwrap();
    let class = "class:app:shop/src/billing/ledger.ts#MemoryLedger";
    let id = h.get(class, Observed, "IS", "Class").unwrap().id;

    let tree = copy("e2e-lsp-move", "ts-shop");
    let path = tree.join("src/billing/ledger.ts");
    let moved = format!("\n{}", std::fs::read_to_string(&path).unwrap());
    std::fs::write(&path, &moved).unwrap();
    snapshot(&mut h, "app:shop", "r2", &["r1"], &tree);
    let report = s.extract(&mut h.engine, "extractor:lsp", "app:shop", None).unwrap();
    assert!(report.retracted.is_empty(), "a span is provenance, not part of the claim: {report:#?}");
    let now = h.get(class, Observed, "IS", "Class").unwrap();
    assert_eq!(now.id, id, "the same claim");
    assert_eq!(now.claim.context("src"), Some(src(LEDGER, moved.as_bytes(), (6, 12)).as_str()), "citing the new revision's lines");
}

#[test]
fn two_trees_name_their_modules_apart() {
    let mut h = Harness::dialect();
    let mut s = sources("e2e-lsp-trees");
    s.sync(&mut h.engine);
    for node in ["app:shop", "app:fork"] {
        snapshot(&mut h, node, "r1", &[], &fixtures_dir().join("ts-shop"));
        s.extract(&mut h.engine, "extractor:lsp", node, None).unwrap();
    }
    for node in ["app:shop", "app:fork"] {
        let service = format!("mod:{node}/src/checkout/service.ts");
        assert!(h.holds(&service, Observed, "DEPENDS-ON", &format!("mod:{node}/src/billing/ledger.ts")), "{node}");
    }
    assert!(h.get("mod:app:fork/src/checkout/service.ts", Observed, "DEPENDS-ON", LEDGER).is_none(), "one tree's modules never meet the other's");
}

#[test]
fn javascript_is_read_by_the_same_server() {
    let mut h = Harness::dialect();
    let mut s = sources("e2e-lsp-js");
    s.sync(&mut h.engine);
    snapshot(&mut h, "app:js", "r1", &[], &fixtures_dir().join("js-shop"));
    let report = s.extract(&mut h.engine, "extractor:lsp", "app:js", None).unwrap();
    let refused: Vec<&SubmitOutcome> = report.outcomes.iter().filter(|o| !o.is_committed()).collect();
    assert!(report.refused.is_none() && refused.is_empty(), "{report:#?}");

    let m = |p: &str| format!("mod:app:js/src/{p}");
    for p in ["cart/cart.js", "cart/view.jsx", "cart/receipt.cjs", "pricing/format.cjs", "pricing/rates.js"] {
        assert!(h.holds(&m(p), Observed, "IS", "Module"), "{p}");
    }
    assert!(h.holds("class:app:js/src/pricing/rates.js#RateTable", Observed, "IS", "Class"));
    assert!(h.holds(&m("cart/cart.js"), Observed, "DEPENDS-ON", &m("pricing/rates.js")), "an ES import");
    assert!(h.holds(&m("cart/view.jsx"), Observed, "DEPENDS-ON", &m("cart/cart.js")), "from JSX");
    assert!(h.holds(&m("cart/receipt.cjs"), Observed, "REQUIRES", "cap:app:js/src/pricing/format.cjs#formatAmount"), "through require and module.exports");
    assert!(h.holds(&m("cart/receipt.cjs"), Observed, "DEPENDS-ON", &m("pricing/format.cjs")));
    assert!(h.get(&m("pricing/format.cjs"), Observed, "DEPENDS-ON", &m("cart/receipt.cjs")).is_none(), "a require binding is no declaration");
}

#[test]
fn suitescript_amd_dependencies_are_explicit() {
    let mut h = Harness::dialect();
    let mut s = sources("e2e-lsp-amd");
    s.sync(&mut h.engine);
    snapshot(&mut h, "app:ns", "r1", &[], &fixtures_dir().join("ns-suitescript"));
    let report = s.extract(&mut h.engine, "extractor:lsp", "app:ns", None).unwrap();
    let refused: Vec<&SubmitOutcome> = report.outcomes.iter().filter(|o| !o.is_committed()).collect();
    assert!(report.refused.is_none() && refused.is_empty(), "{report:#?}");

    let m = |p: &str| format!("mod:app:ns/src/FileCabinet/SuiteScripts/{p}");
    let cap = |p: &str| format!("cap:app:ns/src/FileCabinet/SuiteScripts/{p}#default");
    assert!(h.holds(&m("lib/util.js"), Observed, "PROVIDES", &cap("lib/util.js")), "a define provides its factory's value");
    assert!(h.holds(&m("order_ue.js"), Observed, "REQUIRES", "pkg:netsuite/N/record"));
    assert!(h.holds("pkg:netsuite/N/search", Observed, "IS", "Package"));
    assert!(h.holds(&m("order_ue.js"), Observed, "DEPENDS-ON", &m("lib/util.js")), "a relative id");
    assert!(h.holds(&m("lib/util.js"), Observed, "DEPENDS-ON", &m("shared/format.js")), "the CommonJS wrapper");
    assert!(h.holds(&m("order_cs.js"), Observed, "DEPENDS-ON", &m("shared/format.js")), "an id from the File Cabinet root, in require([...])");
    assert!(h.holds(&m("report_sl.js"), Observed, "DEPENDS-ON", &m("vendor/moment.min.js")), "a path from @NAmdConfig");
    assert!(h.holds(&m("report_sl.js"), Observed, "REQUIRES", "pkg:amd/lodash"), "an id the tree does not hold is still recorded");
    assert!(h.get("mod:app:ns/src/FileCabinet/SuiteScripts/not/a/dependency.js", Observed, "IS", "Module").is_none());
    assert!(h.holds(&m("pick_rl.js"), Observed, "DEPENDS-ON", &m("lib/require_ext.js")));
    assert!(h.holds(&m("pick_rl.js"), Observed, "DEPENDS-ON", &m("shared/format.js")), "a lazy require.sync([...]) through a wrapped local require");
    assert!(h.get("pkg:amd/require", Observed, "IS", "Package").is_none(), "'require' in a define list is the loader's, not a package");

    let legacy = |p: &str| m(&format!("legacy/{p}"));
    let global = |p: &str, name: &str| format!("cap:app:ns/src/FileCabinet/SuiteScripts/legacy/{p}#{name}");
    assert!(h.holds(&legacy("count_cs.js"), Observed, "REQUIRES", &global("api_lib.js", "legacy_post")), "a 1.0 script's use of a library's global");
    assert!(h.holds(&legacy("wrapped_cs.js"), Observed, "REQUIRES", &global("api_lib.js", "legacy_post")), "from inside a closure, in a script no record deploys");
    assert!(h.get(&legacy("bin_cs.js"), Observed, "REQUIRES", &global("api_lib.js", "legacy_post")).is_none(), "bin_cs.js's record loads no api_lib.js");
    for name in ["String", "value", "enumerable"] {
        assert!(h.get(&legacy("wrapped_cs.js"), Observed, "REQUIRES", &global("api_lib.js", name)).is_none(), "{name} is the library's, not api_lib.js's");
        assert!(h.get(&global("api_lib.js", name), Observed, "IS", "Capability").is_none(), "{name}");
    }
    for (a, b) in [("count_cs.js", "bin_cs.js"), ("bin_cs.js", "count_cs.js"), ("wrapped_cs.js", "count_cs.js"), ("wrapped_cs.js", "bin_cs.js")] {
        assert!(h.get(&legacy(a), Observed, "REQUIRES", &global(b, "legacy_fieldChanged")).is_none(), "{a} declares the global it uses itself, so not {b}'s");
        assert!(h.get(&legacy(a), Observed, "DEPENDS-ON", &legacy(b)).is_none(), "{a} on {b}");
    }

    let file = |p: &str| std::fs::read(fixtures_dir().join("ns-suitescript/src/FileCabinet/SuiteScripts").join(p)).unwrap();
    let member = |name: &str| format!("cap:app:ns/src/FileCabinet/SuiteScripts/lib/session.js#{name}");
    assert!(h.holds("class:app:ns/src/FileCabinet/SuiteScripts/lib/session.js#Session", Observed, "IS", "Class"), "a class the factory declares");
    for (name, lines) in [("Session.size", (8, 10)), ("Session.save", (12, 14))] {
        let provided = h.get(&m("lib/session.js"), Observed, "PROVIDES", &member(name)).unwrap_or_else(|| panic!("{name}"));
        assert_eq!(provided.claim.context("src"), Some(src(&m("lib/session.js"), &file("lib/session.js"), lines).as_str()), "{name} at its own lines");
    }
    assert!(h.get(&member("Session._apply"), Observed, "IS", "Capability").is_none(), "a private method is no capability");
    assert!(h.holds(&m("lib/latin1.js"), Observed, "PROVIDES", &cap("lib/latin1.js")), "a file that is not UTF-8 is read as Latin-1");

    let span = |a: &str, b: &str| h.get(&m(a), Observed, "REQUIRES", &cap(b)).unwrap().claim.context("src").map(str::to_string);
    assert_eq!(span("order_ue.js", "lib/util.js"), Some(src(&m("order_ue.js"), &file("order_ue.js"), (5, 5))), "the id's literal in the define list");
    assert_eq!(span("pick_rl.js", "shared/format.js"), Some(src(&m("pick_rl.js"), &file("pick_rl.js"), (8, 8))), "the id's literal in the sync load");

    let test = |p: &str| format!("mod:app:ns/test/unit/{p}");
    let mock = "cap:app:ns/test/unit/netsuite1.0/mock/nlapi.js#nlapiSubmitRecord";
    assert!(h.holds(&test("netsuite1.0/spec/api_lib.spec.js"), Observed, "REQUIRES", &global("api_lib.js", "legacy_post")), "a spec, through its Karma page's globals");
    assert!(h.holds(&test("netsuite1.0/spec/api_lib.spec.js"), Observed, "REQUIRES", mock));
    assert!(h.get(&legacy("api_lib.js"), Observed, "REQUIRES", mock).is_none(), "the mock beside it on the test page is not what NetSuite loads it with");
    assert!(h.get(&legacy("api_lib.js"), Observed, "DEPENDS-ON", &test("netsuite1.0/mock/nlapi.js")).is_none());
    let spec = test("netsuite2.0/spec/util.spec.js");
    assert!(h.holds(&spec, Observed, "DEPENDS-ON", &m("lib/util.js")), "an id through the paths of the run's require.config");
    assert!(h.holds(&spec, Observed, "DEPENDS-ON", &test("netsuite2.0/mock/N/record.js")), "N/ on a test page is its mock");
    assert!(h.get(&spec, Observed, "REQUIRES", "pkg:netsuite/N/record").is_none());

    let view = |p: &str| format!("mod:app:ns/web/Views/{p}");
    let window = "cap:app:ns/window#viewModel";
    let pick_spec = test("web/spec/pick.spec.js");
    assert!(h.holds(window, Observed, "IS", "Capability"), "a global two views of one page declare is the window's");
    for p in ["pick.js", "count.js"] {
        let own = format!("cap:app:ns/web/Views/{p}#viewModel");
        assert!(h.holds(&own, Observed, "IMPLEMENTS", window), "{p} declares its implementation");
        assert!(h.holds(&view(p), Observed, "PROVIDES", &own), "{p}");
        assert!(h.get(&pick_spec, Observed, "REQUIRES", &own).is_none(), "the spec uses the window's, not {p}'s");
    }
    assert!(h.holds(&pick_spec, Observed, "REQUIRES", window));
    assert!(h.holds(&pick_spec, Observed, "DEPENDS-ON", &view("pick.js")), "through the one view that declares PickViewModel");
    assert!(h.get(&pick_spec, Observed, "DEPENDS-ON", &view("count.js")).is_none());

    let function = |p: &str, name: &str| format!("cap:app:ns/src/FileCabinet/SuiteScripts/Functions/{p}#{name}");
    let keep_alive = function("mobile.js", "MobileFunction.keepAlive");
    let provided = h.get(&m("Functions/mobile.js"), Observed, "PROVIDES", &keep_alive).expect("a method added through the prototype, in a factory");
    assert_eq!(provided.claim.context("src"), Some(src(&m("Functions/mobile.js"), &file("Functions/mobile.js"), (9, 11)).as_str()), "at its function's lines");
    for member in ["pick", "collect", "ping", "release"] {
        let cap = format!("cap:app:ns/web/Views/pick.js#PickViewModel.{member}");
        assert!(h.holds(&view("pick.js"), Observed, "PROVIDES", &cap), "{member}, through this or its alias, offered with PickViewModel");
    }
    assert!(h.get("cap:app:ns/web/Views/count.js#CountViewModel.count", Observed, "IS", "Capability").is_none(), "nothing outside count.js uses CountViewModel");

    let pick = view("pick.js");
    assert!(h.holds(&pick, Observed, "REQUIRES", &function("picking.js", "PickingFunction.collect")), "a command through the dispatching RESTlet, by the view's path");
    assert!(h.holds(&pick, Observed, "REQUIRES", &keep_alive), "by a literal path");
    assert!(h.holds(&pick, Observed, "REQUIRES", &function("picking.js", "default")), "a command no class of the module declares");
    assert!(h.holds(&pick, Observed, "DEPENDS-ON", &m("Functions/picking.js")));
    assert!(h.holds(&pick, Observed, "DEPENDS-ON", &m("Functions/mobile.js")));
    assert!(h.get(&m("Restlet/api_rl.js"), Observed, "DEPENDS-ON", &m("Functions/picking.js")).is_none(), "the dispatcher names no module");

    let doc = |p: &str| format!("doc:app:ns/src/Objects/{p}");
    let objects = |p: &str| std::fs::read(fixtures_dir().join("ns-suitescript/src/Objects").join(p)).unwrap();
    let event = "cap:app:ns/src/Objects/customrecord_pick_event.xml#customrecord_pick_event";
    assert!(h.holds(&doc("customrecord_pick_event.xml"), Observed, "IS", "Document"), "an SDF record is a document");
    let provided = h.get(&doc("customrecord_pick_event.xml"), Observed, "PROVIDES", event).expect("the object it declares");
    assert_eq!(provided.claim.context("src"), Some(src(&doc("customrecord_pick_event.xml"), &objects("customrecord_pick_event.xml"), (1, 1)).as_str()));
    assert!(h.holds(&m("lib/session.js"), Observed, "REQUIRES", event), "by the record type's id");
    assert!(h.holds(&m("lib/session.js"), Observed, "DEPENDS-ON", &doc("customrecord_pick_event.xml")));
    assert!(h.holds(&m("Functions/picking.js"), Observed, "DEPENDS-ON", &doc("customscript_fulfil_mr.xml")), "a task by the script's id");
    assert!(h.holds(&doc("customscript_fulfil_mr.xml"), Observed, "DEPENDS-ON", &m("Functions/fulfil_mr.js")), "a script record on its script file");
    assert!(h.holds(&doc("customscript_legacy_count.xml"), Observed, "IS", "Document"));
    assert!(h.get(&doc("customscript_legacy_count.xml"), Observed, "DEPENDS-ON", &legacy("count_cs.js")).is_none(), "a 1.0 script offers no factory value");
}

#[test]
fn content_that_is_not_a_tree_is_a_health_warning() {
    let mut h = Harness::dialect();
    let mut s = sources("e2e-lsp-text");
    s.sync(&mut h.engine);
    h.commit("mod:a", "mod:a IS Module");
    let e = s.extract(&mut h.engine, "extractor:lsp", "mod:a", None).unwrap_err();
    assert!(e.contains("not a source tree"), "{e}");
    assert!(h.engine.warnings().iter().any(|w| w.starts_with("health:") && w.contains("not a source tree")));
}
