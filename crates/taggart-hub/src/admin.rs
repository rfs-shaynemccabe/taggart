//! The admin API: stores, their members, the owners of their scopes, and
//! their dialects. Creating a store takes a platform admin; the rest take
//! a store admin of that store, or a platform admin. Every change writes
//! an audit line.

use std::path::PathBuf;
use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::Json;
use taggart_mcp::Daemon;
use taggart_wire::{ClaimInput, Class, Installed, Page, Reply, Request};

use crate::api::*;
use crate::auth::{normal_email, Identity};
use crate::config::HUB_PRINCIPAL;
use crate::{blocking, call, invites, now, Caller, Hub, HubError, HubResult, Need};

/// The stores `who` may use, with what it may do in each.
pub fn stores_for(hub: &Hub, who: &Identity) -> HubResult<Vec<(Store, Access)>> {
    let mut out = Vec::new();
    if hub.is_platform_admin(who) {
        for s in hub.registry.stores()? {
            out.push((s, Access { tier: Tier::Govern, store_admin: true }));
        }
    } else {
        for m in hub.registry.memberships(&who.principal)? {
            if let Some(s) = hub.registry.store(&m.store)? {
                out.push((s, Access { tier: m.tier, store_admin: m.store_admin }));
            }
        }
    }
    out.sort_by(|a, b| a.0.id.cmp(&b.0.id));
    Ok(out)
}

pub async fn me(State(hub): State<Arc<Hub>>, Caller(who): Caller) -> HubResult<Json<Me>> {
    blocking(move || {
        let memberships = hub.registry.memberships(&who.principal)?;
        Ok(Json(Me { platform_admin: hub.is_platform_admin(&who), principal: who.principal, memberships }))
    })
    .await
}

pub async fn list_stores(State(hub): State<Arc<Hub>>, Caller(who): Caller) -> HubResult<Json<Vec<Store>>> {
    blocking(move || Ok(Json(stores_for(&hub, &who)?.into_iter().map(|(s, _)| s).collect()))).await
}

/// A store id: lower-case letters, digits and dashes, 2 to 63 of them,
/// starting with a letter or digit.
fn check_id(id: &str) -> HubResult<()> {
    let ok = (2..=63).contains(&id.len())
        && id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && !id.starts_with('-')
        && !id.ends_with('-');
    if ok {
        Ok(())
    } else {
        Err(HubError::bad_request(format!("{id:?} is not a store id: 2 to 63 lower-case letters, digits and dashes")))
    }
}

/// An id from a name: lower-cased, with runs of anything else as one dash.
pub fn slug(name: &str) -> String {
    let mut out = String::new();
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    out.trim_end_matches('-').chars().take(63).collect::<String>().trim_end_matches('-').to_string()
}

/// The kernel files a new store gets: `names` looked up in the kernels
/// directory, else the hub's defaults. Each is `(label, path)`; a file's
/// label is its name without `.tg`, with its first `-` as `/`
/// (`dialect-code.tg` is `dialect/code`).
fn kernels(hub: &Hub, names: Option<&[String]>) -> HubResult<Vec<(String, PathBuf)>> {
    let label_of = |p: &std::path::Path| {
        let stem = p.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        stem.replacen('-', "/", 1)
    };
    match names {
        None => Ok(hub.config.default_kernels.iter().map(|p| (label_of(p), p.clone())).collect()),
        Some(names) => {
            let dir = hub.config.kernels_dir.as_ref().ok_or_else(|| HubError::bad_request("this hub has no kernels directory to take `kernels` from"))?;
            names
                .iter()
                .map(|n| {
                    let file = if n.ends_with(".tg") { n.clone() } else { format!("{}.tg", n.replace('/', "-")) };
                    if file.contains("..") || file.contains('/') {
                        return Err(HubError::bad_request(format!("{n:?} is not a kernel's name")));
                    }
                    let p = dir.join(&file);
                    if p.is_file() {
                        Ok((label_of(&p), p))
                    } else {
                        Err(HubError::bad_request(format!("there is no kernel {n} in {}", dir.display())))
                    }
                })
                .collect()
        }
    }
}

