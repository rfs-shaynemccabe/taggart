//! `extractor:cluster`: embeds each source file of a tree and reports which
//! files are similar and the clusters they form.
//!
//! A revision's content is the tree as a ustar archive, as `extractor:lsp`
//! reads it. Each source file (a module, named as `extractor:lsp` names it)
//! is embedded from its path and text, cut at the model's token limit. Then:
//!
//! - each file's `top_k` nearest files by cosine similarity, which keeps
//!   the graph at n times k edges: exactly, comparing every pair, below
//!   [`HNSW_FROM`] files, and from there approximately, from a
//!   deterministic HNSW graph ([`hnsw`]);
//! - the mutual-kNN graph: an edge where each file is among the other's
//!   nearest, kept when its similarity is at least the mean of all mutual
//!   edges, so a small tree does not collapse into one cluster;
//! - label propagation over that graph, visiting files by path, each taking
//!   the label with the heaviest edges, ties to the earliest path;
//! - each label with two or more members is a cluster, named
//!   `cluster:<tree>/<medoid path>`: the member most similar to the others.
//!
//! It reports, in kernel/cluster, all empirical:
//!
//! - `mod:A LIKELY SIMILAR-TO mod:B @score:0.83` for each kept edge;
//! - `cluster:M LIKELY IS Cluster`, `cluster:M LIKELY HAS cohesion: 0.81`
//!   (the members' mean similarity to the medoid);
//! - `mod:A LIKELY IN cluster:M` for each member.
//!
//! The same tree and the same model give the same claims, in the same order.
//! Each file's vector is cached by the model and the text ([`Cached`]), so a
//! run re-embeds only the files that changed.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde::Deserialize;
use sha2::{Digest, Sha256};
use taggart_lsp_extractor::{module_of, Language, Names};
use taggart_ports::{cosine, EmbedPort};
use taggart_source_sdk::Revision;

pub mod hnsw;

/// From this many files on, nearest files come from [`hnsw`] rather than
/// from every pair.
pub const HNSW_FROM: usize = 2000;

/// What `HAS config:` may set.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Params {
    pub top_k: usize,
}

impl Default for Params {
    fn default() -> Self {
        Params { top_k: 10 }
    }
}

impl Params {
    pub fn parse(config: Option<&[u8]>) -> Result<Params, String> {
        match config {
            None => Ok(Params::default()),
            Some(bytes) => serde_json::from_slice(bytes).map_err(|e| format!("extractor:cluster's config: {e}")),
        }
    }
}

/// A source file: its module, and the text that is embedded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct File {
    pub module: String,
    pub text: String,
}

/// The source files in a ustar archive, sorted by module.
pub fn files(archive: &[u8]) -> Result<Vec<File>, String> {
    let mut out = BTreeMap::new();
    let mut a = tar::Archive::new(archive);
    for entry in a.entries().map_err(|e| format!("reading the archive: {e}"))? {
        let mut entry = entry.map_err(|e| format!("reading the archive: {e}"))?;
        if !entry.header().entry_type().is_file() {
            continue;
        }
        let path = entry.path().map_err(|e| e.to_string())?.to_string_lossy().replace('\\', "/");
        let Some(module) = module_of(&path).map(str::to_string) else { continue };
        let mut bytes = Vec::new();
        entry.read_to_end(&mut bytes).map_err(|e| format!("{path}: {e}"))?;
        let text = format!("{path}\n{}", String::from_utf8_lossy(&bytes));
        out.insert(module.clone(), File { module, text });
    }
    Ok(out.into_values().collect())
}

