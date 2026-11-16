//! Which stores there are, who may use them, and what dialects they have:
//! a JSON file locally, DynamoDB when hosted.

use std::path::PathBuf;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::api::{Dialect, Job, Member, Store, StoreStatus, Task};

pub trait Registry: Send + Sync {
    fn store(&self, id: &str) -> Result<Option<Store>, String>;
    fn stores(&self) -> Result<Vec<Store>, String>;
    /// Adds `store`; false if one with its id exists.
    fn create_store(&self, store: &Store) -> Result<bool, String>;
    fn set_status(&self, id: &str, status: StoreStatus) -> Result<(), String>;

    fn members(&self, store: &str) -> Result<Vec<Member>, String>;
    fn memberships(&self, principal: &str) -> Result<Vec<Member>, String>;
    fn put_member(&self, member: &Member) -> Result<(), String>;
    /// Removes a member; false if there was none.
    fn delete_member(&self, store: &str, principal: &str) -> Result<bool, String>;

    fn put_dialect(&self, dialect: &Dialect) -> Result<(), String>;
    fn dialects(&self, store: &str) -> Result<Vec<Dialect>, String>;

    /// Ingest jobs and their tasks, which the hub alone changes, under its
    /// ingest lock.
    fn put_job(&self, job: &Job) -> Result<(), String>;
    fn jobs(&self, store: &str) -> Result<Vec<Job>, String>;
    fn put_tasks(&self, tasks: &[Task]) -> Result<(), String>;
    fn tasks(&self, store: &str, job: &str) -> Result<Vec<Task>, String>;

    fn job(&self, store: &str, id: &str) -> Result<Option<Job>, String> {
        Ok(self.jobs(store)?.into_iter().find(|j| j.id == id))
    }

    fn member(&self, store: &str, principal: &str) -> Result<Option<Member>, String> {
        Ok(self.members(store)?.into_iter().find(|m| m.principal == principal))
    }
}

/// The registry a URL names: `file:PATH`, or `dynamodb` (with the `aws`
/// feature) for the tables `TAGGART_STORES_TABLE`, `TAGGART_MEMBERS_TABLE`
/// and `TAGGART_DIALECTS_TABLE`.
pub fn open(url: &str, runtime: &tokio::runtime::Handle) -> Result<Box<dyn Registry>, String> {
    if let Some(path) = url.strip_prefix("file:") {
        return Ok(Box::new(FileRegistry::open(PathBuf::from(path))?));
    }
    if url == "dynamodb" {
        #[cfg(feature = "aws")]
        return Ok(Box::new(dynamo::DynamoRegistry::from_env(runtime.clone())?));
        #[cfg(not(feature = "aws"))]
        {
            let _ = runtime;
            return Err("the dynamodb registry needs taggart-hub built with the `aws` feature".into());
        }
    }
    Err(format!("unknown registry {url}: file:PATH or dynamodb"))
}

#[derive(Default, Serialize, Deserialize)]
struct Contents {
    #[serde(default)]
    stores: Vec<Store>,
    #[serde(default)]
    members: Vec<Member>,
    #[serde(default)]
    dialects: Vec<Dialect>,
    #[serde(default)]
    jobs: Vec<Job>,
    #[serde(default)]
    tasks: Vec<Task>,
}

/// The registry in one JSON file, rewritten whole on each change.
pub struct FileRegistry {
    path: PathBuf,
    contents: Mutex<Contents>,
}

impl FileRegistry {
    pub fn open(path: PathBuf) -> Result<FileRegistry, String> {
        let contents = match std::fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Contents::default(),
            Err(e) => return Err(format!("{}: {e}", path.display())),
        };
        Ok(FileRegistry { path, contents: Mutex::new(contents) })
    }

    fn change<T>(&self, f: impl FnOnce(&mut Contents) -> T) -> Result<T, String> {
        let mut contents = self.contents.lock().expect("the registry's lock");
        let out = f(&mut contents);
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        let text = serde_json::to_string_pretty(&*contents).expect("the registry serializes");
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, text).and_then(|_| std::fs::rename(&tmp, &self.path)).map_err(|e| format!("{}: {e}", self.path.display()))?;
        Ok(out)
    }

    fn read<T>(&self, f: impl FnOnce(&Contents) -> T) -> T {
        f(&self.contents.lock().expect("the registry's lock"))
    }
}

