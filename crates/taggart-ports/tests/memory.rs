use taggart_ports::memory::{HashEmbedder, Memory};
use taggart_ports::{conformance, cosine, EmbedPort};

#[test]
fn memory_backend_conforms() {
    conformance::run::<Memory>();
}

#[test]
fn the_hash_embedder_scores_shared_words() {
    let e = HashEmbedder::default();
    let a = e.embed("invoice total tax").unwrap();
    let b = e.embed("the invoice total, with Tax").unwrap();
    let c = e.embed("rain over mountains").unwrap();
    assert!(cosine(&a, &b) > 0.7);
    assert!(cosine(&a, &c) < 0.3);
    assert_eq!(a, e.embed("invoice total tax").unwrap());
    assert!(e.embed("").unwrap().iter().all(|x| *x == 0.0));
}