/// A cluster: indexes into the files, the medoid first.
#[derive(Clone, Debug, PartialEq)]
pub struct Cluster {
    pub medoid: usize,
    pub members: Vec<usize>,
    pub cohesion: f32,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Clustering {
    /// Kept mutual-kNN edges, `i < j`, with their similarity.
    pub edges: Vec<(usize, usize, f32)>,
    pub clusters: Vec<Cluster>,
}

/// Clusters unit vectors, given in path order.
pub fn cluster(vectors: &[Vec<f32>], top_k: usize) -> Clustering {
    let n = vectors.len();
    let k = top_k.min(n.saturating_sub(1));
    let sim = |i: usize, j: usize| cosine(&vectors[i], &vectors[j]);
    let nearest: Vec<Vec<usize>> = if n >= HNSW_FROM {
        hnsw::top_k(vectors, k)
    } else {
        (0..n)
            .map(|i| {
                let mut others: Vec<(usize, f32)> = (0..n).filter(|&j| j != i).map(|j| (j, sim(i, j))).collect();
                others.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
                others.into_iter().take(k).map(|(j, _)| j).collect()
            })
            .collect()
    };
    let mutual: Vec<(usize, usize, f32)> = (0..n)
        .flat_map(|i| nearest[i].iter().filter(move |&&j| i < j).map(move |&j| (i, j)))
        .filter(|&(i, j)| nearest[j].contains(&i))
        .map(|(i, j)| (i, j, sim(i, j)))
        .collect();
    if mutual.is_empty() {
        return Clustering::default();
    }
    let mean = mutual.iter().map(|e| e.2).sum::<f32>() / mutual.len() as f32;
    let mut edges: Vec<(usize, usize, f32)> = mutual.into_iter().filter(|e| e.2 >= mean).collect();
    edges.sort_by(|a, b| (a.0, a.1).cmp(&(b.0, b.1)));

    let mut adjacent: Vec<Vec<(usize, f32)>> = vec![Vec::new(); n];
    for &(i, j, w) in &edges {
        adjacent[i].push((j, w));
        adjacent[j].push((i, w));
    }
    let mut label: Vec<usize> = (0..n).collect();
    for _ in 0..100 {
        let mut changed = false;
        for i in 0..n {
            let mut weight: BTreeMap<usize, f32> = BTreeMap::new();
            for &(j, w) in &adjacent[i] {
                *weight.entry(label[j]).or_default() += w;
            }
            let best = weight.iter().fold(None, |best: Option<(usize, f32)>, (&l, &w)| match best {
                Some((_, bw)) if bw >= w => best,
                _ => Some((l, w)),
            });
            if let Some((l, _)) = best {
                if l != label[i] {
                    label[i] = l;
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }

    let mut groups: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for (i, l) in label.iter().enumerate() {
        groups.entry(*l).or_default().push(i);
    }
    let mut clusters: Vec<Cluster> = groups
        .into_values()
        .filter(|m| m.len() >= 2)
        .map(|members| {
            let total = |i: usize| members.iter().filter(|&&j| j != i).map(|&j| sim(i, j)).sum::<f32>();
            let medoid = members.iter().copied().fold(members[0], |best, i| if total(i) > total(best) { i } else { best });
            let cohesion = total(medoid) / (members.len() - 1) as f32;
            let mut ordered = vec![medoid];
            ordered.extend(members.iter().copied().filter(|&i| i != medoid));
            Cluster { medoid, members: ordered, cohesion }
        })
        .collect();
    clusters.sort_by_key(|c| c.medoid);
    Clustering { edges, clusters }
}

/// A similarity as two decimals.
fn score(x: f32) -> String {
    format!("{:.2}", x.clamp(-1.0, 1.0))
}

/// The clustering as claim text, one claim per line, naming the files as
/// `names` does.
pub fn claims(files: &[File], names: &Names, c: &Clustering) -> String {
    let node = |i: usize| names.module(&files[i].module);
    let mut lines = Vec::new();
    for k in &c.clusters {
        let id = names.cluster(&files[k.medoid].module);
        lines.push(format!("{id} LIKELY IS Cluster"));
        lines.push(format!("{id} LIKELY HAS cohesion: {}", score(k.cohesion)));
        for &m in &k.members {
            lines.push(format!("{} LIKELY IN {id}", node(m)));
        }
    }
    for &(i, j, w) in &c.edges {
        lines.push(format!("{} LIKELY SIMILAR-TO {} @score:{}", node(i), node(j), score(w)));
    }
    lines.join("\n")
}

/// An embedder whose vectors are kept on disk under `dir`, each named by the
/// sha256 of the model's hash and the text, so a vector read back is the one
/// the model gives for that text. A file that cannot be read or written is
/// embedded again.
pub struct Cached<'a> {
    inner: &'a (dyn EmbedPort + Sync),
    dir: PathBuf,
    model: String,
    pub hits: AtomicUsize,
}

impl<'a> Cached<'a> {
    pub fn new(inner: &'a (dyn EmbedPort + Sync), dir: &Path, model_sha: &str) -> Cached<'a> {
        Cached { inner, dir: dir.to_path_buf(), model: model_sha.to_string(), hits: AtomicUsize::new(0) }
    }

    fn path(&self, text: &str) -> PathBuf {
        let mut h = Sha256::new();
        h.update(self.model.as_bytes());
        h.update([0]);
        h.update(text.as_bytes());
        let key = hex::encode(h.finalize());
        self.dir.join(&key[..2]).join(key)
    }
}

impl EmbedPort for Cached<'_> {
    fn model(&self) -> String {
        self.inner.model()
    }

    fn embed(&self, text: &str) -> Result<Vec<f32>, String> {
        let path = self.path(text);
        if let Ok(bytes) = std::fs::read(&path) {
            if !bytes.is_empty() && bytes.len() % 4 == 0 {
                self.hits.fetch_add(1, Ordering::Relaxed);
                return Ok(bytes.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect());
            }
        }
        let vector = self.inner.embed(text)?;
        let bytes: Vec<u8> = vector.iter().flat_map(|x| x.to_le_bytes()).collect();
        if let Some(dir) = path.parent() {
            let tmp = path.with_extension(format!("tmp{}-{:?}", std::process::id(), std::thread::current().id()));
            let _ = std::fs::create_dir_all(dir).and_then(|_| std::fs::write(&tmp, &bytes)).and_then(|_| std::fs::rename(&tmp, &path));
            let _ = std::fs::remove_file(&tmp);
        }
        Ok(vector)
    }
}

/// Runs over one revision: its content must be a ustar archive of the tree.
pub fn extract(input: &Revision, embedder: &(dyn EmbedPort + Sync), params: &Params) -> Result<String, String> {
    if input.content.get(257..262) != Some(b"ustar".as_slice()) {
        return Err(format!(
            "{}@{} is not a source tree: extractor:cluster reads a ustar archive (record one with :snapshot)",
            input.node, input.rev
        ));
    }
    let files = files(&input.content)?;
    let vectors = embed_all(embedder, &files)?;
    taggart_source_sdk::progress(format!("clustering {} files", files.len()));
    Ok(claims(&files, &Names::new(&input.node, Language::TypeScript), &cluster(&vectors, params.top_k)))
}

/// Embeds the files across the machine's cores, each file on one thread,
/// so every vector is the one a lone call would give.
fn embed_all(embedder: &(dyn EmbedPort + Sync), files: &[File]) -> Result<Vec<Vec<f32>>, String> {
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).min(files.len().max(1));
    let next = AtomicUsize::new(0);
    let embedded = AtomicUsize::new(0);
    let finished = std::sync::atomic::AtomicBool::new(false);
    let done = std::thread::scope(|s| {
        s.spawn(|| {
            let mut reported = std::time::Instant::now();
            while !finished.load(Ordering::Relaxed) {
                std::thread::sleep(std::time::Duration::from_millis(200));
                if reported.elapsed() >= std::time::Duration::from_secs(5) {
                    reported = std::time::Instant::now();
                    taggart_source_sdk::progress(format!("embedded {} of {} files", embedded.load(Ordering::Relaxed), files.len()));
                }
            }
        });
        let workers: Vec<_> = (0..threads)
            .map(|_| {
                s.spawn(|| {
                    let mut out = Vec::new();
                    loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        let Some(f) = files.get(i) else { return Ok(out) };
                        out.push((i, embedder.embed(&f.text)?));
                        embedded.fetch_add(1, Ordering::Relaxed);
                    }
                })
            })
            .collect();
        let done = workers
            .into_iter()
            .map(|w| w.join().map_err(|_| "an embedding thread panicked".to_string())?)
            .collect::<Result<Vec<Vec<(usize, Vec<f32>)>>, String>>();
        finished.store(true, Ordering::Relaxed);
        done
    })?;
    let mut vectors: Vec<(usize, Vec<f32>)> = done.into_iter().flatten().collect();
    vectors.sort_by_key(|(i, _)| *i);
    Ok(vectors.into_iter().map(|(_, v)| v).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unit(v: &[f32]) -> Vec<f32> {
        let n = v.iter().map(|x| x * x).sum::<f32>().sqrt();
        v.iter().map(|x| x / n).collect()
    }

    #[test]
    fn two_groups_make_two_clusters_named_by_medoid() {
        let vectors = vec![
            unit(&[1.0, 0.1, 0.0]),
            unit(&[1.0, 0.0, 0.1]),
            unit(&[1.0, 0.05, 0.05]),
            unit(&[0.0, 1.0, 0.1]),
            unit(&[0.1, 1.0, 0.0]),
        ];
        let c = cluster(&vectors, 10);
        let members: Vec<Vec<usize>> = c.clusters.iter().map(|k| k.members.clone()).collect();
        assert_eq!(members, vec![vec![2, 0, 1], vec![3, 4]]);
        assert!(c.clusters.iter().all(|k| k.cohesion > 0.9));
        assert!(c.edges.iter().all(|&(i, j, _)| (i < 3) == (j < 3)), "{:?}", c.edges);
    }

    #[test]
    fn it_is_deterministic_and_skips_singletons() {
        let vectors = vec![unit(&[1.0, 0.0]), unit(&[0.99, 0.1]), unit(&[0.0, 1.0])];
        let a = cluster(&vectors, 1);
        assert_eq!(a, cluster(&vectors, 1));
        assert_eq!(a.clusters.len(), 1);
        assert_eq!(a.clusters[0].members.len(), 2);
        assert!(cluster(&[unit(&[1.0, 0.0])], 10).clusters.is_empty());
        assert_eq!(cluster(&[], 10), Clustering::default());
    }

    #[test]
    fn a_large_tree_clusters_the_same_way_every_time() {
        let mut x = 3u64;
        let vectors: Vec<Vec<f32>> = (0..HNSW_FROM)
            .map(|i| {
                let mut v: Vec<f32> = (0..8)
                    .map(|_| {
                        x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                        (x >> 40) as f32 / (1u64 << 24) as f32 * 0.2
                    })
                    .collect();
                v[i % 4] += 1.0;
                unit(&v)
            })
            .collect();
        let a = cluster(&vectors, 10);
        assert_eq!(a, cluster(&vectors, 10));
        assert!(!a.clusters.is_empty());
        let group = |i: usize| i % 4;
        assert!(a.edges.iter().all(|&(i, j, _)| group(i) == group(j)), "an edge joins two groups");
    }

    #[test]
    fn claims_use_extractor_lsp_module_ids() {
        let files = vec![
            File { module: "src/a b.ts".into(), text: String::new() },
            File { module: "src/c.rs".into(), text: String::new() },
        ];
        let c = Clustering {
            edges: vec![(0, 1, 0.876)],
            clusters: vec![Cluster { medoid: 1, members: vec![1, 0], cohesion: 0.876 }],
        };
        assert_eq!(
            claims(&files, &Names::new("app:shop", Language::TypeScript), &c),
            "cluster:app:shop/src/c.rs LIKELY IS Cluster\n\
             cluster:app:shop/src/c.rs LIKELY HAS cohesion: 0.88\n\
             mod:app:shop/src/c.rs LIKELY IN cluster:app:shop/src/c.rs\n\
             mod:app:shop/src/a_b.ts LIKELY IN cluster:app:shop/src/c.rs\n\
             mod:app:shop/src/a_b.ts LIKELY SIMILAR-TO mod:app:shop/src/c.rs @score:0.88"
        );
    }

    /// Counts its calls; a text's vector is its length and first byte.
    #[derive(Default)]
    struct Counting(AtomicUsize);

    impl EmbedPort for Counting {
        fn model(&self) -> String {
            "counting".into()
        }

        fn embed(&self, text: &str) -> Result<Vec<f32>, String> {
            self.0.fetch_add(1, Ordering::Relaxed);
            Ok(unit(&[text.len() as f32, text.bytes().next().unwrap_or(0) as f32, 0.5]))
        }
    }

    #[test]
    fn cached_vectors_are_the_model_s_and_keyed_by_model_and_text() {
        let dir = std::env::temp_dir().join(format!("taggart-cluster-cache-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let inner = Counting::default();
        let cached = Cached::new(&inner, &dir, "model-a");
        let first = cached.embed("export const tax = 0.2").unwrap();
        assert_eq!(cached.embed("export const tax = 0.2").unwrap(), first, "read back bit for bit");
        assert_eq!((inner.0.load(Ordering::Relaxed), cached.hits.load(Ordering::Relaxed)), (1, 1));
        cached.embed("export const rate = 0.2").unwrap();
        assert_eq!(inner.0.load(Ordering::Relaxed), 2, "another text is embedded");
        Cached::new(&inner, &dir, "model-b").embed("export const tax = 0.2").unwrap();
        assert_eq!(inner.0.load(Ordering::Relaxed), 3, "another model starts cold");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn config_sets_top_k() {
        assert_eq!(Params::parse(None).unwrap().top_k, 10);
        assert_eq!(Params::parse(Some(br#"{"top_k": 3}"#)).unwrap().top_k, 3);
        assert!(Params::parse(Some(br#"{"k": 3}"#)).is_err());
    }
}