impl Registry for FileRegistry {
    fn store(&self, id: &str) -> Result<Option<Store>, String> {
        Ok(self.read(|c| c.stores.iter().find(|s| s.id == id).cloned()))
    }

    fn stores(&self) -> Result<Vec<Store>, String> {
        Ok(self.read(|c| c.stores.clone()))
    }

    fn create_store(&self, store: &Store) -> Result<bool, String> {
        if self.store(&store.id)?.is_some() {
            return Ok(false);
        }
        self.change(|c| c.stores.push(store.clone()))?;
        Ok(true)
    }

    fn set_status(&self, id: &str, status: StoreStatus) -> Result<(), String> {
        self.change(|c| {
            if let Some(s) = c.stores.iter_mut().find(|s| s.id == id) {
                s.status = status;
            }
        })
    }

    fn members(&self, store: &str) -> Result<Vec<Member>, String> {
        Ok(self.read(|c| c.members.iter().filter(|m| m.store == store).cloned().collect()))
    }

    fn memberships(&self, principal: &str) -> Result<Vec<Member>, String> {
        Ok(self.read(|c| c.members.iter().filter(|m| m.principal == principal).cloned().collect()))
    }

    fn put_member(&self, member: &Member) -> Result<(), String> {
        self.change(|c| {
            c.members.retain(|m| !(m.store == member.store && m.principal == member.principal));
            c.members.push(member.clone());
        })
    }

    fn delete_member(&self, store: &str, principal: &str) -> Result<bool, String> {
        self.change(|c| {
            let before = c.members.len();
            c.members.retain(|m| !(m.store == store && m.principal == principal));
            c.members.len() < before
        })
    }

    fn put_dialect(&self, dialect: &Dialect) -> Result<(), String> {
        self.change(|c| c.dialects.push(dialect.clone()))
    }

    fn dialects(&self, store: &str) -> Result<Vec<Dialect>, String> {
        Ok(self.read(|c| c.dialects.iter().filter(|d| d.store == store).cloned().collect()))
    }

    fn put_job(&self, job: &Job) -> Result<(), String> {
        self.change(|c| match c.jobs.iter_mut().find(|j| j.store == job.store && j.id == job.id) {
            Some(j) => *j = job.clone(),
            None => c.jobs.push(job.clone()),
        })
    }

    fn jobs(&self, store: &str) -> Result<Vec<Job>, String> {
        Ok(self.read(|c| c.jobs.iter().filter(|j| j.store == store).cloned().collect()))
    }

    fn put_tasks(&self, tasks: &[Task]) -> Result<(), String> {
        self.change(|c| {
            for task in tasks {
                match c.tasks.iter_mut().find(|t| t.store == task.store && t.job == task.job && t.id == task.id) {
                    Some(t) => *t = task.clone(),
                    None => c.tasks.push(task.clone()),
                }
            }
        })
    }

    fn tasks(&self, store: &str, job: &str) -> Result<Vec<Task>, String> {
        Ok(self.read(|c| c.tasks.iter().filter(|t| t.store == store && t.job == job).cloned().collect()))
    }
}

#[cfg(feature = "aws")]
mod dynamo {
    //! Three tables: stores keyed by `id`; members keyed by `store` and
    //! `principal`, with the GSI `by-principal` on `principal`; dialects
    //! keyed by `store` and `key` (`<at>#<sha>`). A fourth, optional, for
    //! ingest: keyed by `store` and `key`, `job#<id>` for a job and
    //! `task#<job>#<id>` for its tasks. Each item holds the record's JSON
    //! in `doc`, beside its keys.

    use aws_sdk_dynamodb::types::AttributeValue;
    use aws_sdk_dynamodb::Client;
    use serde::de::DeserializeOwned;
    use serde::Serialize;
    use std::collections::HashMap;

    use super::Registry;
    use crate::api::{Dialect, Job, Member, Store, StoreStatus, Task};

    pub struct DynamoRegistry {
        client: Client,
        runtime: tokio::runtime::Handle,
        stores: String,
        members: String,
        dialects: String,
        ingest: Option<String>,
    }

    fn table(name: &str) -> Result<String, String> {
        std::env::var(name).ok().filter(|v| !v.is_empty()).ok_or_else(|| format!("{name} is required for the dynamodb registry"))
    }

    fn s(v: &str) -> AttributeValue {
        AttributeValue::S(v.to_string())
    }

