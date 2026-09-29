//! The vector index. `index_models` names the engine that serves each model
//! version; today that is sqlite-vec's `vec0`, one virtual table per model
//! since vec0 fixes the width. Vectors whose width differs from their
//! model's go to `index_scan` and are compared in Rust, as the memory
//! backend compares everything.

use std::rc::Rc;

use rusqlite::{params, OptionalExtension};
use taggart_ports::{cosine, IndexPort};

use crate::{ok, Db};

/// A vector engine: where a model's vectors live and how they are searched.
trait VectorEngine {
    fn create(&self, db: &Db, model: i64, dims: usize);
    fn put(&self, db: &Db, model: i64, row: i64, vector: &[f32]);
    fn delete(&self, db: &Db, model: i64, row: i64);
    /// The `k` nearest rows, with cosine similarity, most similar first.
    fn search(&self, db: &Db, model: i64, vector: &[f32], k: usize) -> Vec<(i64, f32)>;
}

/// sqlite-vec's exact search, by cosine distance.
struct Vec0;

const VEC0: &str = "vec0";

fn table(model: i64) -> String {
    format!("index_vec_{model}")
}

fn bytes(vector: &[f32]) -> Vec<u8> {
    vector.iter().flat_map(|x| x.to_le_bytes()).collect()
}

fn floats(bytes: &[u8]) -> Vec<f32> {
    bytes.as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes(*c)).collect()
}

impl VectorEngine for Vec0 {
    fn create(&self, db: &Db, model: i64, dims: usize) {
        ok(db.conn.execute_batch(&format!(
            "CREATE VIRTUAL TABLE {} USING vec0(embedding float[{dims}] distance_metric=cosine)",
            table(model)
        )));
    }

    fn put(&self, db: &Db, model: i64, row: i64, vector: &[f32]) {
        self.delete(db, model, row);
        ok(db
            .conn
            .prepare_cached(&format!("INSERT INTO {} (rowid, embedding) VALUES (?1, ?2)", table(model)))
            .and_then(|mut s| s.execute(params![row, bytes(vector)])));
    }

    fn delete(&self, db: &Db, model: i64, row: i64) {
        ok(db
            .conn
            .prepare_cached(&format!("DELETE FROM {} WHERE rowid = ?1", table(model)))
            .and_then(|mut s| s.execute([row])));
    }

    fn search(&self, db: &Db, model: i64, vector: &[f32], k: usize) -> Vec<(i64, f32)> {
        let mut s = ok(db.conn.prepare_cached(&format!(
            "SELECT rowid, distance FROM {} WHERE embedding MATCH ?1 AND k = ?2 ORDER BY distance",
            table(model)
        )));
        let rows: Vec<(i64, f64)> =
            ok(s.query_map(params![bytes(vector), k as i64], |r| Ok((r.get(0)?, r.get(1)?))).and_then(|rows| rows.collect()));
        rows.into_iter().map(|(row, d)| (row, if d.is_nan() { 0.0 } else { (1.0 - d) as f32 })).collect()
    }
}

fn engine(name: &str) -> &'static dyn VectorEngine {
    match name {
        VEC0 => &Vec0,
        other => panic!("sqlite: no vector engine {other}"),
    }
}

pub struct SqliteIndex {
    db: Rc<Db>,
}

struct Model {
    id: i64,
    dims: usize,
    engine: &'static dyn VectorEngine,
}

impl SqliteIndex {
    pub(crate) fn new(db: Rc<Db>) -> SqliteIndex {
        SqliteIndex { db }
    }

    fn model(&self, model: &str) -> Option<Model> {
        let row: Option<(i64, i64, String)> = ok(self
            .db
            .conn
            .prepare_cached("SELECT id, dims, engine FROM index_models WHERE model = ?1")
            .and_then(|mut s| s.query_row([model], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional()));
        row.map(|(id, dims, name)| Model { id, dims: dims as usize, engine: engine(&name) })
    }

    fn row(&self, model: i64, key: &str) -> Option<i64> {
        ok(self
            .db
            .conn
            .prepare_cached("SELECT row FROM index_keys WHERE model = ?1 AND key = ?2")
            .and_then(|mut s| s.query_row(params![model, key], |r| r.get(0)).optional()))
    }

    fn unscan(&self, model: i64, key: &str) {
        ok(self
            .db
            .conn
            .prepare_cached("DELETE FROM index_scan WHERE model = ?1 AND key = ?2")
            .and_then(|mut s| s.execute(params![model, key])));
    }

    fn unkey(&self, m: &Model, key: &str) {
        if let Some(row) = self.row(m.id, key) {
            m.engine.delete(&self.db, m.id, row);
            ok(self
                .db
                .conn
                .prepare_cached("DELETE FROM index_keys WHERE model = ?1 AND key = ?2")
                .and_then(|mut s| s.execute(params![m.id, key])));
        }
    }
}

impl IndexPort for SqliteIndex {
    fn upsert(&mut self, model: &str, key: &str, vector: Vec<f32>) {
        let m = match self.model(model) {
            Some(m) => m,
            None => {
                ok(self
                    .db
                    .conn
                    .prepare_cached("INSERT INTO index_models (model, dims, engine) VALUES (?1, ?2, ?3)")
                    .and_then(|mut s| s.execute(params![model, vector.len() as i64, VEC0])));
                let id = self.db.conn.last_insert_rowid();
                Vec0.create(&self.db, id, vector.len());
                Model { id, dims: vector.len(), engine: &Vec0 }
            }
        };
        if vector.len() != m.dims {
            self.unkey(&m, key);
            ok(self
                .db
                .conn
                .prepare_cached("INSERT OR REPLACE INTO index_scan (model, key, vector) VALUES (?1, ?2, ?3)")
                .and_then(|mut s| s.execute(params![m.id, key, bytes(&vector)])));
            return;
        }
        self.unscan(m.id, key);
        let row = match self.row(m.id, key) {
            Some(row) => row,
            None => {
                let row: i64 = ok(self.db.conn.query_row(
                    "SELECT coalesce(max(row), 0) + 1 FROM index_keys WHERE model = ?1",
                    [m.id],
                    |r| r.get(0),
                ));
                ok(self
                    .db
                    .conn
                    .prepare_cached("INSERT INTO index_keys (model, key, row) VALUES (?1, ?2, ?3)")
                    .and_then(|mut s| s.execute(params![m.id, key, row])));
                row
            }
        };
        m.engine.put(&self.db, m.id, row, &vector);
    }

