//! The real model over the testkit's TypeScript fixtures.

use std::path::Path;

use taggart_cluster_extractor::{cluster, files, File};
use taggart_embed::Bge;
use taggart_ports::EmbedPort;

fn archive(dir: &Path) -> Vec<u8> {
    fn add(b: &mut tar::Builder<Vec<u8>>, root: &Path, dir: &Path) {
        let mut entries: Vec<_> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()).collect();
        entries.sort();
        for p in entries {
            if p.is_dir() {
                add(b, root, &p);
            } else {
                b.append_path_with_name(&p, p.strip_prefix(root).unwrap()).unwrap();
            }
        }
    }
    let mut b = tar::Builder::new(Vec::new());
    add(&mut b, dir, dir);
    b.into_inner().unwrap()
}

/// Each cluster's members, medoid first, and the kept edges.
fn clusters_of(fixture: &str) -> (Vec<Vec<String>>, Vec<(usize, usize, f32)>) {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../taggart-testkit/fixtures").join(fixture);
    let files: Vec<File> = files(&archive(&dir)).unwrap();
    let bge = Bge::cached().expect("the embedding model");
    let vectors: Vec<Vec<f32>> = files.iter().map(|f| bge.embed(&f.text).unwrap()).collect();
    let c = cluster(&vectors, 10);
    let groups = c.clusters.iter().map(|k| k.members.iter().map(|&i| files[i].module.clone()).collect()).collect();
    (groups, c.edges)
}

#[test]
fn two_domains_fall_into_two_clusters() {
    let (groups, edges) = clusters_of("ts-domains");
    assert_eq!(groups.len(), 2, "{groups:?} {edges:?}");
    for g in &groups {
        let domain = g[0].split('/').nth(1).unwrap();
        assert!(g.iter().all(|m| m.split('/').nth(1) == Some(domain)), "{groups:?}");
        assert_eq!(g.len(), 3, "{groups:?}");
    }
}

#[test]
fn a_tree_that_imports_across_folders_is_one_cluster() {
    // checkout/service uses billing's Ledger, and the model puts it nearest
    // billing/ledger: the four files form one cluster.
    let (groups, edges) = clusters_of("ts-shop");
    assert_eq!(groups.len(), 1, "{groups:?} {edges:?}");
    assert_eq!(groups[0].len(), 4, "{groups:?}");
}