    fn doc<T: Serialize>(v: &T) -> AttributeValue {
        s(&serde_json::to_string(v).expect("a record serializes"))
    }

    fn parse<T: DeserializeOwned>(item: &HashMap<String, AttributeValue>) -> Result<T, String> {
        let text = item.get("doc").and_then(|d| d.as_s().ok()).ok_or("an item without its doc")?;
        serde_json::from_str(text).map_err(|e| format!("a registry item: {e}"))
    }

    fn fail(e: impl std::fmt::Display) -> String {
        format!("dynamodb: {e}")
    }

    impl DynamoRegistry {
        pub fn from_env(runtime: tokio::runtime::Handle) -> Result<DynamoRegistry, String> {
            let config = runtime.block_on(aws_config::load_from_env());
            Ok(DynamoRegistry {
                client: Client::new(&config),
                runtime,
                stores: table("TAGGART_STORES_TABLE")?,
                members: table("TAGGART_MEMBERS_TABLE")?,
                dialects: table("TAGGART_DIALECTS_TABLE")?,
                ingest: table("TAGGART_INGEST_TABLE").ok(),
            })
        }

        fn ingest(&self) -> Result<&str, String> {
            self.ingest.as_deref().ok_or_else(|| "TAGGART_INGEST_TABLE is required for ingest".to_string())
        }

        fn query<T: DeserializeOwned>(&self, table: &str, index: Option<&str>, key: &str, value: &str) -> Result<Vec<T>, String> {
            self.query_prefix(table, index, key, value, None)
        }

        /// The items whose partition `key` is `value`, and whose sort key
        /// `key` starts with `prefix` when one is given.
        fn query_prefix<T: DeserializeOwned>(&self, table: &str, index: Option<&str>, key: &str, value: &str, prefix: Option<&str>) -> Result<Vec<T>, String> {
            let mut out = Vec::new();
            let mut start = None;
            loop {
                let mut q = self
                    .client
                    .query()
                    .table_name(table)
                    .expression_attribute_names("#k", key)
                    .expression_attribute_values(":v", s(value))
                    .set_exclusive_start_key(start)
                    .consistent_read(index.is_none());
                q = match prefix {
                    Some(p) => q
                        .key_condition_expression("#k = :v AND begins_with(#s, :p)")
                        .expression_attribute_names("#s", "key")
                        .expression_attribute_values(":p", s(p)),
                    None => q.key_condition_expression("#k = :v"),
                };
                if let Some(i) = index {
                    q = q.index_name(i);
                }
                let page = self.runtime.block_on(q.send()).map_err(fail)?;
                for item in page.items() {
                    out.push(parse(item)?);
                }
                start = page.last_evaluated_key().cloned();
                if start.is_none() {
                    return Ok(out);
                }
            }
        }
    }

    impl Registry for DynamoRegistry {
        fn store(&self, id: &str) -> Result<Option<Store>, String> {
            let got = self.runtime.block_on(self.client.get_item().table_name(&self.stores).key("id", s(id)).consistent_read(true).send()).map_err(fail)?;
            got.item().map(parse).transpose()
        }

        fn stores(&self) -> Result<Vec<Store>, String> {
            let mut out = Vec::new();
            let mut start = None;
            loop {
                let page = self.runtime.block_on(self.client.scan().table_name(&self.stores).set_exclusive_start_key(start).send()).map_err(fail)?;
                for item in page.items() {
                    out.push(parse(item)?);
                }
                start = page.last_evaluated_key().cloned();
                if start.is_none() {
                    return Ok(out);
                }
            }
        }

        fn create_store(&self, store: &Store) -> Result<bool, String> {
            let put = self
                .client
                .put_item()
                .table_name(&self.stores)
                .item("id", s(&store.id))
                .item("doc", doc(store))
                .condition_expression("attribute_not_exists(id)")
                .send();
            match self.runtime.block_on(put) {
                Ok(_) => Ok(true),
                Err(e) if e.as_service_error().is_some_and(|e| e.is_conditional_check_failed_exception()) => Ok(false),
                Err(e) => Err(fail(e)),
            }
        }

        fn set_status(&self, id: &str, status: StoreStatus) -> Result<(), String> {
            let Some(mut store) = self.store(id)? else { return Ok(()) };
            store.status = status;
            let put = self.client.put_item().table_name(&self.stores).item("id", s(id)).item("doc", doc(&store)).send();
            self.runtime.block_on(put).map(|_| ()).map_err(fail)
        }