fn install(daemon: &mut Daemon, label: &str, text: &str) -> HubResult<Installed> {
    match call(daemon, Request::Install { label: label.into(), text: text.into(), stamp: true })? {
        Reply::Installed(i) => Ok(i),
        r => Err(HubError::internal(format!("install answered {r:?}"))),
    }
}

fn installed_ok(i: &Installed) -> bool {
    i.not_vendored.is_empty() && i.outcomes.iter().all(|o| o.is_committed())
}

fn summary(i: &Installed) -> String {
    let committed = i.outcomes.iter().filter(|o| o.is_committed()).count();
    let mut s = format!("{committed} of {} claims committed", i.outcomes.len());
    if !i.not_vendored.is_empty() {
        s.push_str(&format!("; {} laws not vendored", i.not_vendored.len()));
    }
    s
}

pub async fn create_store(State(hub): State<Arc<Hub>>, Caller(who): Caller, Json(body): Json<CreateStore>) -> HubResult<(StatusCode, Json<Store>)> {
    blocking(move || {
        if !hub.is_platform_admin(&who) {
            return Err(HubError::forbidden("creating a store takes a platform administrator"));
        }
        let id = body.id.clone().unwrap_or_else(|| slug(&body.name));
        check_id(&id)?;
        let kernels = kernels(&hub, body.kernels.as_deref())?;
        let mut store = Store {
            id: id.clone(),
            name: body.name.clone(),
            description: body.description.clone(),
            status: StoreStatus::Creating,
            created_by: who.principal.clone(),
            created_at: now(),
        };
        if !hub.registry.create_store(&store)? {
            return Err(HubError::conflict(format!("there is already a store {id}")));
        }
        let created = (|| -> HubResult<()> {
            let mut op = hub.attach_hub(&store, Class::Operator)?;
            for (label, path) in &kernels {
                let text = std::fs::read_to_string(path).map_err(|e| HubError::internal(format!("{}: {e}", path.display())))?;
                let i = install(&mut op, label, &text)?;
                if !installed_ok(&i) {
                    return Err(HubError::internal(format!("installing {label} into the new store: {}", summary(&i))));
                }
            }
            Ok(())
        })();
        if let Err(e) = created {
            hub.registry.set_status(&id, StoreStatus::Failed)?;
            hub.supervisor.stop(&id);
            hub.audit(&who.principal, &id, "create_store", &id, &format!("failed: {}", e.message));
            return Err(e);
        }
        // Genesis is done: from now on the store boots only from its own
        // database or its replica.
        hub.registry.set_status(&id, StoreStatus::Active)?;
        store.status = StoreStatus::Active;
        let admin = Member {
            store: id.clone(),
            principal: who.principal.clone(),
            tier: Tier::Govern,
            store_admin: true,
            added_by: who.principal.clone(),
            added_at: now(),
            email: who.email.clone(),
            pending: false,
            owns: Vec::new(),
            api_key: None,
        };
        hub.registry.put_member(&admin)?;
        hub.audit(&who.principal, &id, "create_store", &id, "created");
        Ok((StatusCode::CREATED, Json(store)))
    })
    .await
}