    fn remove(&mut self, model: &str, key: &str) {
        if let Some(m) = self.model(model) {
            self.unkey(&m, key);
            self.unscan(m.id, key);
        }
    }

    fn nearest(&self, model: &str, vector: &[f32], k: usize) -> Vec<(String, f32)> {
        let Some(m) = self.model(model) else { return Vec::new() };
        let mut scored: Vec<(String, f32)> = if vector.len() == m.dims {
            let mut key = ok(self.db.conn.prepare_cached("SELECT key FROM index_keys WHERE model = ?1 AND row = ?2"));
            m.engine
                .search(&self.db, m.id, vector, k)
                .into_iter()
                .map(|(row, score)| (ok(key.query_row(params![m.id, row], |r| r.get(0))), score))
                .collect()
        } else {
            let mut s = ok(self.db.conn.prepare_cached("SELECT key, vector FROM index_scan WHERE model = ?1"));
            let rows: Vec<(String, Vec<u8>)> =
                ok(s.query_map([m.id], |r| Ok((r.get(0)?, r.get(1)?))).and_then(|rows| rows.collect()));
            rows.into_iter()
                .map(|(key, b)| (key, floats(&b)))
                .filter(|(_, v)| v.len() == vector.len())
                .map(|(key, v)| (key, cosine(&v, vector)))
                .collect()
        };
        scored.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        scored.truncate(k);
        scored
    }
}

#[cfg(test)]
mod tests {
    use taggart_ports::{Backend, IndexPort};

    use crate::Sqlite;

    #[test]
    fn vec0_and_the_scan_fallback_rank_alike() {
        let mut s = Sqlite::open();
        let vectors: Vec<(String, Vec<f32>)> = (0..40)
            .map(|i| {
                let t = i as f32 * 0.15;
                (format!("k{i:02}"), vec![t.cos(), t.sin(), (t * 0.5).cos()])
            })
            .collect();
        s.index.upsert("wide", "seed", vec![0.0; 4]);
        for (k, v) in &vectors {
            s.index.upsert("m", k, v.clone());
            s.index.upsert("wide", k, v.clone());
        }
        let q = [0.9f32, 0.3, 0.8];
        let vec0 = s.index.nearest("m", &q, 5);
        let scan = s.index.nearest("wide", &q, 5);
        assert_eq!(
            vec0.iter().map(|(k, _)| k.clone()).collect::<Vec<_>>(),
            scan.iter().map(|(k, _)| k.clone()).collect::<Vec<_>>(),
            "vec0 and the scan agree on the ranking"
        );
        for ((_, a), (_, b)) in vec0.iter().zip(&scan) {
            assert!((a - b).abs() < 1e-5, "and on the scores: {a} {b}");
        }
    }

    #[test]
    fn a_vector_of_another_width_is_scanned_and_can_move_back() {
        let mut s = Sqlite::open();
        s.index.upsert("m", "a", vec![1.0, 0.0]);
        s.index.upsert("m", "b", vec![1.0, 0.0, 0.0]);
        assert_eq!(s.index.nearest("m", &[1.0, 0.0, 0.0], 5), vec![("b".to_string(), 1.0)], "the wider vector is found by a wide query");
        assert_eq!(s.index.nearest("m", &[1.0, 0.0], 5).len(), 1);
        s.index.upsert("m", "b", vec![0.0, 1.0]);
        assert!(s.index.nearest("m", &[1.0, 0.0, 0.0], 5).is_empty(), "b moved back to the model's width");
        assert_eq!(s.index.nearest("m", &[1.0, 0.0], 5).len(), 2);
        s.index.remove("m", "b");
        assert_eq!(s.index.nearest("m", &[0.0, 1.0], 5)[0].0, "a");
    }
}
