//! Approximate top-k by cosine similarity over unit vectors: a hierarchical
//! navigable small-world graph (Malkov and Yashunin), built so the same
//! vectors always give the same graph and the same neighbours. Each vector's
//! layer comes from a fixed seed and its index, vectors are inserted in
//! index order on one thread, and equal distances are broken by index.

use std::cmp::{Ordering, Reverse};
use std::collections::{BinaryHeap, HashSet};

/// Links per vector above layer 0; layer 0 keeps twice as many.
const M: usize = 16;
const EF_CONSTRUCTION: usize = 200;
/// The fewest candidates a query keeps at layer 0.
const EF_SEARCH: usize = 128;
const SEED: u64 = 0x7461_6767_6172_7431;

/// A vector by its distance from the query, nearest first, then by index.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Near {
    d: f32,
    i: usize,
}

impl Eq for Near {}

impl Ord for Near {
    fn cmp(&self, o: &Near) -> Ordering {
        self.d.total_cmp(&o.d).then(self.i.cmp(&o.i))
    }
}

impl PartialOrd for Near {
    fn partial_cmp(&self, o: &Near) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}

fn distance(a: &[f32], b: &[f32]) -> f32 {
    1.0 - a.iter().zip(b).map(|(x, y)| x * y).sum::<f32>()
}

fn splitmix(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

/// The top layer of vector `i`: geometric, so each layer up holds about one
/// in `M` of the one below.
fn level(i: usize) -> usize {
    let u = ((splitmix(SEED ^ i as u64) >> 11) as f64 + 1.0) / (1u64 << 53) as f64;
    (-u.ln() / (M as f64).ln()).floor() as usize
}

struct Graph<'a> {
    vectors: &'a [Vec<f32>],
    /// By vector, then layer: its neighbours.
    links: Vec<Vec<Vec<usize>>>,
    entry: usize,
    top: usize,
}

impl Graph<'_> {
    fn build(vectors: &[Vec<f32>]) -> Graph<'_> {
        let mut g = Graph { vectors, links: Vec::with_capacity(vectors.len()), entry: 0, top: 0 };
        for i in 0..vectors.len() {
            g.insert(i);
        }
        g
    }

    fn near(&self, q: &[f32], i: usize) -> Near {
        Near { d: distance(q, &self.vectors[i]), i }
    }

    /// The `ef` vectors nearest `q` on one layer, reached from `entry`, nearest first.
    fn search_layer(&self, q: &[f32], entry: &[Near], ef: usize, layer: usize) -> Vec<Near> {
        let mut visited: HashSet<usize> = entry.iter().map(|n| n.i).collect();
        let mut candidates: BinaryHeap<Reverse<Near>> = entry.iter().copied().map(Reverse).collect();
        let mut found: BinaryHeap<Near> = entry.iter().copied().collect();
        while let Some(Reverse(c)) = candidates.pop() {
            if found.len() >= ef && found.peek().is_some_and(|w| c > *w) {
                break;
            }
            for &e in &self.links[c.i][layer] {
                if !visited.insert(e) {
                    continue;
                }
                let n = self.near(q, e);
                if found.len() < ef || found.peek().is_some_and(|w| n < *w) {
                    candidates.push(Reverse(n));
                    found.push(n);
                    if found.len() > ef {
                        found.pop();
                    }
                }
            }
        }
        let mut out = found.into_vec();
        out.sort();
        out
    }

    /// Up to `m` of `candidates` (nearest first): each kept only if it is
    /// nearer the query than any already kept, so links spread out, then
    /// the nearest of the rest until there are `m`.
    fn select(&self, candidates: &[Near], m: usize) -> Vec<usize> {
        let mut chosen: Vec<Near> = Vec::with_capacity(m);
        let mut pruned: Vec<Near> = Vec::new();
        for &c in candidates {
            if chosen.len() >= m {
                break;
            }
            let v = &self.vectors[c.i];
            if chosen.iter().all(|s| distance(v, &self.vectors[s.i]) > c.d) {
                chosen.push(c);
            } else {
                pruned.push(c);
            }
        }
        chosen.extend(pruned.into_iter().take(m.saturating_sub(chosen.len())));
        chosen.into_iter().map(|n| n.i).collect()
    }

    fn insert(&mut self, i: usize) {
        let top = level(i);
        self.links.push(vec![Vec::new(); top + 1]);
        if i == 0 {
            self.top = top;
            return;
        }
        let vectors = self.vectors;
        let q = &vectors[i];
        let mut nearest = vec![self.near(q, self.entry)];
        for layer in (top + 1..=self.top).rev() {
            nearest = self.search_layer(q, &nearest, 1, layer);
        }
        for layer in (0..=top.min(self.top)).rev() {
            let found = self.search_layer(q, &nearest, EF_CONSTRUCTION, layer);
            let max = if layer == 0 { 2 * M } else { M };
            let neighbours = self.select(&found, M);
            for &e in &neighbours {
                self.links[e][layer].push(i);
                if self.links[e][layer].len() > max {
                    let mut kept: Vec<Near> = self.links[e][layer].iter().map(|&j| self.near(&vectors[e], j)).collect();
                    kept.sort();
                    self.links[e][layer] = self.select(&kept, max);
                }
            }
            self.links[i][layer] = neighbours;
            nearest = found;
        }
        if top > self.top {
            self.top = top;
            self.entry = i;
        }
    }

    /// The `k` vectors nearest vector `i`, other than itself, nearest first.
    fn top_k(&self, i: usize, k: usize) -> Vec<usize> {
        let q = &self.vectors[i];
        let mut nearest = vec![self.near(q, self.entry)];
        for layer in (1..=self.top).rev() {
            nearest = self.search_layer(q, &nearest, 1, layer);
        }
        let found = self.search_layer(q, &nearest, EF_SEARCH.max(k + 1), 0);
        found.into_iter().filter(|n| n.i != i).take(k).map(|n| n.i).collect()
    }
}