        fn members(&self, store: &str) -> Result<Vec<Member>, String> {
            self.query(&self.members, None, "store", store)
        }

        fn memberships(&self, principal: &str) -> Result<Vec<Member>, String> {
            self.query(&self.members, Some("by-principal"), "principal", principal)
        }

        fn put_member(&self, member: &Member) -> Result<(), String> {
            let put = self
                .client
                .put_item()
                .table_name(&self.members)
                .item("store", s(&member.store))
                .item("principal", s(&member.principal))
                .item("doc", doc(member))
                .send();
            self.runtime.block_on(put).map(|_| ()).map_err(fail)
        }

        fn delete_member(&self, store: &str, principal: &str) -> Result<bool, String> {
            let delete = self
                .client
                .delete_item()
                .table_name(&self.members)
                .key("store", s(store))
                .key("principal", s(principal))
                .return_values(aws_sdk_dynamodb::types::ReturnValue::AllOld)
                .send();
            let out = self.runtime.block_on(delete).map_err(fail)?;
            Ok(out.attributes().is_some_and(|a| !a.is_empty()))
        }

        fn put_dialect(&self, dialect: &Dialect) -> Result<(), String> {
            let put = self
                .client
                .put_item()
                .table_name(&self.dialects)
                .item("store", s(&dialect.store))
                .item("key", s(&format!("{:012}#{}", dialect.at, dialect.sha)))
                .item("doc", doc(dialect))
                .send();
            self.runtime.block_on(put).map(|_| ()).map_err(fail)
        }

        fn dialects(&self, store: &str) -> Result<Vec<Dialect>, String> {
            self.query(&self.dialects, None, "store", store)
        }

        fn put_job(&self, job: &Job) -> Result<(), String> {
            let put = self.client.put_item().table_name(self.ingest()?).item("store", s(&job.store)).item("key", s(&format!("job#{}", job.id))).item("doc", doc(job)).send();
            self.runtime.block_on(put).map(|_| ()).map_err(fail)
        }

        fn jobs(&self, store: &str) -> Result<Vec<Job>, String> {
            self.query_prefix(self.ingest()?, None, "store", store, Some("job#"))
        }

        fn put_tasks(&self, tasks: &[Task]) -> Result<(), String> {
            let table = self.ingest()?;
            for t in tasks {
                let put = self.client.put_item().table_name(table).item("store", s(&t.store)).item("key", s(&format!("task#{}#{}", t.job, t.id))).item("doc", doc(t)).send();
                self.runtime.block_on(put).map_err(fail)?;
            }
            Ok(())
        }

        fn tasks(&self, store: &str, job: &str) -> Result<Vec<Task>, String> {
            self.query_prefix(self.ingest()?, None, "store", store, Some(&format!("task#{job}#")))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::Tier;

    fn store(id: &str) -> Store {
        Store { id: id.into(), name: id.into(), description: String::new(), status: StoreStatus::Creating, created_by: "person:a".into(), created_at: 1 }
    }

    #[test]
    fn the_file_registry_keeps_what_it_is_told() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("r/registry.json");
        let r = FileRegistry::open(path.clone()).unwrap();
        assert!(r.create_store(&store("a")).unwrap());
        assert!(!r.create_store(&store("a")).unwrap(), "an id is taken once");
        r.set_status("a", StoreStatus::Active).unwrap();
        let m = Member {
            store: "a".into(),
            principal: "person:b".into(),
            tier: Tier::Write,
            store_admin: false,
            added_by: "person:a".into(),
            added_at: 2,
            email: None,
            pending: false,
            owns: Vec::new(),
            api_key: None,
        };
        r.put_member(&m).unwrap();
        r.put_member(&Member { tier: Tier::Govern, ..m.clone() }).unwrap();

        let again = FileRegistry::open(path).unwrap();
        assert_eq!(again.store("a").unwrap().unwrap().status, StoreStatus::Active);
        assert_eq!(again.members("a").unwrap().len(), 1, "a member is put once");
        assert_eq!(again.memberships("person:b").unwrap()[0].tier, Tier::Govern);
        assert!(again.delete_member("a", "person:b").unwrap());
        assert!(!again.delete_member("a", "person:b").unwrap());
    }
}