pub async fn store_detail(State(hub): State<Arc<Hub>>, Caller(who): Caller, Path(id): Path<String>) -> HubResult<Json<StoreDetail>> {
    blocking(move || {
        let (store, access) = hub.require(&who, &id, Need::Member(Tier::Read))?;
        let db = hub.supervisor.db(&id);
        let mut detail = StoreDetail {
            store: store.clone(),
            running: false,
            head: None,
            kernel: None,
            law_root: None,
            laws: Vec::new(),
            db_bytes: std::fs::metadata(&db).ok().map(|m| m.len() + wal_bytes(&db)),
            last_sync: hub.supervisor.last_sync(&id),
            access: Some(access),
        };
        if store.status == StoreStatus::Active {
            if let Ok(mut d) = hub.attach_hub(&store, Class::Read) {
                if let Ok(Reply::Laws(laws)) = call(&mut d, Request::Laws) {
                    detail.laws = laws.into_iter().map(|l| l.label).collect();
                }
                if let Ok(Reply::Head { seq }) = call(&mut d, Request::Head) {
                    detail.head = Some(seq);
                }
                if let Some(w) = d.welcome() {
                    detail.kernel = Some(w.kernel.clone());
                    detail.law_root = Some(w.law_root.clone());
                }
            }
            detail.running = hub.supervisor.running(&id);
        }
        Ok(Json(detail))
    })
    .await
}

pub async fn list_members(State(hub): State<Arc<Hub>>, Caller(who): Caller, Path(id): Path<String>) -> HubResult<Json<Vec<Member>>> {
    blocking(move || {
        hub.require(&who, &id, Need::StoreAdmin)?;
        Ok(Json(hub.registry.members(&id)?))
    })
    .await
}

pub async fn get_member(State(hub): State<Arc<Hub>>, Caller(who): Caller, Path((id, principal)): Path<(String, String)>) -> HubResult<Json<Member>> {
    blocking(move || {
        if who.principal != principal {
            hub.require(&who, &id, Need::StoreAdmin)?;
        } else {
            hub.require(&who, &id, Need::Member(Tier::Read))?;
        }
        hub.registry.member(&id, &principal)?.map(Json).ok_or_else(|| HubError::not_found(format!("{principal} is no member of {id}")))
    })
    .await
}

pub async fn put_member(
    State(hub): State<Arc<Hub>>,
    Caller(who): Caller,
    Path((id, principal)): Path<(String, String)>,
    Json(body): Json<PutMember>,
) -> HubResult<Json<Member>> {
    blocking(move || {
        let (store, _) = hub.require(&who, &id, Need::StoreAdmin)?;
        if !principal.contains(':') {
            return Err(HubError::bad_request(format!("{principal:?} is not a principal, such as person:<oid> or email:ann@example.com")));
        }
        let api_key = check_member_key(&hub, &id, &principal, body.api_key.as_deref())?;
        let detail = format!("{} store_admin={}", body.tier.class().name(), body.store_admin);
        if let Some(email) = invites::invited(&hub, &principal)? {
            let principal = invites::principal(&email);
            let owns = hub.registry.member(&id, &principal)?.map(|m| m.owns).unwrap_or_default();
            let m = Member {
                store: id.clone(),
                principal: principal.clone(),
                tier: body.tier,
                store_admin: body.store_admin,
                added_by: who.principal.clone(),
                added_at: now(),
                email: Some(email),
                pending: true,
                owns,
                api_key: None,
            };
            hub.registry.put_member(&m)?;
            hub.recheck_invitations();
            hub.audit(&who.principal, &id, "put_member", &principal, &format!("invited, {detail}"));
            return Ok(Json(m));
        }
        let email = body.email.as_deref().map(normal_email).filter(|e| !e.is_empty());
        let mut claims: Vec<String> = kind_claim(&principal).into_iter().collect();
        if let (Some(e), true) = (&email, principal.starts_with("person:")) {
            claims.push(invites::gloss_claim(&principal, e));
        }
        if !claims.is_empty() {
            check_node("principal", &principal)?;
            let mut d = hub.attach_hub(&store, Class::Write)?;
            let write = Request::Write { claims: claims.iter().cloned().map(ClaimInput::Text).collect(), stamp: false, request_key: None };
            let Reply::Outcomes(outcomes) = call(&mut d, write)? else {
                return Err(HubError::internal("write answered something else"));
            };
            if let Some((claim, o)) = claims.iter().zip(&outcomes).find(|(_, o)| !o.is_committed()) {
                let why = o.why.join("; ");
                return Err(HubError::new(StatusCode::UNPROCESSABLE_ENTITY, "refused", format!("the store did not take {claim}: {why}")));
            }
        }
        let m = Member {
            store: id.clone(),
            principal: principal.clone(),
            tier: body.tier,
            store_admin: body.store_admin,
            added_by: who.principal.clone(),
            added_at: now(),
            email,
            pending: false,
            owns: Vec::new(),
            api_key,
        };
        hub.registry.put_member(&m)?;
        hub.audit(&who.principal, &id, "put_member", &principal, &detail);
        Ok(Json(m))
    })
    .await
}