/// Each vector's `k` nearest others, nearest first, as exact top-k orders
/// them, but approximately: most of the exact neighbours, found without
/// comparing every pair.
pub fn top_k(vectors: &[Vec<f32>], k: usize) -> Vec<Vec<usize>> {
    if vectors.is_empty() || k == 0 {
        return vec![Vec::new(); vectors.len()];
    }
    let g = Graph::build(vectors);
    (0..vectors.len()).map(|i| g.top_k(i, k)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn random_unit(n: usize, dim: usize, seed: u64) -> Vec<Vec<f32>> {
        let mut x = seed;
        (0..n)
            .map(|_| {
                let v: Vec<f32> = (0..dim)
                    .map(|_| {
                        x = splitmix(x);
                        (x >> 40) as f32 / (1u64 << 24) as f32 - 0.5
                    })
                    .collect();
                let norm = v.iter().map(|a| a * a).sum::<f32>().sqrt();
                v.into_iter().map(|a| a / norm).collect()
            })
            .collect()
    }

    fn exact(vectors: &[Vec<f32>], k: usize) -> Vec<Vec<usize>> {
        (0..vectors.len())
            .map(|i| {
                let mut others: Vec<Near> =
                    (0..vectors.len()).filter(|&j| j != i).map(|j| Near { d: distance(&vectors[i], &vectors[j]), i: j }).collect();
                others.sort();
                others.into_iter().take(k).map(|n| n.i).collect()
            })
            .collect()
    }

    #[test]
    fn it_recalls_most_of_exact_top_k() {
        let vectors = random_unit(2500, 32, 7);
        let (got, want) = (top_k(&vectors, 10), exact(&vectors, 10));
        let hits: usize = got.iter().zip(&want).map(|(g, w)| g.iter().filter(|i| w.contains(i)).count()).sum();
        let recall = hits as f64 / (vectors.len() * 10) as f64;
        assert!(recall >= 0.95, "recall {recall:.3}");
        assert!(got.iter().enumerate().all(|(i, g)| g.len() == 10 && !g.contains(&i)));
    }

    #[test]
    fn the_same_vectors_give_the_same_neighbours() {
        let vectors = random_unit(600, 16, 11);
        assert_eq!(top_k(&vectors, 5), top_k(&vectors, 5));
        assert_eq!(top_k(&[], 5), Vec::<Vec<usize>>::new());
        assert_eq!(top_k(&vectors[..1], 5), vec![Vec::<usize>::new()]);
    }
}