pub async fn delete_member(State(hub): State<Arc<Hub>>, Caller(who): Caller, Path((id, principal)): Path<(String, String)>) -> HubResult<StatusCode> {
    blocking(move || {
        hub.require(&who, &id, Need::StoreAdmin)?;
        let removed = hub.registry.delete_member(&id, &principal)?;
        hub.audit(&who.principal, &id, "delete_member", &principal, if removed { "removed" } else { "not a member" });
        Ok(if removed { StatusCode::NO_CONTENT } else { StatusCode::NOT_FOUND })
    })
    .await
}

/// What the store must know of a principal for its laws to judge it: a
/// person is `Human`, so it owns scopes and is refused norms outside them,
/// and an agent is an `Agent`, so its norms outside its scopes wait for review
/// as suggestions instead.
fn kind_claim(principal: &str) -> Option<String> {
    let kind = match principal.split_once(':')?.0 {
        "person" => "Human",
        "agent" | "app" => "Agent",
        _ => return None,
    };
    Some(format!("{principal} MUST IS {kind}"))
}

/// Whether `key` is an API key fingerprint, as the Authentication-Server makes them.
fn is_fingerprint(key: &str) -> bool {
    let starts = key.chars().next().is_some_and(|c| c.is_ascii_alphanumeric());
    starts && key.len() <= 64 && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
}

/// The key a member is bound to: a service (`app:<name>`) needs one, no one
/// else takes one, and one key is one service in a store. An agent is a
/// member's own on MCP, so new `agent:` members are refused; one added
/// before that may still be changed.
fn check_member_key(hub: &Hub, store: &str, principal: &str, key: Option<&str>) -> HubResult<Option<String>> {
    let refused = |why: String| HubError::new(StatusCode::UNPROCESSABLE_ENTITY, "refused", why);
    let key = key.map(str::trim).filter(|k| !k.is_empty());
    if principal == HUB_PRINCIPAL {
        return Err(refused(format!("{HUB_PRINCIPAL} is the hub itself, which every store has already")));
    }
    if principal.starts_with("agent:") && hub.registry.member(store, principal)?.is_none() {
        return Err(refused(
            "agents are not added as members: a member's agent is agent:<oid> on MCP, at most at the write tier; add a service as app:<name> with its API key".into(),
        ));
    }
    if !principal.starts_with("app:") {
        return match key {
            Some(_) => Err(HubError::bad_request("only a service (app:<name>) is bound to an API key")),
            None => Ok(None),
        };
    }
    let Some(key) = key else {
        return Err(HubError::bad_request(format!("{principal} is a service, so it needs the fingerprint of the API key it calls with, as apiKey")));
    };
    if !is_fingerprint(key) {
        return Err(HubError::bad_request(format!("{key:?} is not an API key fingerprint: up to 64 letters, digits, dots and hyphens")));
    }
    if let Some(other) = hub.registry.members(store)?.into_iter().find(|m| m.principal != principal && m.api_key.as_deref() == Some(key)) {
        return Err(refused(format!("that API key is already {} in {store}", other.principal)));
    }
    Ok(Some(key.to_string()))
}

/// The size of a database's write-ahead log, which holds what is not yet
/// checkpointed into the file.
fn wal_bytes(db: &std::path::Path) -> u64 {
    let mut wal = db.as_os_str().to_owned();
    wal.push("-wal");
    std::fs::metadata(wal).map_or(0, |m| m.len())
}

/// Every `?p MUST OWNS ?s` in the store.
pub fn owners(daemon: &mut Daemon, principal: Option<&str>) -> HubResult<Vec<Owner>> {
    let subject = principal.unwrap_or("?p");
    match call(daemon, Request::Query { pattern: format!("{subject} MUST OWNS ?s"), stamp: false, page: Page::default() })? {
        Reply::Matches(rows) => Ok(rows
            .items
            .into_iter()
            .filter_map(|r| {
                let p = principal.map(String::from).or_else(|| r.bindings.get("p").cloned())?;
                Some(Owner { principal: p, scope: r.bindings.get("s")?.clone(), claim_id: r.claims.first()?.0.clone(), pending: false })
            })
            .collect()),
        r => Err(HubError::internal(format!("query answered {r:?}"))),
    }
}

pub async fn list_owners(State(hub): State<Arc<Hub>>, Caller(who): Caller, Path(id): Path<String>) -> HubResult<Json<Vec<Owner>>> {
    blocking(move || {
        let (store, _) = hub.require(&who, &id, Need::Member(Tier::Read))?;
        let mut d = hub.attach_hub(&store, Class::Read)?;
        let mut all = owners(&mut d, None)?;
        for m in hub.registry.members(&id)?.into_iter().filter(|m| m.pending) {
            all.extend(m.owns.iter().map(|scope| Owner { principal: m.principal.clone(), scope: scope.clone(), claim_id: String::new(), pending: true }));
        }
        Ok(Json(all))
    })
    .await
}

fn check_node(what: &str, n: &str) -> HubResult<()> {
    let ok = n.chars().next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_') && !n.chars().any(|c| c.is_whitespace() || c == '`' || c == '"');
    if ok {
        Ok(())
    } else {
        Err(HubError::bad_request(format!("{n:?} is not a {what}")))
    }
}

pub async fn put_owner(State(hub): State<Arc<Hub>>, Caller(who): Caller, Path(id): Path<String>, Json(body): Json<PutOwner>) -> HubResult<Json<Owner>> {
    blocking(move || {
        let (store, _) = hub.require(&who, &id, Need::StoreAdmin)?;
        check_node("principal", &body.principal)?;
        check_node("scope", &body.scope)?;
        if let Some(email) = invites::invited(&hub, &body.principal)? {
            let principal = invites::principal(&email);
            let Some(mut invite) = hub.registry.member(&id, &principal)? else {
                return Err(HubError::not_found(format!("{email} is not invited to {id}: add them as a member first")));
            };
            if !invite.owns.contains(&body.scope) {
                invite.owns.push(body.scope.clone());
                hub.registry.put_member(&invite)?;
            }
            hub.recheck_invitations();
            hub.audit(&who.principal, &id, "put_owner", &format!("{principal} OWNS {}", body.scope), "pending");
            return Ok(Json(Owner { principal, scope: body.scope, claim_id: String::new(), pending: true }));
        }
        let mut d = hub.attach_hub(&store, Class::Write)?;
        let mut claims: Vec<ClaimInput> = kind_claim(&body.principal).into_iter().map(ClaimInput::Text).collect();
        claims.push(ClaimInput::Text(format!("{} MUST OWNS {}", body.principal, body.scope)));
        let outcomes = match call(&mut d, Request::Write { claims, stamp: false, request_key: None })? {
            Reply::Outcomes(o) => o,
            r => return Err(HubError::internal(format!("write answered {r:?}"))),
        };
        let owns = outcomes.last().expect("one outcome a claim");
        let committed = owns.is_committed() && owns.claim.as_ref().is_some_and(|c| !c.has_tag("suggested"));
        let target = format!("{} OWNS {}", body.principal, body.scope);
        if !committed {
            let why = owns.why.join("; ");
            hub.audit(&who.principal, &id, "put_owner", &target, &format!("refused: {why}"));
            return Err(HubError::new(StatusCode::UNPROCESSABLE_ENTITY, "refused", format!("the store did not take {target}: {why}")));
        }
        hub.audit(&who.principal, &id, "put_owner", &target, "committed");
        let claim_id = owns.id.as_ref().map(|i| i.0.clone()).unwrap_or_default();
        Ok(Json(Owner { principal: body.principal, scope: body.scope, claim_id, pending: false }))
    })
    .await
}

pub async fn delete_owner(State(hub): State<Arc<Hub>>, Caller(who): Caller, Path(id): Path<String>, Json(body): Json<PutOwner>) -> HubResult<StatusCode> {
    blocking(move || {
        let (store, _) = hub.require(&who, &id, Need::StoreAdmin)?;
        if let Some(email) = invites::invited(&hub, &body.principal)? {
            let principal = invites::principal(&email);
            let target = format!("{principal} OWNS {}", body.scope);
            let Some(mut invite) = hub.registry.member(&id, &principal)?.filter(|m| m.owns.contains(&body.scope)) else {
                return Err(HubError::not_found(format!("{target} is not pending in {id}")));
            };
            invite.owns.retain(|s| s != &body.scope);
            hub.registry.put_member(&invite)?;
            hub.audit(&who.principal, &id, "delete_owner", &target, "withdrawn");
            return Ok(StatusCode::NO_CONTENT);
        }
        let mut d = hub.attach_hub(&store, Class::Write)?;
        let target = format!("{} OWNS {}", body.principal, body.scope);
        let get = Request::Get { view: Default::default(), subject: body.principal.clone(), modality: "MUST".into(), relation: "OWNS".into(), object: body.scope.clone() };
        let Reply::Claim(Some(found)) = call(&mut d, get)? else {
            return Err(HubError::not_found(format!("{target} is not in the store")));
        };
        let expect = format!("{} MUST OWNS {}", body.principal, body.scope);
        let retract = Request::Retract { id: Some(found.id.clone()), claim: None, expect: Some(expect), stamp: false, request_key: None };
        let Reply::Outcomes(outcomes) = call(&mut d, retract)? else {
            return Err(HubError::internal("retract answered something else"));
        };
        let done = outcomes.iter().all(|o| o.is_committed());
        hub.audit(&who.principal, &id, "delete_owner", &target, if done { "retracted" } else { "refused" });
        if done {
            Ok(StatusCode::NO_CONTENT)
        } else {
            Err(HubError::new(StatusCode::UNPROCESSABLE_ENTITY, "refused", outcomes.iter().flat_map(|o| o.why.clone()).collect::<Vec<_>>().join("; ")))
        }
    })
    .await
}

pub async fn list_dialects(State(hub): State<Arc<Hub>>, Caller(who): Caller, Path(id): Path<String>) -> HubResult<Json<Vec<Dialect>>> {
    blocking(move || {
        hub.require(&who, &id, Need::Member(Tier::Read))?;
        let mut ds = hub.registry.dialects(&id)?;
        ds.sort_by_key(|d| d.at);
        Ok(Json(ds))
    })
    .await
}

/// An installed dialect's text, by sha: the latest install of it.
pub async fn get_dialect(State(hub): State<Arc<Hub>>, Caller(who): Caller, Path((id, sha)): Path<(String, String)>) -> HubResult<Json<DialectText>> {
    if sha.len() != 64 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(HubError::bad_request(format!("{sha:?} is not a dialect's sha256, 64 hex digits")));
    }
    let sha = sha.to_ascii_lowercase();
    blocking(move || {
        hub.require(&who, &id, Need::Member(Tier::Read))?;
        let record = hub.registry.dialects(&id)?.into_iter().filter(|d| d.sha == sha).max_by_key(|d| d.at);
        let Some(record) = record else {
            return Err(HubError::not_found(format!("{id} has no dialect {sha}")));
        };
        let text = hub.archive.get(&id, &sha)?.ok_or_else(|| HubError::not_found(format!("the text of {} ({sha}) is not in the archive", record.label)))?;
        Ok(Json(DialectText { record, text }))
    })
    .await
}

fn check_label(label: &str) -> HubResult<()> {
    let ok = !label.is_empty() && label.chars().all(|c| c.is_ascii_alphanumeric() || "-_/.@".contains(c));
    if ok {
        Ok(())
    } else {
        Err(HubError::bad_request(format!("{label:?} is not a dialect label, such as dialect/code")))
    }
}

/// What installing `body` would do, found on a scratch copy of the store.
fn validate(hub: &Hub, store: &Store, body: &DialectInput) -> HubResult<DialectResult> {
    check_label(&body.label)?;
    let scratch = hub.supervisor.scratch(store).map_err(HubError::unavailable)?;
    let mut d = Daemon::attach(scratch.db().to_path_buf(), HUB_PRINCIPAL, Class::Operator);
    let i = install(&mut d, &body.label, &body.text)?;
    Ok(DialectResult { ok: installed_ok(&i), outcomes: i.outcomes, not_vendored: i.not_vendored, record: None })
}

pub async fn validate_dialect(State(hub): State<Arc<Hub>>, Caller(who): Caller, Path(id): Path<String>, Json(body): Json<DialectInput>) -> HubResult<Json<DialectResult>> {
    blocking(move || {
        let (store, _) = hub.require(&who, &id, Need::StoreAdmin)?;
        Ok(Json(validate(&hub, &store, &body)?))
    })
    .await
}

/// Installs a dialect once a scratch copy has taken it whole, so a refused
/// install leaves the store as it was.
pub async fn install_dialect(
    State(hub): State<Arc<Hub>>,
    Caller(who): Caller,
    Path(id): Path<String>,
    Json(body): Json<DialectInput>,
) -> HubResult<(StatusCode, Json<DialectResult>)> {
    blocking(move || {
        let (store, _) = hub.require(&who, &id, Need::StoreAdmin)?;
        let tried = validate(&hub, &store, &body)?;
        if !tried.ok {
            hub.audit(&who.principal, &id, "install_dialect", &body.label, "refused on a scratch copy");
            return Ok((StatusCode::UNPROCESSABLE_ENTITY, Json(tried)));
        }
        let mut op = hub.attach_hub(&store, Class::Operator)?;
        let i = install(&mut op, &body.label, &body.text)?;
        let sha = taggart_model::sha256_hex(body.text.as_bytes());
        let url = hub.archive.put(&id, &body.label, &sha, &body.text)?;
        let record = Dialect { store: id.clone(), label: body.label.clone(), sha, installed_by: who.principal.clone(), at: now(), summary: summary(&i), url };
        hub.registry.put_dialect(&record)?;
        let ok = installed_ok(&i);
        hub.audit(&who.principal, &id, "install_dialect", &body.label, &record.summary);
        let status = if ok { StatusCode::CREATED } else { StatusCode::UNPROCESSABLE_ENTITY };
        Ok((status, Json(DialectResult { ok, outcomes: i.outcomes, not_vendored: i.not_vendored, record: Some(record) })))
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_come_from_names() {
        assert_eq!(slug("Warehouse Ops (EU)"), "warehouse-ops-eu");
        assert_eq!(slug("  --x--  "), "x");
        assert!(check_id("warehouse-ops").is_ok());
        assert!(check_id("x").is_err());
        assert!(check_id("Bad").is_err());
        assert!(check_id("-a").is_err());
    }
}
