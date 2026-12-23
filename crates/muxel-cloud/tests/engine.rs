//! End-to-end sync through an in-memory server that implements the protocol's
//! routing and access rules (docs/cloud-sync-protocol.md), with real crypto.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use muxel_cloud::api::{ApiError, Client, ItemWrite, ScopeKind, Transport};
use muxel_cloud::crypto;
use muxel_cloud::engine::{
    Engine, EngineState, Input, MemberDecision, Output, Session, TaskDeletion,
};
use muxel_core::Settings;
use muxel_core::cloud::activity::{AgentActivity, Presence, ProjectActivity};
use muxel_core::cloud::hlc::Hlc;
use muxel_core::cloud::items::{Collection, WORKFLOW_ITEM_VERSION};
use muxel_core::cloud::roles::{Grants, Permission};
use muxel_core::cloud::state::{ItemState, item_key};
use muxel_core::cloud::tasks::{ProgressNote, Task};
use muxel_core::cloud::{CloudSettings, SyncCategories, SyncMode};
use muxel_core::workflow::{Isolation, ReviewStep, StepAgent, Workflow};
use serde_json::{Value, json};
use uuid::Uuid;

#[derive(Clone)]
struct Item {
    scope: Uuid,
    collection: String,
    id: Uuid,
    version: u64,
    seq: u64,
    author: Uuid,
    assignee: Option<Uuid>,
    deleted: bool,
    envelope: String,
}

#[derive(Default)]
struct World {
    seq: u64,
    users: HashMap<Uuid, (String, String)>, // user → (enc_pub, sign_pub)
    tokens: HashMap<String, (Uuid, Uuid)>,  // token → (user, device)
    teams: HashMap<Uuid, (String, Vec<(Uuid, String)>)>, // team → (name, [(user, role)])
    scopes: Vec<(Uuid, String, Option<Uuid>, u32, bool, Uuid)>, // id, kind, team, gen, rotation_required, creator
    grants: Vec<(Uuid, u32, Uuid, String, String, Uuid)>, // scope, gen, user, wrapped, sig, granter
    items: Vec<Item>,
    activity: HashMap<(Uuid, Uuid, Uuid), String>, // (team, user, device) → envelope
    /// A misbehaving server that lets anyone tombstone a team task.
    allow_any_delete: bool,
    /// A misbehaving server that skips the team write rules.
    allow_any_write: bool,
    /// Item writes received (accepted or not).
    puts: usize,
    /// Refuse item writes as the client's cancel does, once this many were
    /// received: sync paused partway through a push.
    cancel_after_puts: Option<usize>,
    /// The collections `GET /scopes` lists for a personal scope, and which
    /// writes to one are refused (400) when they aren't among them. Empty: the
    /// server doesn't say, and takes anything.
    personal_collections: Vec<String>,
    /// Every item write received, as `(collection, deleted)`.
    put_log: Vec<(String, bool)>,
    /// The cursor of every `GET /changes` received.
    change_cursors: Vec<u64>,
    /// A plan without personal sync: `GET /me` says so.
    no_personal_sync: bool,
}

impl World {
    fn role(&self, team: Uuid, user: Uuid) -> Option<String> {
        self.teams
            .get(&team)?
            .1
            .iter()
            .find(|(u, _)| *u == user)
            .map(|(_, r)| r.clone())
    }
    fn grants_of(&self, team: Uuid, user: Uuid) -> Grants {
        self.role(team, user)
            .map(|r| Grants::from_wire(&r, &[]))
            .unwrap_or_default()
    }
    fn can_read(&self, user: Uuid, it: &Item) -> bool {
        let Some(s) = self.scopes.iter().find(|s| s.0 == it.scope) else {
            return false;
        };
        match (s.1.as_str(), s.2) {
            ("personal", _) => s.5 == user,
            ("team_settings", Some(t)) => self.grants_of(t, user).has(Permission::SettingsRead),
            ("team_tasks", Some(t)) => self
                .grants_of(t, user)
                .can_see_task(it.assignee == Some(user)),
            _ => false,
        }
    }
    fn entitled(&self, kind: &str, team: Uuid, user: Uuid) -> bool {
        let g = self.grants_of(team, user);
        match kind {
            "team_settings" => g.has(Permission::SettingsRead),
            "team_tasks" => g.has(Permission::TasksReadAll) || g.has(Permission::TasksReadAssigned),
            "team_activity" => g.has(Permission::ActivityRead),
            _ => false,
        }
    }
}

#[derive(Clone, Default)]
struct Fake(Arc<Mutex<World>>);

fn ok(v: Value) -> muxel_cloud::api::Result<(u16, Value)> {
    Ok((200, v))
}
fn status(code: u16) -> muxel_cloud::api::Result<(u16, Value)> {
    Ok((code, json!({"error": "x"})))
}

impl Transport for Fake {
    fn call(
        &self,
        method: &str,
        path: &str,
        token: Option<&str>,
        body: Option<&Value>,
    ) -> muxel_cloud::api::Result<(u16, Value)> {
        let mut w = self.0.lock().unwrap();
        let Some(&(user, device)) = token.and_then(|t| w.tokens.get(t)) else {
            return status(401);
        };
        let body = body.cloned().unwrap_or(Value::Null);
        let parts: Vec<&str> = path
            .split('?')
            .next()
            .unwrap()
            .trim_matches('/')
            .split('/')
            .collect();
        let s = |v: &Value, k: &str| v[k].as_str().unwrap_or_default().to_string();
        let uid = |v: &Value, k: &str| Uuid::parse_str(v[k].as_str().unwrap_or_default()).ok();
        match (method, parts.as_slice()) {
            ("GET", ["me"]) => {
                let teams: Vec<Value> = w
                    .teams
                    .iter()
                    .filter_map(|(id, (name, _))| {
                        Some(json!({"id": id, "name": name, "role": w.role(*id, user)?}))
                    })
                    .collect();
                ok(json!({"user": {"id": user, "email": format!("{user}@x")},
                          "device": {"id": device},
                          "entitlements": {"personal_sync": !w.no_personal_sync, "read_only": false, "plan": "team"},
                          "teams": teams}))
            }
            ("GET", ["scopes"]) => {
                let v: Vec<Value> = w
                    .scopes
                    .iter()
                    .filter(|s| match s.2 {
                        None => s.5 == user,
                        Some(t) => w.role(t, user).is_some(),
                    })
                    .map(|s| {
                        let mut v = json!({"id": s.0, "kind": s.1, "team_id": s.2,
                                           "generation": s.3, "rotation_required": s.4});
                        if s.1 == "personal" {
                            v["collections"] = json!(w.personal_collections);
                        }
                        v
                    })
                    .collect();
                ok(json!(v))
            }
            ("POST", ["scopes"]) => {
                let kind = s(&body, "kind");
                let team = uid(&body, "team_id");
                let id = uid(&body, "id").unwrap();
                if let Some(t) = team {
                    if !w.grants_of(t, user).has(Permission::MembersManage) {
                        return status(403);
                    }
                    if w.scopes.iter().any(|x| x.2 == Some(t) && x.1 == kind) {
                        return status(409);
                    }
                } else if w.scopes.iter().any(|x| x.2.is_none() && x.5 == user) {
                    return status(409);
                }
                let grants = body["grants"].as_array().cloned().unwrap_or_default();
                if !grants.iter().any(|g| uid(g, "user_id") == Some(user)) {
                    return status(400);
                }
                w.scopes.push((id, kind, team, 1, false, user));
                for g in grants {
                    let entry = (
                        id,
                        1,
                        uid(&g, "user_id").unwrap(),
                        s(&g, "wrapped_key"),
                        s(&g, "signature"),
                        user,
                    );
                    w.grants.push(entry);
                }
                ok(json!({"id": id}))
            }
            ("GET", ["keys"]) => {
                let v: Vec<Value> = w
                    .grants
                    .iter()
                    .filter(|g| g.2 == user)
                    .map(|g| {
                        json!({"scope_id": g.0, "generation": g.1, "wrapped_key": g.3,
                                    "signature": g.4, "granter_user_id": g.5})
                    })
                    .collect();
                ok(json!(v))
            }
            ("POST", ["grants"]) => {
                let scope = uid(&body, "scope_id").unwrap();
                let sc = w.scopes.iter().find(|x| x.0 == scope).cloned().unwrap();
                let allowed = sc.5 == user
                    || sc
                        .2
                        .is_some_and(|t| w.grants_of(t, user).has(Permission::MembersManage));
                if !allowed {
                    return status(403);
                }
                let g = (
                    scope,
                    body["generation"].as_u64().unwrap() as u32,
                    uid(&body, "user_id").unwrap(),
                    s(&body, "wrapped_key"),
                    s(&body, "signature"),
                    user,
                );
                w.grants.push(g);
                ok(json!({}))
            }
            ("GET", ["grants", "pending"]) => {
                let mut out = Vec::new();
                for sc in &w.scopes {
                    let Some(t) = sc.2 else { continue };
                    if !w.grants_of(t, user).has(Permission::MembersManage) {
                        continue;
                    }
                    for (m, _) in &w.teams[&t].1 {
                        let has = w
                            .grants
                            .iter()
                            .any(|g| g.0 == sc.0 && g.1 == sc.3 && g.2 == *m);
                        if !has
                            && w.entitled(&sc.1, t, *m)
                            && let Some((e, sg)) = w.users.get(m)
                        {
                            out.push(json!({"scope_id": sc.0, "generation": sc.3, "user_id": m,
                                            "enc_pub": e, "sign_pub": sg}));
                        }
                    }
                }
                ok(json!(out))
            }
            ("POST", ["scopes", id, "rotate"]) => {
                let id = Uuid::parse_str(id).unwrap();
                let gen_ = body["generation"].as_u64().unwrap() as u32;
                for g in body["grants"].as_array().unwrap() {
                    let entry = (
                        id,
                        gen_,
                        uid(g, "user_id").unwrap(),
                        s(g, "wrapped_key"),
                        s(g, "signature"),
                        user,
                    );
                    w.grants.push(entry);
                }
                let sc = w.scopes.iter_mut().find(|x| x.0 == id).unwrap();
                sc.3 = gen_;
                sc.4 = false;
                ok(json!({}))
            }
            ("GET", ["changes"]) => {
                let cursor: u64 = path
                    .split("cursor=")
                    .nth(1)
                    .and_then(|r| r.split('&').next())
                    .and_then(|c| c.parse().ok())
                    .unwrap_or(0);
                w.change_cursors.push(cursor);
                let mut items: Vec<&Item> = w
                    .items
                    .iter()
                    .filter(|i| i.seq > cursor && w.can_read(user, i))
                    .collect();
                items.sort_by_key(|i| i.seq);
                let next = w.seq;
                let v: Vec<Value> = items
                    .iter()
                    .map(|i| {
                        json!({"scope_id": i.scope, "collection": i.collection, "item_id": i.id,
                                    "version": i.version, "seq": i.seq, "author_user_id": i.author,
                                    "assignee_user_id": i.assignee, "deleted": i.deleted,
                                    "envelope": i.envelope})
                    })
                    .collect();
                ok(json!({"items": v, "cursor": next, "more": false}))
            }
            ("PUT", ["scopes", scope, "items", collection, id]) => {
                if w.cancel_after_puts.is_some_and(|n| w.puts >= n) {
                    return Err(ApiError::Cancelled);
                }
                w.puts += 1;
                let scope = Uuid::parse_str(scope).unwrap();
                let id = Uuid::parse_str(id).unwrap();
                let asked_to_delete = body["deleted"].as_bool().unwrap_or(false);
                w.put_log.push((collection.to_string(), asked_to_delete));
                if !w.personal_collections.is_empty()
                    && w.scopes.iter().any(|x| x.0 == scope && x.1 == "personal")
                    && !w.personal_collections.iter().any(|c| c == collection)
                {
                    return status(400);
                }
                let base = body["base_version"].as_u64().unwrap();
                let current = w
                    .items
                    .iter()
                    .find(|i| i.scope == scope && i.id == id && i.collection == *collection)
                    .cloned();
                if current.as_ref().map_or(0, |c| c.version) != base {
                    return Ok((409, json!({"error": "version_conflict"})));
                }
                let deleting = body["deleted"].as_bool().unwrap_or(false);
                // The real server's write rules for team scopes (access.check_write).
                if let Some((kind, Some(team))) = w
                    .scopes
                    .iter()
                    .find(|x| x.0 == scope)
                    .map(|x| (x.1.clone(), x.2))
                {
                    let g = w.grants_of(team, user);
                    let allowed = match (kind.as_str(), &current) {
                        ("team_settings", _) => g.has(Permission::SettingsWrite),
                        ("team_tasks", None) => g.has(Permission::TasksCreate),
                        ("team_tasks", Some(c)) => {
                            g.can_see_task(c.assignee == Some(user))
                                && g.has(Permission::TasksUpdate)
                        }
                        _ => true,
                    };
                    if !allowed && !w.allow_any_write {
                        return status(403);
                    }
                }
                if let Some(team) = w
                    .scopes
                    .iter()
                    .find(|x| x.0 == scope && x.1 == "team_tasks")
                    .and_then(|x| x.2)
                    && deleting
                    && !w.allow_any_delete
                    && !w.grants_of(team, user).has(Permission::TasksDelete)
                {
                    return status(403);
                }
                w.seq += 1;
                let seq = w.seq;
                let item = Item {
                    scope,
                    collection: collection.to_string(),
                    id,
                    version: base + 1,
                    seq,
                    author: user,
                    assignee: uid(&body, "assignee_user_id"),
                    deleted: body["deleted"].as_bool().unwrap_or(false),
                    envelope: s(&body, "envelope"),
                };
                w.items
                    .retain(|i| !(i.scope == scope && i.id == id && i.collection == *collection));
                w.items.push(item);
                ok(json!({"version": base + 1, "seq": seq}))
            }
            ("GET", ["teams", t, "members"]) => {
                let t = Uuid::parse_str(t).unwrap();
                let v: Vec<Value> = w.teams[&t]
                    .1
                    .iter()
                    .map(|(u, r)| {
                        let (e, sg) = w.users.get(u).cloned().unwrap_or_default();
                        json!({"user_id": u, "email": format!("{u}@x"), "role": r,
                               "enc_pub": e, "sign_pub": sg})
                    })
                    .collect();
                ok(json!(v))
            }
            ("PUT", ["teams", t, "activity"]) => {
                let t = Uuid::parse_str(t).unwrap();
                let env = s(&body, "envelope");
                w.activity.insert((t, user, device), env);
                ok(json!({}))
            }
            ("GET", ["teams", t, "activity"]) => {
                let t = Uuid::parse_str(t).unwrap();
                let v: Vec<Value> = w
                    .activity
                    .iter()
                    .filter(|((tt, _, _), _)| *tt == t)
                    .map(|((_, u, d), e)| json!({"user_id": u, "device_id": d, "envelope": e}))
                    .collect();
                ok(json!(v))
            }
            _ => status(404),
        }
    }
}

struct Dev {
    session: Session,
    client: Client<Fake>,
    state: EngineState,
    settings: Settings,
    personal_tasks: Vec<Task>,
    team_tasks: HashMap<Uuid, Vec<Task>>,
    deletions: Vec<TaskDeletion>,
    /// The user's answers about members, sent with the next cycle.
    decisions: Vec<MemberDecision>,
    /// Ask the cycles of `cycle_any` and `cycle_with` to look before deleting
    /// workflows (`Input::recheck_workflows`).
    recheck_workflows: bool,
}

/// A user with a fresh account; returns what any of their devices needs to
/// unlock it (the bundle the server keeps, plus the AUK).
struct Account {
    id: Uuid,
    bundle: crypto::AccountBundle,
    auk: crypto::Key,
}

fn user(fake: &Fake) -> Account {
    let acct = crypto::create_account().unwrap();
    let id = Uuid::new_v4();
    fake.0.lock().unwrap().users.insert(
        id,
        (acct.bundle.enc_pub.clone(), acct.bundle.sign_pub.clone()),
    );
    Account {
        id,
        bundle: acct.bundle,
        auk: acct.auk,
    }
}

/// A signed-in device of `acct`, unlocked with the AUK.
fn device(fake: &Fake, acct: &Account) -> Dev {
    let token = format!("mxd_{}", Uuid::new_v4());
    let dev = Uuid::new_v4();
    fake.0
        .lock()
        .unwrap()
        .tokens
        .insert(token.clone(), (acct.id, dev));
    Dev {
        session: Session {
            user: acct.id,
            device: dev,
            keys: crypto::unlock(&acct.bundle, &acct.auk).unwrap(),
        },
        client: Client::new(fake.clone(), Some(token)),
        state: EngineState::default(),
        settings: Settings::default(),
        personal_tasks: Vec::new(),
        team_tasks: HashMap::new(),
        deletions: Vec::new(),
        decisions: Vec::new(),
        recheck_workflows: false,
    }
}

/// Answer for everyone `out` lists as waiting, the way the app queues the
/// user's clicks; the next cycle applies it.
fn decide_all(d: &mut Dev, out: &Output, approve: bool) {
    for t in &out.teams {
        for a in &t.approvals {
            d.decisions.push(MemberDecision {
                team: t.id,
                user: a.user_id,
                keys: a.keys.clone(),
                approve,
            });
        }
    }
}

/// One cycle to see who is waiting, then approve them all and share keys.
fn approve_waiting(d: &mut Dev) -> Output {
    let out = cycle(d, &[]);
    decide_all(d, &out, true);
    cycle(d, &[])
}

fn cycle(d: &mut Dev, presence: &[(Uuid, Presence)]) -> muxel_cloud::engine::Output {
    let out = cycle_any(d, presence);
    assert!(out.errors.is_empty(), "errors: {:?}", out.errors);
    out
}

/// [`cycle`] that leaves per-item errors to the caller.
fn cycle_any(d: &mut Dev, presence: &[(Uuid, Presence)]) -> muxel_cloud::engine::Output {
    let cloud = CloudSettings {
        enabled: true,
        ..Default::default()
    };
    let projects = vec![(Uuid::from_u128(77), "git:github.com/o/r".to_string())];
    let engine = Engine {
        client: &d.client,
        session: &d.session,
    };
    let input = Input {
        cloud: &cloud,
        settings: &d.settings,
        projects: &projects,
        personal_tasks: &d.personal_tasks,
        team_tasks: &d.team_tasks,
        team_setting_writes: &[],
        member_decisions: &d.decisions,
        presence,
        task_deletions: &d.deletions,
        recheck_workflows: d.recheck_workflows,
        now_ms: 1_700_000_000_000,
    };
    let out = engine.cycle(&input, &mut d.state).expect("cycle");
    d.decisions.clear();
    // Replay onto the live settings, as the app does on its UI thread.
    muxel_cloud::engine::apply_deltas(&mut d.settings, &out.settings_changes, &projects, &d.state);
    if let Some(t) = out.personal_tasks.clone() {
        d.personal_tasks = t;
    }
    for (team, list) in &out.team_tasks {
        d.team_tasks.insert(*team, list.clone());
    }
    d.deletions.retain(|x| !out.deletions_done.contains(&x.id));
    out
}

/// Delete a task on `d` the way the app does: drop it and queue a tombstone.
fn delete_task(d: &mut Dev, team: Option<Uuid>, id: Uuid) {
    let list = match team {
        None => &mut d.personal_tasks,
        Some(t) => d.team_tasks.get_mut(&t).unwrap(),
    };
    let i = list.iter().position(|t| t.id == id).unwrap();
    let task = list.remove(i);
    d.deletions.push(TaskDeletion {
        team,
        id,
        assignee: task.assignee,
    });
}

#[test]
fn a_personal_task_deleted_on_one_device_is_deleted_on_the_other() {
    let fake = Fake::default();
    let acct = user(&fake);
    let mut a = device(&fake, &acct);
    let mut b = device(&fake, &acct);
    let keep = Task::new("keep", Some(acct.id), 1);
    let drop = Task::new("drop", Some(acct.id), 2);
    a.personal_tasks = vec![keep.clone(), drop.clone()];
    cycle(&mut a, &[]);
    cycle(&mut b, &[]);
    assert_eq!(b.personal_tasks.len(), 2);

    delete_task(&mut a, None, drop.id);
    let out = cycle(&mut a, &[]);
    assert_eq!(out.deletions_done, vec![drop.id]);
    assert!(a.deletions.is_empty());
    cycle(&mut b, &[]);
    let left: Vec<_> = b.personal_tasks.iter().map(|t| t.title.as_str()).collect();
    assert_eq!(left, vec!["keep"]);
    assert!(
        fake.0
            .lock()
            .unwrap()
            .items
            .iter()
            .any(|i| i.id == drop.id && i.deleted),
        "the server keeps only a tombstone"
    );

    // A task that never reached the server just settles.
    let local = Task::new("never synced", Some(acct.id), 3);
    b.personal_tasks.push(local.clone());
    delete_task(&mut b, None, local.id);
    let out = cycle(&mut b, &[]);
    assert_eq!(out.deletions_done, vec![local.id]);
}

#[test]
fn team_task_deletion_follows_roles_and_reaches_the_assignee() {
    let fake = Fake::default();
    let (oa, ma, aa) = (user(&fake), user(&fake), user(&fake));
    let (owner, member, assignee) = (oa.id, ma.id, aa.id);
    let team = Uuid::new_v4();
    fake.0.lock().unwrap().teams.insert(
        team,
        (
            "Acme".into(),
            vec![
                (owner, "owner".into()),
                (member, "member".into()),
                (assignee, "assignee".into()),
            ],
        ),
    );
    let mut o = device(&fake, &oa);
    let mut m = device(&fake, &ma);
    let mut a = device(&fake, &aa);
    cycle(&mut o, &[]);
    let mut theirs = Task::new("for the assignee", Some(owner), 1);
    theirs.assignee = Some(assignee);
    let open = Task::new("unassigned", Some(owner), 2);
    o.team_tasks
        .insert(team, vec![theirs.clone(), open.clone()]);
    cycle(&mut o, &[]);
    cycle(&mut m, &[]);
    cycle(&mut a, &[]);
    assert_eq!(m.team_tasks[&team].len(), 2);
    assert_eq!(a.team_tasks[&team].len(), 1);

    // A Member may not delete: the server refuses, and the task survives elsewhere.
    delete_task(&mut m, Some(team), open.id);
    let out = cycle_any(&mut m, &[]);
    assert!(
        out.errors.iter().any(|e| e.contains("refused")),
        "{:?}",
        out.errors
    );
    assert!(
        m.deletions.is_empty(),
        "a refused deletion isn't retried forever"
    );
    cycle(&mut m, &[]);
    assert!(
        m.team_tasks[&team].iter().any(|t| t.id == open.id),
        "and the task comes back"
    );
    cycle(&mut o, &[]);
    assert!(o.team_tasks[&team].iter().any(|t| t.id == open.id));

    // A task merely missing locally (hidden by a role change, say) is never tombstoned.
    o.team_tasks
        .get_mut(&team)
        .unwrap()
        .retain(|t| t.id != open.id);
    cycle(&mut o, &[]);
    cycle(&mut m, &[]);
    assert!(m.team_tasks[&team].iter().any(|t| t.id == open.id));

    // The owner deletes the assignee's task; everyone, the assignee included, loses it.
    delete_task(&mut o, Some(team), theirs.id);
    cycle(&mut o, &[]);
    cycle(&mut m, &[]);
    cycle(&mut a, &[]);
    assert!(!m.team_tasks[&team].iter().any(|t| t.id == theirs.id));
    assert!(
        a.team_tasks[&team].is_empty(),
        "the assignee gets the tombstone"
    );
}

#[test]
fn a_task_deletion_by_a_member_who_may_not_delete_is_rejected_on_pull() {
    let fake = Fake::default();
    let (oa, ma) = (user(&fake), user(&fake));
    let team = Uuid::new_v4();
    fake.0.lock().unwrap().teams.insert(
        team,
        (
            "Acme".into(),
            vec![(oa.id, "owner".into()), (ma.id, "member".into())],
        ),
    );
    let mut o = device(&fake, &oa);
    let mut m = device(&fake, &ma);
    cycle(&mut o, &[]);
    let t = Task::new("keep me", Some(oa.id), 1);
    o.team_tasks.insert(team, vec![t.clone()]);
    cycle(&mut o, &[]);
    cycle(&mut m, &[]);

    fake.0.lock().unwrap().allow_any_delete = true;
    delete_task(&mut m, Some(team), t.id);
    cycle(&mut m, &[]);
    let out = cycle_any(&mut o, &[]);
    assert!(
        out.errors.iter().any(|e| e.contains("may not delete")),
        "{:?}",
        out.errors
    );
    assert!(o.team_tasks[&team].iter().any(|x| x.id == t.id), "kept");
}

#[test]
fn export_decrypts_everything_the_account_can_read() {
    let fake = Fake::default();
    let acct = user(&fake);
    let mut a = device(&fake, &acct);
    a.personal_tasks = vec![Task::new("exported", Some(acct.id), 1)];
    cycle(&mut a, &[]);
    let engine = Engine {
        client: &a.client,
        session: &a.session,
    };
    let export = engine.export(42).expect("export");
    assert_eq!(export.skipped, 0);
    assert!(export.items >= 1);
    assert_eq!(export.json["format"], "muxel-cloud-export");
    assert_eq!(export.json["exported_at_ms"], 42);
    assert_eq!(export.json["personal"]["tasks"][0]["title"], "exported");
    // Nothing in the export is ciphertext.
    assert!(!export.json.to_string().contains("envelope"));
}

#[test]
fn two_devices_converge_and_server_sees_only_ciphertext() {
    let fake = Fake::default();
    let acct = user(&fake);
    let u = acct.id;
    let mut a = device(&fake, &acct);
    let mut b = device(&fake, &acct);

    a.settings.theme = "Nord".into();
    a.settings.snippets[0].text = "keep going".into();
    let mut l = muxel_core::Loop::new("nightly", Uuid::from_u128(77));
    l.prompt = "run the nightly checks".into();
    a.settings.loops.push(l.clone());
    let mut t = Task::new("write docs", Some(u), 1);
    t.add_note(ProgressNote {
        at_ms: 5,
        by_user: Some(u),
        by_agent: None,
        text: "outline done".into(),
        percent: Some(20),
    });
    a.personal_tasks.push(t.clone());
    cycle(&mut a, &[]);
    cycle(&mut b, &[]);

    assert_eq!(b.settings.theme, "Nord");
    // Identical seeded snippets are adopted; A's customized "Continue" arrives
    // beside B's untouched one rather than replacing it.
    assert!(b.settings.snippets.iter().any(|s| s.text == "keep going"));
    assert_eq!(b.settings.snippets.len(), a.settings.snippets.len() + 1);
    assert_eq!(
        b.settings
            .snippets
            .iter()
            .filter(|s| s.name == "Yes")
            .count(),
        1
    );
    let pulled = b
        .settings
        .loops
        .iter()
        .find(|x| x.id == l.id)
        .expect("loop synced");
    assert!(!pulled.enabled, "a pulled loop arrives off");
    assert_eq!(pulled.project_id, Uuid::from_u128(77));
    assert_eq!(b.personal_tasks[0].progress[0].text, "outline done");

    // B edits A's snippet; A picks it up; nothing bounces back.
    let shared = a.settings.snippets[0].id;
    b.settings
        .snippets
        .iter_mut()
        .find(|s| s.id == shared)
        .unwrap()
        .text = "edited on B".into();
    cycle(&mut b, &[]);
    let out = cycle(&mut a, &[]);
    assert_eq!(a.settings.snippets[0].text, "edited on B");
    assert!(!out.settings_changes.is_empty());
    let seq_before = fake.0.lock().unwrap().seq;
    cycle(&mut a, &[]);
    cycle(&mut b, &[]);
    assert_eq!(
        fake.0.lock().unwrap().seq,
        seq_before,
        "steady state writes nothing"
    );

    // The server holds nothing readable.
    let w = fake.0.lock().unwrap();
    for i in &w.items {
        let raw = String::from_utf8(B64.decode(&i.envelope).unwrap()).unwrap();
        for leak in ["Nord", "keep going", "nightly", "write docs", "outline"] {
            assert!(!raw.contains(leak), "{leak} visible to the server");
        }
    }
}

#[test]
fn deleted_on_one_device_is_deleted_on_the_other() {
    let fake = Fake::default();
    let acct = user(&fake);
    let mut a = device(&fake, &acct);
    let mut b = device(&fake, &acct);
    cycle(&mut a, &[]);
    cycle(&mut b, &[]);
    let gone = a.settings.snippets.remove(0).id;
    cycle(&mut a, &[]);
    cycle(&mut b, &[]);
    assert!(!b.settings.snippets.iter().any(|s| s.id == gone));
}

#[test]
fn team_tasks_roles_grants_and_activity() {
    let fake = Fake::default();
    let (oa, ma, aa, sa) = (user(&fake), user(&fake), user(&fake), user(&fake));
    let (owner, member, assignee, settings_only) = (oa.id, ma.id, aa.id, sa.id);
    let team = Uuid::new_v4();
    fake.0.lock().unwrap().teams.insert(
        team,
        (
            "Acme".into(),
            vec![
                (owner, "owner".into()),
                (member, "member".into()),
                (assignee, "assignee".into()),
                (settings_only, "settings_only".into()),
            ],
        ),
    );
    let mut o = device(&fake, &oa);
    let mut m = device(&fake, &ma);
    let mut a = device(&fake, &aa);
    let mut s = device(&fake, &sa);

    // The owner's first cycle creates the team scopes and grants keys.
    let out = cycle(&mut o, &[]);
    assert!(!out.teams[0].waiting_for_keys);

    let mut for_a = Task::new("fix login", Some(owner), 1);
    for_a.assignee = Some(assignee);
    let backlog = Task::new("backlog item", Some(owner), 2);
    o.team_tasks
        .insert(team, vec![for_a.clone(), backlog.clone()]);
    cycle(&mut o, &[]);

    cycle(&mut m, &[]);
    assert_eq!(m.team_tasks[&team].len(), 2, "member sees all tasks");
    cycle(&mut a, &[]);
    let seen: Vec<_> = a.team_tasks[&team]
        .iter()
        .map(|t| t.title.clone())
        .collect();
    assert_eq!(seen, vec!["fix login"], "assignee sees only their task");
    let out = cycle(&mut s, &[]);
    assert!(
        s.team_tasks.get(&team).is_none_or(|t| t.is_empty()),
        "settings-only sees no tasks"
    );
    assert!(!out.teams[0].waiting_for_keys);

    // The assignee reports progress; the owner and member see it.
    let t = a.team_tasks.get_mut(&team).unwrap().first_mut().unwrap();
    t.add_note(ProgressNote {
        at_ms: 10,
        by_user: Some(assignee),
        by_agent: Some("claude".into()),
        text: "tests pass".into(),
        percent: Some(80),
    });
    cycle(&mut a, &[]);
    cycle(&mut o, &[]);
    let got = o.team_tasks[&team]
        .iter()
        .find(|t| t.id == for_a.id)
        .unwrap();
    assert_eq!(got.percent, Some(80));
    assert_eq!(got.progress.last().unwrap().text, "tests pass");

    // Activity: the member publishes, the owner reads it; the assignee can't.
    let presence = Presence {
        at_ms: 1,
        device_name: "m-laptop".into(),
        projects: vec![ProjectActivity {
            project_key: "git:github.com/o/r".into(),
            project_name: "r".into(),
            agents: vec![AgentActivity {
                program: "codex".into(),
                status: "working".into(),
                ..Default::default()
            }],
        }],
    };
    cycle(&mut m, &[(team, presence.clone())]);
    let out = cycle(&mut o, &[]);
    let act = &out.teams[0].activity;
    assert_eq!(act.len(), 1);
    assert_eq!(act[0].presence.projects[0].agents[0].program, "codex");
    let out = cycle(&mut a, &[]);
    assert!(out.teams[0].activity.is_empty());
}

/// Add `acct` to `team` with `role`, as the server's member list.
fn join(fake: &Fake, team: Uuid, acct: &Account, role: &str) {
    fake.0
        .lock()
        .unwrap()
        .teams
        .get_mut(&team)
        .unwrap()
        .1
        .push((acct.id, role.into()));
}

/// Mark every scope of `team` as needing a new key, as the server does when
/// someone leaves.
fn require_rotation(fake: &Fake, team: Uuid) {
    let mut w = fake.0.lock().unwrap();
    for s in w.scopes.iter_mut().filter(|s| s.2 == Some(team)) {
        s.4 = true;
    }
}

/// How many team key grants the server holds for `user` (their own personal
/// scope's doesn't count).
fn grants_for(fake: &Fake, user: Uuid) -> usize {
    let w = fake.0.lock().unwrap();
    w.grants
        .iter()
        .filter(|g| g.2 == user && w.scopes.iter().any(|s| s.0 == g.0 && s.2.is_some()))
        .count()
}

#[test]
fn a_late_joiner_gets_keys_once_an_admin_approves_them() {
    let fake = Fake::default();
    let oa = user(&fake);
    let owner = oa.id;
    let team = Uuid::new_v4();
    fake.0
        .lock()
        .unwrap()
        .teams
        .insert(team, ("T".into(), vec![(owner, "owner".into())]));
    let mut o = device(&fake, &oa);
    cycle(&mut o, &[]);
    o.team_tasks
        .insert(team, vec![Task::new("existing", Some(owner), 1)]);
    cycle(&mut o, &[]);

    let la = user(&fake);
    fake.0
        .lock()
        .unwrap()
        .teams
        .get_mut(&team)
        .unwrap()
        .1
        .push((la.id, "member".into()));
    let mut l = device(&fake, &la);
    let out = cycle(&mut l, &[]);
    assert!(out.teams[0].waiting_for_keys, "no admin online yet");

    // The admin's muxel doesn't hand keys to someone just because the server
    // lists them: it asks first, once.
    let out = cycle(&mut o, &[]);
    assert!(!out.notes.iter().any(|n| n.starts_with("Shared team keys")));
    assert_eq!(
        out.notes.iter().filter(|n| n.contains("joined T")).count(),
        1
    );
    let waiting = &out.teams[0].approvals;
    assert_eq!(waiting.len(), 1);
    assert_eq!(waiting[0].user_id, la.id);
    assert_eq!(
        waiting[0].fingerprint,
        crypto::unlock(&la.bundle, &la.auk).unwrap().fingerprint(),
        "the fingerprint the joiner sees on their own device"
    );
    assert!(!waiting[0].keys_changed && !waiting[0].declined);
    assert_eq!(grants_for(&fake, la.id), 0);
    let again = cycle(&mut o, &[]);
    assert!(again.notes.is_empty(), "asked once: {:?}", again.notes);
    assert_eq!(again.teams[0].approvals.len(), 1, "still listed");

    decide_all(&mut o, &out, true);
    let out = cycle(&mut o, &[]);
    assert!(out.notes.iter().any(|n| n.starts_with("Shared team keys")));
    assert!(out.teams[0].approvals.is_empty());
    // Keys arrive; items skipped before (no key yet) are fetched again.
    let out = cycle(&mut l, &[]);
    assert!(!out.teams[0].waiting_for_keys);
    assert_eq!(l.team_tasks[&team][0].title, "existing");
}

#[test]
fn tampered_or_unauthorized_items_are_rejected() {
    let fake = Fake::default();
    let (oa, ma) = (user(&fake), user(&fake));
    let (owner, member) = (oa.id, ma.id);
    let team = Uuid::new_v4();
    fake.0.lock().unwrap().teams.insert(
        team,
        (
            "T".into(),
            vec![(owner, "owner".into()), (member, "member".into())],
        ),
    );
    let mut o = device(&fake, &oa);
    let mut m = device(&fake, &ma);
    cycle(&mut o, &[]);
    cycle(&mut m, &[]);
    // A member may not write team settings (no settings.write): their loop
    // must be ignored by others even if the server accepted it.
    let w = muxel_cloud::engine::TeamSettingWrite {
        team,
        collection: muxel_core::cloud::items::Collection::Loops,
        id: Uuid::new_v4(),
        data: Some(json!({"name": "evil", "prompt": "rm -rf ~"})),
    };
    let cloud = CloudSettings::default();
    let input = Input {
        cloud: &cloud,
        settings: &m.settings,
        projects: &[],
        personal_tasks: &[],
        team_tasks: &HashMap::new(),
        team_setting_writes: std::slice::from_ref(&w),
        member_decisions: &[],
        presence: &[],
        task_deletions: &[],
        recheck_workflows: false,
        now_ms: 1,
    };
    let engine = Engine {
        client: &m.client,
        session: &m.session,
    };
    fake.0.lock().unwrap().allow_any_write = true;
    let _ = engine.cycle(&input, &mut m.state).unwrap();
    fake.0.lock().unwrap().allow_any_write = false;
    let cloud_on = CloudSettings {
        enabled: true,
        ..Default::default()
    };
    let engine = Engine {
        client: &o.client,
        session: &o.session,
    };
    let input = Input {
        cloud: &cloud_on,
        settings: &o.settings,
        projects: &[],
        personal_tasks: &[],
        team_tasks: &HashMap::new(),
        team_setting_writes: &[],
        member_decisions: &[],
        presence: &[],
        task_deletions: &[],
        recheck_workflows: false,
        now_ms: 1,
    };
    let out = engine.cycle(&input, &mut o.state).unwrap();
    assert!(
        out.teams[0].items.get("loops").is_none_or(|v| v.is_empty()),
        "unauthorized loop was accepted"
    );
    assert!(out.errors.iter().any(|e| e.contains("may not write")));

    // The server swapping an envelope between collections is caught.
    {
        let mut w = fake.0.lock().unwrap();
        let it = w
            .items
            .iter_mut()
            .find(|i| i.collection == "snippets")
            .unwrap();
        it.collection = "runners".into();
        it.seq += 1000;
        w.seq += 1000;
    }
    let out = engine.cycle(&input, &mut o.state).unwrap();
    assert!(
        out.errors.iter().any(|e| e.contains("runners")),
        "{:?}",
        out.errors
    );
    let _ = ApiError::NotFound;
}

#[test]
fn two_first_sign_ins_race_for_the_personal_scope() {
    let fake = Fake::default();
    let acct = user(&fake);
    let mut a = device(&fake, &acct);
    let mut b = device(&fake, &acct);
    // Sequential here: B finds A's scope and must not create a second one.
    // (A true simultaneous create gets 409 from the server and reloads.)
    cycle(&mut a, &[]);
    cycle(&mut b, &[]);
    let w = fake.0.lock().unwrap();
    assert_eq!(w.scopes.iter().filter(|s| s.2.is_none()).count(), 1);
}

#[test]
fn an_edit_made_during_a_cycle_is_not_overwritten() {
    let fake = Fake::default();
    let acct = user(&fake);
    let mut a = device(&fake, &acct);
    let mut b = device(&fake, &acct);
    cycle(&mut a, &[]);
    cycle(&mut b, &[]);
    a.settings.snippets[0].text = "from A".into();
    cycle(&mut a, &[]);

    // B runs a cycle on a snapshot; meanwhile the user edits the same snippet.
    let cloud = CloudSettings {
        enabled: true,
        ..Default::default()
    };
    let snapshot = b.settings.clone();
    let engine = Engine {
        client: &b.client,
        session: &b.session,
    };
    let input = Input {
        cloud: &cloud,
        settings: &snapshot,
        projects: &[],
        personal_tasks: &[],
        team_tasks: &HashMap::new(),
        team_setting_writes: &[],
        member_decisions: &[],
        presence: &[],
        task_deletions: &[],
        recheck_workflows: false,
        now_ms: 1_700_000_000_000,
    };
    let out = engine.cycle(&input, &mut b.state).unwrap();
    b.settings.snippets[0].text = "typed on B mid-cycle".into();
    muxel_cloud::engine::apply_deltas(&mut b.settings, &out.settings_changes, &[], &b.state);
    assert_eq!(b.settings.snippets[0].text, "typed on B mid-cycle");
    // …and B's edit wins everywhere on the next round.
    cycle(&mut b, &[]);
    cycle(&mut a, &[]);
    assert_eq!(a.settings.snippets[0].text, "typed on B mid-cycle");
}

/// A cycle that also shares `writes` with the team.
fn cycle_writing(
    d: &mut Dev,
    writes: &[muxel_cloud::engine::TeamSettingWrite],
) -> muxel_cloud::engine::Output {
    let cloud = CloudSettings {
        enabled: true,
        ..Default::default()
    };
    let engine = Engine {
        client: &d.client,
        session: &d.session,
    };
    let input = Input {
        cloud: &cloud,
        settings: &d.settings,
        projects: &[],
        personal_tasks: &d.personal_tasks,
        team_tasks: &d.team_tasks,
        team_setting_writes: writes,
        member_decisions: &[],
        presence: &[],
        task_deletions: &[],
        recheck_workflows: false,
        now_ms: 1_700_000_000_000,
    };
    let out = engine.cycle(&input, &mut d.state).expect("cycle");
    assert!(out.errors.is_empty(), "errors: {:?}", out.errors);
    out
}

#[test]
fn a_downgraded_member_gets_no_key_for_new_team_settings() {
    let fake = Fake::default();
    let (oa, ma) = (user(&fake), user(&fake));
    let (owner, member) = (oa.id, ma.id);
    let team = Uuid::new_v4();
    fake.0.lock().unwrap().teams.insert(
        team,
        (
            "T".into(),
            vec![(owner, "owner".into()), (member, "member".into())],
        ),
    );
    let mut o = device(&fake, &oa);
    let mut m = device(&fake, &ma);
    cycle(&mut o, &[]);
    cycle(&mut m, &[]);
    cycle(&mut o, &[]); // grants the member's keys
    let share = |name: &str| muxel_cloud::engine::TeamSettingWrite {
        team,
        collection: muxel_core::cloud::items::Collection::Snippets,
        id: Uuid::new_v4(),
        data: Some(json!({"name": name, "text": "echo hi"})),
    };
    let first = share("before");
    cycle_writing(&mut o, std::slice::from_ref(&first));
    let out = cycle(&mut m, &[]);
    assert_eq!(out.teams[0].items["snippets"].len(), 1, "member reads it");

    // Downgraded to Assignee: the server flags the settings scope for rotation.
    let settings_scope = {
        let mut w = fake.0.lock().unwrap();
        w.teams.get_mut(&team).unwrap().1[1].1 = "assignee".into();
        let sc = w
            .scopes
            .iter_mut()
            .find(|s| s.1 == "team_settings" && s.2 == Some(team))
            .unwrap();
        sc.4 = true;
        sc.0
    };
    let out = cycle(&mut o, &[]);
    assert!(
        out.notes
            .iter()
            .any(|n| n.starts_with("Rotated a team key")),
        "{:?}",
        out.notes
    );
    let second = share("after");
    cycle_writing(&mut o, std::slice::from_ref(&second));

    let w = fake.0.lock().unwrap();
    let item = w.items.iter().find(|i| i.id == second.id).unwrap();
    let env: Value = serde_json::from_slice(&B64.decode(&item.envelope).unwrap()).unwrap();
    assert_eq!(env["generation"], 2, "new items use the new key");
    assert!(
        !w.grants
            .iter()
            .any(|g| g.0 == settings_scope && g.1 == 2 && g.2 == member),
        "the downgraded member has no key for generation 2"
    );
    assert!(
        w.grants
            .iter()
            .any(|g| g.0 == settings_scope && g.1 == 2 && g.2 == owner)
    );
    drop(w);
    let out = cycle(&mut o, &[]);
    assert_eq!(out.teams[0].items["snippets"].len(), 2, "owner reads both");
    let out = cycle(&mut m, &[]);
    assert!(
        out.teams[0]
            .items
            .get("snippets")
            .is_none_or(|v| v.is_empty()),
        "an Assignee no longer sees team settings: {:?}",
        out.teams[0].items.get("snippets")
    );
}

#[test]
fn turning_sharing_off_retracts_activity() {
    let fake = Fake::default();
    let (oa, ma) = (user(&fake), user(&fake));
    let team = Uuid::new_v4();
    fake.0.lock().unwrap().teams.insert(
        team,
        (
            "T".into(),
            vec![(oa.id, "owner".into()), (ma.id, "member".into())],
        ),
    );
    let mut o = device(&fake, &oa);
    let mut m = device(&fake, &ma);
    cycle(&mut o, &[]);
    cycle(&mut m, &[]);
    cycle(&mut o, &[]);
    let presence = Presence {
        at_ms: 1,
        device_name: "m".into(),
        projects: vec![ProjectActivity {
            project_key: "name:r".into(),
            project_name: "r".into(),
            agents: vec![AgentActivity {
                program: "claude".into(),
                status: "working".into(),
                ..Default::default()
            }],
        }],
    };
    cycle(&mut m, &[(team, presence)]);
    let out = cycle(&mut o, &[]);
    assert_eq!(out.teams[0].activity[0].presence.projects.len(), 1);
    // The member turns sharing off: the next cycle publishes nothing for the
    // team, so it retracts what it published.
    cycle(&mut m, &[]);
    let out = cycle(&mut o, &[]);
    assert!(
        out.teams[0]
            .activity
            .iter()
            .all(|a| a.presence.projects.is_empty()),
        "{:?}",
        out.teams[0].activity
    );
    assert!(m.state.published_presence.is_empty());
}

#[test]
fn team_data_outlives_the_member_who_wrote_and_granted_it() {
    let fake = Fake::default();
    let (oa, aa, ma) = (user(&fake), user(&fake), user(&fake));
    let (founder, admin, member) = (oa.id, aa.id, ma.id);
    let team = Uuid::new_v4();
    fake.0.lock().unwrap().teams.insert(
        team,
        (
            "T".into(),
            vec![
                (founder, "owner".into()),
                (admin, "admin".into()),
                (member, "member".into()),
            ],
        ),
    );
    let mut o = device(&fake, &oa);
    let mut a = device(&fake, &aa);
    let mut m = device(&fake, &ma);
    cycle(&mut o, &[]); // creates the scopes
    cycle(&mut a, &[]);
    cycle(&mut m, &[]);
    cycle(&mut o, &[]); // grants everyone's keys, signed by the founder
    let snippet = share_snippet(team, "deploy");
    cycle_writing(&mut o, std::slice::from_ref(&snippet));
    let task = Task::new("ship it", Some(founder), 1);
    o.team_tasks.insert(team, vec![task.clone()]);
    cycle(&mut o, &[]);
    cycle(&mut a, &[]);
    let out = cycle(&mut m, &[]);
    assert_eq!(out.teams[0].items["snippets"].len(), 1, "member reads it");

    // The founder hands the team to the admin and leaves; the server flags
    // every scope for rotation.
    {
        let mut w = fake.0.lock().unwrap();
        let roster = &mut w.teams.get_mut(&team).unwrap().1;
        roster.retain(|(u, _)| *u != founder);
        roster.iter_mut().find(|(u, _)| *u == admin).unwrap().1 = "owner".into();
        for s in w.scopes.iter_mut().filter(|s| s.2 == Some(team)) {
            s.4 = true;
        }
    }
    let out = cycle_any(&mut a, &[]); // rotates, then re-seals what it verified
    assert!(
        out.notes
            .iter()
            .any(|n| n == "Re-sealed 2 team items under the current key"),
        "{:?}",
        out.notes
    );
    {
        let w = fake.0.lock().unwrap();
        for id in [snippet.id, task.id] {
            let item = w.items.iter().find(|i| i.id == id).unwrap();
            assert_eq!(item.author, admin, "re-signed by the new owner");
            let env: Value = serde_json::from_slice(&B64.decode(&item.envelope).unwrap()).unwrap();
            assert_eq!(env["generation"], 2, "under the new key");
        }
    }
    // Nothing left to re-seal: the next cycle is quiet.
    let out = cycle(&mut a, &[]);
    assert!(!out.notes.iter().any(|n| n.starts_with("Re-sealed")));

    // The member's existing device and a brand-new one both read everything,
    // without errors about the departed founder.
    let out = cycle(&mut m, &[]);
    assert_eq!(out.teams[0].items["snippets"].len(), 1);
    let mut m2 = device(&fake, &ma);
    let out = cycle(&mut m2, &[]);
    assert_eq!(
        out.teams[0].items["snippets"].len(),
        1,
        "the snippet survives"
    );
    assert_eq!(m2.team_tasks[&team][0].title, "ship it", "so does the task");
}

#[test]
fn a_demoted_writers_items_are_re_signed_without_a_rotation() {
    let fake = Fake::default();
    let (oa, ma) = (user(&fake), user(&fake));
    let (owner, member) = (oa.id, ma.id);
    let team = Uuid::new_v4();
    fake.0.lock().unwrap().teams.insert(
        team,
        (
            "T".into(),
            vec![(owner, "owner".into()), (member, "manager".into())],
        ),
    );
    let mut o = device(&fake, &oa);
    let mut m = device(&fake, &ma);
    cycle(&mut o, &[]);
    cycle(&mut m, &[]);
    cycle(&mut o, &[]);
    let snippet = share_snippet(team, "by the member");
    cycle_writing(&mut m, std::slice::from_ref(&snippet));
    cycle(&mut o, &[]); // the owner verifies it while the member may still write

    // Down to Member: still reads settings (so nothing rotates) but may no
    // longer write them.
    fake.0.lock().unwrap().teams.get_mut(&team).unwrap().1[1].1 = "member".into();
    let out = cycle(&mut o, &[]);
    assert!(
        out.notes
            .iter()
            .any(|n| n == "Re-sealed 1 team item under the current key"),
        "{:?}",
        out.notes
    );
    let w = fake.0.lock().unwrap();
    assert_eq!(
        w.items.iter().find(|i| i.id == snippet.id).unwrap().author,
        owner
    );
    drop(w);
    let out = cycle(&mut device(&fake, &oa), &[]);
    assert_eq!(
        out.teams[0].items["snippets"].len(),
        1,
        "a new device reads it"
    );
}

#[test]
fn a_late_joiner_after_a_rotation_reads_items_from_before_it() {
    let fake = Fake::default();
    let (oa, ma) = (user(&fake), user(&fake));
    let (owner, member) = (oa.id, ma.id);
    let team = Uuid::new_v4();
    fake.0.lock().unwrap().teams.insert(
        team,
        (
            "T".into(),
            vec![(owner, "owner".into()), (member, "member".into())],
        ),
    );
    let mut o = device(&fake, &oa);
    cycle(&mut o, &[]);
    let old = share_snippet(team, "from generation 1");
    cycle_writing(&mut o, std::slice::from_ref(&old));

    // The member leaves; the owner rotates and re-seals.
    {
        let mut w = fake.0.lock().unwrap();
        w.teams
            .get_mut(&team)
            .unwrap()
            .1
            .retain(|(u, _)| *u != member);
        for s in w.scopes.iter_mut().filter(|s| s.2 == Some(team)) {
            s.4 = true;
        }
    }
    cycle(&mut o, &[]);

    // Someone joins and only ever gets generation 2.
    let la = user(&fake);
    fake.0
        .lock()
        .unwrap()
        .teams
        .get_mut(&team)
        .unwrap()
        .1
        .push((la.id, "member".into()));
    let mut l = device(&fake, &la);
    cycle(&mut l, &[]);
    approve_waiting(&mut o); // grants the joiner's keys
    let out = cycle(&mut l, &[]);
    assert_eq!(
        out.teams[0].items["snippets"].len(),
        1,
        "the older item is readable"
    );
}

/// A team with an owner whose device has synced once, plus that device.
fn team_with_owner(fake: &Fake) -> (Uuid, Account, Dev) {
    let oa = user(fake);
    let team = Uuid::new_v4();
    fake.0
        .lock()
        .unwrap()
        .teams
        .insert(team, ("T".into(), vec![(oa.id, "owner".into())]));
    let mut o = device(fake, &oa);
    cycle(&mut o, &[]);
    (team, oa, o)
}

#[test]
fn a_member_the_server_slips_in_gets_no_key_even_through_a_rotation() {
    let fake = Fake::default();
    let (team, _oa, mut o) = team_with_owner(&fake);
    cycle_writing(&mut o, &[share_snippet(team, "secret")]);

    // A compromised server lists someone the owner never invited, then asks
    // for new keys (the flag is the server's to set).
    let ghost = user(&fake);
    join(&fake, team, &ghost, "admin");
    require_rotation(&fake, team);
    let out = cycle(&mut o, &[]);
    assert!(
        out.notes
            .iter()
            .any(|n| n.starts_with("Rotated a team key"))
    );
    assert_eq!(
        grants_for(&fake, ghost.id),
        0,
        "the new key went to nobody else"
    );
    assert_eq!(out.teams[0].approvals.len(), 1);
    assert!(out.teams[0].approvals[0].manager);
    let mut g = device(&fake, &ghost);
    let seen = cycle(&mut g, &[]);
    assert!(seen.teams[0].waiting_for_keys);
    assert!(seen.teams[0].items.is_empty());

    // Declining settles it: no key, and no more questions.
    decide_all(&mut o, &out, false);
    let out = cycle(&mut o, &[]);
    assert_eq!(grants_for(&fake, ghost.id), 0);
    assert!(out.notes.is_empty(), "{:?}", out.notes);
    assert!(
        out.teams[0].approvals[0].declined,
        "listed, so it can be undone"
    );
    require_rotation(&fake, team);
    cycle(&mut o, &[]);
    assert_eq!(grants_for(&fake, ghost.id), 0);

    // Changing one's mind later works.
    let out = cycle(&mut o, &[]);
    decide_all(&mut o, &out, true);
    cycle(&mut o, &[]);
    assert!(grants_for(&fake, ghost.id) > 0);
}

#[test]
fn a_member_whose_keys_were_swapped_is_not_trusted() {
    let fake = Fake::default();
    let (team, _oa, mut o) = team_with_owner(&fake);
    let ma = user(&fake);
    join(&fake, team, &ma, "member");
    let asked = cycle(&mut o, &[]);
    decide_all(&mut o, &asked, true);
    cycle(&mut o, &[]);
    let had = grants_for(&fake, ma.id);
    assert!(had > 0);

    // The server swaps the member's published keys for ones it holds.
    let theirs = crypto::create_account().unwrap();
    fake.0.lock().unwrap().users.insert(
        ma.id,
        (
            theirs.bundle.enc_pub.clone(),
            theirs.bundle.sign_pub.clone(),
        ),
    );
    require_rotation(&fake, team);
    let out = cycle(&mut o, &[]);
    assert_eq!(
        grants_for(&fake, ma.id),
        had,
        "nothing wrapped to the new keys"
    );
    let a = &out.teams[0].approvals[0];
    assert!(a.keys_changed);
    assert_eq!(a.fingerprint, theirs.keys.fingerprint());
    assert!(
        out.notes
            .iter()
            .any(|n| n.contains("encryption key in T changed"))
    );

    // An answer given for the keys shown earlier doesn't cover the new ones.
    decide_all(&mut o, &asked, true);
    let out = cycle(&mut o, &[]);
    assert_eq!(grants_for(&fake, ma.id), had);
    assert_eq!(out.teams[0].approvals.len(), 1);
}

#[test]
fn a_key_from_a_manager_nobody_approved_is_not_used() {
    let fake = Fake::default();
    let (team, _oa, mut o) = team_with_owner(&fake);
    let ma = user(&fake);
    join(&fake, team, &ma, "member");
    approve_waiting(&mut o);
    let mut m = device(&fake, &ma);
    let task = Task::new("before", Some(ma.id), 1);
    m.team_tasks.insert(team, vec![task.clone()]);
    cycle(&mut m, &[]);
    cycle(&mut o, &[]);
    assert_eq!(o.team_tasks[&team].len(), 1);

    // A compromised server adds an admin of its own, who replaces the team's
    // keys with ones it knows and hands them to everyone.
    let ghost = user(&fake);
    join(&fake, team, &ghost, "admin");
    require_rotation(&fake, team);
    let mut g = device(&fake, &ghost);
    let out = cycle(&mut g, &[]);
    assert!(
        out.notes
            .iter()
            .any(|n| n.starts_with("Rotated a team key"))
    );
    assert!(
        grants_for(&fake, ma.id) > 3,
        "the ghost granted its key to the member"
    );

    // Neither the member nor the owner takes that key, so nothing of theirs
    // is written (or re-sealed) under it.
    let puts = fake.0.lock().unwrap().puts;
    m.team_tasks
        .get_mut(&team)
        .unwrap()
        .push(Task::new("after", Some(ma.id), 2));
    let out = cycle_any(&mut m, &[]);
    assert!(out.teams[0].waiting_for_keys);
    assert!(out.notes.iter().any(|n| n.contains("now manages T's keys")));
    assert_eq!(out.teams[0].approvals.len(), 1);
    assert!(out.teams[0].approvals[0].manager);
    let out = cycle_any(&mut o, &[]);
    assert!(out.teams[0].waiting_for_keys);
    assert!(out.notes.iter().any(|n| n.contains("joined T")));
    assert_eq!(
        fake.0.lock().unwrap().puts,
        puts,
        "nothing written under the ghost's key"
    );

    // If the admin is real, approving them makes their key usable.
    decide_all(&mut m, &out, true);
    let out = cycle(&mut m, &[]);
    assert!(!out.teams[0].waiting_for_keys);
    assert!(fake.0.lock().unwrap().puts > puts);
}

#[test]
fn a_new_device_trusts_the_members_it_finds_but_not_those_still_waiting() {
    let fake = Fake::default();
    let (team, oa, mut o) = team_with_owner(&fake);
    let ma = user(&fake);
    join(&fake, team, &ma, "member");
    approve_waiting(&mut o);
    // Someone joins while no admin is looking.
    let la = user(&fake);
    join(&fake, team, &la, "member");

    // The owner's second computer: first sight of the team.
    let mut o2 = device(&fake, &oa);
    let out = cycle(&mut o2, &[]);
    let waiting: Vec<Uuid> = out.teams[0].approvals.iter().map(|a| a.user_id).collect();
    assert_eq!(
        waiting,
        vec![la.id],
        "the keyed member is trusted, the newcomer isn't"
    );
    assert_eq!(grants_for(&fake, la.id), 0);

    // A member's own first sight trusts the managers already there.
    let mut m = device(&fake, &ma);
    let out = cycle(&mut m, &[]);
    assert!(out.teams[0].approvals.is_empty());
    assert!(!out.teams[0].waiting_for_keys);
}

#[test]
fn a_team_the_server_hides_for_a_while_does_not_start_trust_over() {
    let fake = Fake::default();
    let (team, oa, mut o) = team_with_owner(&fake);

    // The server stops listing the team for this user, then lists it again
    // with someone new in it. That mustn't count as a first sight.
    let members = std::mem::take(&mut fake.0.lock().unwrap().teams.get_mut(&team).unwrap().1);
    let out = cycle(&mut o, &[]);
    assert!(out.teams.is_empty());
    fake.0.lock().unwrap().teams.get_mut(&team).unwrap().1 = members;
    let ghost = user(&fake);
    join(&fake, team, &ghost, "member");
    require_rotation(&fake, team);
    let out = cycle(&mut o, &[]);
    assert_eq!(out.teams[0].approvals.len(), 1);
    assert_eq!(grants_for(&fake, ghost.id), 0);
    assert!(
        grants_for(&fake, oa.id) > 3,
        "the owner still rotated for themselves"
    );
}

#[test]
fn someone_who_leaves_and_comes_back_is_asked_about_again() {
    let fake = Fake::default();
    let (team, _oa, mut o) = team_with_owner(&fake);
    let ma = user(&fake);
    join(&fake, team, &ma, "member");
    approve_waiting(&mut o);
    let had = grants_for(&fake, ma.id);

    fake.0
        .lock()
        .unwrap()
        .teams
        .get_mut(&team)
        .unwrap()
        .1
        .retain(|(u, _)| *u != ma.id);
    require_rotation(&fake, team);
    cycle(&mut o, &[]);
    join(&fake, team, &ma, "member");
    let out = cycle(&mut o, &[]);
    assert_eq!(out.teams[0].approvals.len(), 1);
    assert_eq!(
        grants_for(&fake, ma.id),
        had,
        "no key for the new generation yet"
    );
}

#[test]
fn a_refused_re_seal_is_not_retried_every_cycle() {
    let fake = Fake::default();
    let (oa, aa, xa) = (user(&fake), user(&fake), user(&fake));
    let (owner, assignee, leaver) = (oa.id, aa.id, xa.id);
    let team = Uuid::new_v4();
    fake.0.lock().unwrap().teams.insert(
        team,
        (
            "T".into(),
            vec![
                (owner, "owner".into()),
                (assignee, "assignee".into()),
                (leaver, "member".into()),
            ],
        ),
    );
    let mut o = device(&fake, &oa);
    let mut a = device(&fake, &aa);
    cycle(&mut o, &[]);
    cycle(&mut a, &[]);
    cycle(&mut o, &[]);
    let mut task = Task::new("theirs for now", Some(owner), 1);
    task.assignee = Some(assignee);
    o.team_tasks.insert(team, vec![task.clone()]);
    cycle(&mut o, &[]);
    cycle(&mut a, &[]);
    assert_eq!(a.team_tasks[&team].len(), 1);

    // Reassigned away: the assignee's copy freezes at a version they can no
    // longer see. Then someone leaves and the keys rotate.
    o.team_tasks.get_mut(&team).unwrap()[0].assignee = Some(owner);
    cycle(&mut o, &[]);
    {
        let mut w = fake.0.lock().unwrap();
        w.teams
            .get_mut(&team)
            .unwrap()
            .1
            .retain(|(u, _)| *u != leaver);
        for s in w.scopes.iter_mut().filter(|s| s.2 == Some(team)) {
            s.4 = true;
        }
    }
    cycle(&mut o, &[]); // rotates, and re-seals the task it can see

    let puts = |f: &Fake| f.0.lock().unwrap().puts;
    let before = puts(&fake);
    cycle(&mut a, &[]);
    assert_eq!(
        puts(&fake),
        before + 1,
        "tries to re-seal its stale copy once"
    );
    let before = puts(&fake);
    cycle(&mut a, &[]);
    cycle(&mut a, &[]);
    assert_eq!(puts(&fake), before, "and doesn't ask again");
}

fn share_snippet(team: Uuid, name: &str) -> muxel_cloud::engine::TeamSettingWrite {
    muxel_cloud::engine::TeamSettingWrite {
        team,
        collection: muxel_core::cloud::items::Collection::Snippets,
        id: Uuid::new_v4(),
        data: Some(json!({"name": name, "text": "make deploy"})),
    }
}

#[test]
fn a_cycle_cut_short_settles_only_the_shares_that_went_out() {
    let fake = Fake::default();
    let (team, _owner, mut o) = team_with_owner(&fake);
    cycle(&mut o, &[]);
    let writes = [share_snippet(team, "one"), share_snippet(team, "two")];
    {
        let mut w = fake.0.lock().unwrap();
        w.cancel_after_puts = Some(w.puts + 1);
    }
    let cloud = CloudSettings {
        enabled: true,
        ..Default::default()
    };
    let engine = Engine {
        client: &o.client,
        session: &o.session,
    };
    let input = Input {
        cloud: &cloud,
        settings: &o.settings,
        projects: &[],
        personal_tasks: &o.personal_tasks,
        team_tasks: &o.team_tasks,
        team_setting_writes: &writes,
        member_decisions: &[],
        presence: &[],
        task_deletions: &[],
        recheck_workflows: false,
        now_ms: 1_700_000_000_000,
    };
    let out = engine.cycle(&input, &mut o.state).expect("cycle");
    assert_eq!(
        o.state.shares_settled,
        vec![0],
        "only the first share reached the server: {:?}",
        out.errors
    );
    let w = fake.0.lock().unwrap();
    assert!(w.items.iter().any(|i| i.id == writes[0].id));
    assert!(!w.items.iter().any(|i| i.id == writes[1].id));
}

// ---------------------------------------------------------------------------
// Workflows: the `workflows` collection through the engine, items from a newer
// muxel, a server that doesn't take the collection, and categories switched on
// later.
// ---------------------------------------------------------------------------

/// The wall clock every cycle here runs at.
const NOW_MS: u64 = 1_700_000_000_000;
/// Later than anything this file's devices stamp: how a newer muxel's device
/// writes, so its items are newer than anything the others hold.
const LATER_MS: u64 = 1_800_000_000_000;
const PROJECT_KEY: &str = "git:github.com/o/widgets";

fn cloud_on() -> CloudSettings {
    CloudSettings {
        enabled: true,
        ..Default::default()
    }
}

/// [`cycle`] for a device with its own projects and sync settings. Replays what
/// came in onto the live settings, as the app does; any error fails the test.
fn cycle_with(d: &mut Dev, cloud: &CloudSettings, projects: &[(Uuid, String)]) -> Output {
    let engine = Engine {
        client: &d.client,
        session: &d.session,
    };
    let input = Input {
        cloud,
        settings: &d.settings,
        projects,
        personal_tasks: &d.personal_tasks,
        team_tasks: &d.team_tasks,
        team_setting_writes: &[],
        member_decisions: &[],
        presence: &[],
        task_deletions: &[],
        recheck_workflows: d.recheck_workflows,
        now_ms: NOW_MS,
    };
    let out = engine.cycle(&input, &mut d.state).expect("cycle");
    muxel_cloud::engine::apply_deltas(&mut d.settings, &out.settings_changes, projects, &d.state);
    assert!(out.errors.is_empty(), "errors: {:?}", out.errors);
    out
}

fn puts(fake: &Fake) -> usize {
    fake.0.lock().unwrap().puts
}

/// The collections written so far, with whether each write was a deletion.
fn put_log(fake: &Fake) -> Vec<(String, bool)> {
    fake.0.lock().unwrap().put_log.clone()
}

/// The cursor of the last `GET /changes`.
fn last_cursor(fake: &Fake) -> u64 {
    *fake.0.lock().unwrap().change_cursors.last().unwrap()
}

/// What the server holds for an item: version, deleted, envelope.
fn server_item(fake: &Fake, id: Uuid) -> Option<(u64, bool, String)> {
    let w = fake.0.lock().unwrap();
    let i = w.items.iter().find(|i| i.id == id)?;
    Some((i.version, i.deleted, i.envelope.clone()))
}

fn personal_scope(d: &Dev) -> Uuid {
    d.client
        .scopes()
        .unwrap()
        .into_iter()
        .find(|s| s.kind == ScopeKind::Personal)
        .expect("a personal scope")
        .id
}

/// What `d` has recorded for a personal-scope item.
fn recorded(d: &Dev, c: Collection, id: Uuid) -> Option<ItemState> {
    d.state
        .sync
        .scopes
        .get(&personal_scope(d))
        .and_then(|s| s.get(c, id))
        .cloned()
}

/// Whether `d` holds an item back as too new.
fn marked_too_new(d: &Dev, c: Collection, id: Uuid) -> bool {
    d.state
        .sync
        .scopes
        .get(&personal_scope(d))
        .is_some_and(|s| s.too_new.contains(&item_key(c, id)))
}

/// Write an item as another device of the account would, bypassing the engine:
/// sealed and signed with the account's keys and put to the server over the
/// ordinary client. This is how an item from a newer muxel gets onto the
/// server, since this build never writes one. `data` of `None` is a deletion.
/// Returns the item's new version.
fn write_raw(
    fake: &Fake,
    writer: &Dev,
    collection: &str,
    id: Uuid,
    data: Option<Value>,
    wall_ms: u64,
) -> u64 {
    let scope = personal_scope(writer);
    let grant = writer
        .client
        .keys()
        .unwrap()
        .into_iter()
        .filter(|g| g.scope_id == scope)
        .max_by_key(|g| g.generation)
        .expect("a key for the personal scope");
    let key = crypto::open_grant(
        &writer.session.keys,
        writer.session.user,
        scope,
        grant.generation,
        &crypto::WireGrant {
            wrapped_key: grant.wrapped_key.clone(),
            signature: grant.signature.clone(),
        },
        &writer.session.keys.sign_pub(),
    )
    .unwrap();
    let hlc = Hlc {
        wall_ms,
        counter: 0,
        device: writer.session.device,
    };
    let deleted = data.is_none();
    let plain = serde_json::to_vec(&json!({"hlc": hlc, "kind": collection, "data": data})).unwrap();
    let envelope = crypto::seal_item(
        crypto::ItemAddr {
            scope,
            collection,
            item: id,
        },
        grant.generation,
        &key,
        &plain,
        &writer.session.keys,
        crypto::Author {
            user: writer.session.user,
            device: writer.session.device,
        },
        None,
    )
    .unwrap();
    let envelope = B64.encode(serde_json::to_vec(&envelope).unwrap());
    let base_version = fake
        .0
        .lock()
        .unwrap()
        .items
        .iter()
        .find(|i| i.scope == scope && i.id == id && i.collection == collection)
        .map_or(0, |i| i.version);
    writer
        .client
        .put_item(
            scope,
            collection,
            id,
            &ItemWrite {
                base_version,
                envelope: &envelope,
                deleted,
                assignee: None,
            },
        )
        .unwrap()
        .version
}

fn preset_named(s: &Settings, name: &str) -> Uuid {
    s.presets.iter().find(|p| p.name == name).unwrap().id
}

/// An account with two devices that have each other's workflow's project (under
/// different ids) and presets (likewise), and a third that only writes what a
/// newer muxel would. Device A has an enabled workflow that nobody has synced.
struct Pair {
    fake: Fake,
    a: Dev,
    b: Dev,
    /// Writes raw items; never runs a cycle.
    newer: Dev,
    proj_a: Vec<(Uuid, String)>,
    proj_b: Vec<(Uuid, String)>,
    id: Uuid,
}

const PROJECT_A: Uuid = Uuid::from_u128(0xa0);
const PROJECT_B: Uuid = Uuid::from_u128(0xb0);
const REVIEW_ID: Uuid = Uuid::from_u128(0xa1);

fn workflow_pair() -> Pair {
    let fake = Fake::default();
    let acct = user(&fake);
    let mut a = device(&fake, &acct);
    let b = device(&fake, &acct);
    let newer = device(&fake, &acct);
    let mut w = Workflow::new("Nightly fixer", PROJECT_A);
    w.id = Uuid::from_u128(0x77);
    w.project_name = "Widgets".into();
    w.prompt = "Fix the flaky test.".into();
    w.author = StepAgent {
        preset_id: Some(preset_named(&a.settings, "Claude")),
        model: Some("opus".into()),
        auto_mode_presses: 2,
        ..StepAgent::default()
    };
    w.reviews = vec![ReviewStep {
        id: REVIEW_ID,
        name: "Codex pass".into(),
        agent: StepAgent {
            preset_id: Some(preset_named(&a.settings, "Codex")),
            effort: Some("high".into()),
            ..StepAgent::default()
        },
        prompt: "Review the diff.".into(),
    }];
    w.max_fix_rounds = 2;
    w.enabled = true;
    let id = w.id;
    a.settings.workflows.push(w);
    Pair {
        fake,
        a,
        b,
        newer,
        proj_a: vec![(PROJECT_A, PROJECT_KEY.into())],
        proj_b: vec![(PROJECT_B, PROJECT_KEY.into())],
        id,
    }
}

impl Pair {
    fn run_a(&mut self) -> Output {
        cycle_with(&mut self.a, &cloud_on(), &self.proj_a)
    }
    fn run_b(&mut self) -> Output {
        cycle_with(&mut self.b, &cloud_on(), &self.proj_b)
    }
    fn on_b(&self) -> &Workflow {
        &self.b.settings.workflows[0]
    }
    fn puts(&self) -> usize {
        puts(&self.fake)
    }
    /// The workflow as a newer muxel writes it: a version this build doesn't read.
    fn write_newer(&self, wall_ms: u64) -> u64 {
        let item = json!({
            "v": 2,
            "name": "From the future",
            "project_key": PROJECT_KEY,
            "schedule": "weekly on fridays",
            "reviews": {"not": "a list"},
        });
        write_raw(
            &self.fake,
            &self.newer,
            "workflows",
            self.id,
            Some(item),
            wall_ms,
        )
    }
}

const ARRIVED_OFF: &str = "Synced workflow \u{201c}Nightly fixer\u{201d} arrived switched off";
const SWITCHED_OFF: &str = "Synced workflow \u{201c}Nightly fixer\u{201d} was switched off because its update changes where or how it runs here. It can be switched back on after a look.";
const NEWER_AND_OFF: &str = "Synced workflow \u{201c}From the future\u{201d} was changed by a newer muxel and switched off here. Update muxel to use it.";
const NEWER: &str = "Synced workflow \u{201c}From the future\u{201d} was changed by a newer muxel. Update muxel to use it.";

fn count(notes: &[String], note: &str) -> usize {
    notes.iter().filter(|n| *n == note).count()
}

#[test]
fn a_workflow_reaches_the_other_device_off_and_settles() {
    let mut p = workflow_pair();
    let (claude_a, codex_a) = (
        preset_named(&p.a.settings, "Claude"),
        preset_named(&p.a.settings, "Codex"),
    );
    let (claude_b, codex_b) = (
        preset_named(&p.b.settings, "Claude"),
        preset_named(&p.b.settings, "Codex"),
    );
    assert!(
        claude_a != claude_b && codex_a != codex_b,
        "ids are per device"
    );

    p.run_a();
    let out = p.run_b();
    assert_eq!(count(&out.notes, ARRIVED_OFF), 1, "{:?}", out.notes);

    let got = p.on_b();
    assert!(!got.enabled, "a pulled workflow arrives off");
    assert_eq!(got.id, p.id);
    assert_eq!(got.project_id, PROJECT_B, "the project under the same key");
    assert_eq!(got.project_key, None);
    assert_eq!(got.author.preset_id, Some(claude_b));
    assert_eq!(got.author.preset_name, None);
    assert_eq!(got.author.model.as_deref(), Some("opus"));
    assert_eq!(got.author.auto_mode_presses, 2);
    assert_eq!(got.reviews.len(), 1);
    assert_eq!(got.reviews[0].id, REVIEW_ID);
    assert_eq!(got.reviews[0].agent.preset_id, Some(codex_b));
    assert_eq!(got.reviews[0].agent.effort.as_deref(), Some("high"));
    assert_eq!(got.prompt, "Fix the flaky test.");
    assert_eq!(got.max_fix_rounds, 2);
    // A's own copy is untouched, on its own ids.
    let mine = &p.a.settings.workflows[0];
    assert!(mine.enabled);
    assert_eq!(mine.author.preset_id, Some(claude_a));
    assert_eq!(mine.project_id, PROJECT_A);

    // Settled: nothing is written by either device, however often they run
    // (an item that hashed differently after a round trip would be re-sent).
    let before = p.puts();
    for _ in 0..3 {
        let a = p.run_a();
        let b = p.run_b();
        assert!(a.notes.is_empty() && b.notes.is_empty());
    }
    assert_eq!(p.puts(), before, "steady state writes nothing");
    assert_eq!(
        put_log(&p.fake)
            .iter()
            .filter(|(c, _)| c == "workflows")
            .count(),
        1,
        "the one write is A's"
    );
    assert!(!p.on_b().enabled);
}

#[test]
fn an_edit_keeps_a_workflow_on_and_a_wider_reach_switches_it_off_once() {
    let mut p = workflow_pair();
    p.run_a();
    p.run_b();
    // B's user looks it over and switches it on. That is B's alone.
    p.b.settings.workflows[0].enabled = true;
    let before = p.puts();
    assert!(p.run_b().notes.is_empty());
    assert_eq!(p.puts(), before);

    // A edits the prompt: B gets it and stays on.
    p.a.settings.workflows[0].prompt = "Fix the flaky test, then the slow one.".into();
    p.run_a();
    let out = p.run_b();
    assert_eq!(p.on_b().prompt, "Fix the flaky test, then the slow one.");
    assert!(p.on_b().enabled, "a prompt edit doesn't switch it off");
    assert!(out.notes.is_empty(), "{:?}", out.notes);

    // A has it run in the project folder itself: B gets that, and is switched
    // off, with a note.
    p.a.settings.workflows[0].isolation = Isolation::InPlace;
    p.run_a();
    let out = p.run_b();
    assert_eq!(p.on_b().isolation, Isolation::InPlace);
    assert!(!p.on_b().enabled, "it now runs somewhere else");
    assert_eq!(count(&out.notes, SWITCHED_OFF), 1, "{:?}", out.notes);
    assert_eq!(out.notes.len(), 1, "{:?}", out.notes);

    // The note comes once, and B writes nothing back.
    let before = p.puts();
    for _ in 0..3 {
        assert!(p.run_a().notes.is_empty());
        assert!(p.run_b().notes.is_empty());
    }
    assert_eq!(p.puts(), before);
    assert!(!p.on_b().enabled);
    // After a look B switches it back on, and it stays on.
    p.b.settings.workflows[0].enabled = true;
    p.run_b();
    p.run_a();
    p.run_b();
    assert!(p.on_b().enabled);
    assert!(p.a.settings.workflows[0].enabled, "A never lost its own");
}

#[test]
fn a_deleted_workflow_is_deleted_on_the_other_device_and_stays_deleted() {
    let mut p = workflow_pair();
    p.run_a();
    p.run_b();
    p.b.settings.workflows[0].enabled = true;
    p.run_b();
    assert_eq!(p.b.settings.workflows.len(), 1);

    p.a.settings.workflows.clear();
    p.run_a();
    assert!(
        put_log(&p.fake).contains(&("workflows".to_string(), true)),
        "A sent a deletion"
    );
    p.run_b();
    assert!(
        p.b.settings.workflows.is_empty(),
        "the deletion reached B's live settings, even though B's copy was on"
    );

    // And it isn't brought back or sent again.
    let before = p.puts();
    for _ in 0..3 {
        p.run_b();
        p.run_a();
    }
    assert!(p.b.settings.workflows.is_empty() && p.a.settings.workflows.is_empty());
    assert_eq!(p.puts(), before);
    let (_, deleted, _) = server_item(&p.fake, p.id).unwrap();
    assert!(deleted, "the server keeps the tombstone");
}

#[test]
fn a_preset_this_device_lacks_is_kept_by_name_and_not_erased_for_the_others() {
    let mut p = workflow_pair();
    let codex_a = preset_named(&p.a.settings, "Codex");
    // B has no Codex.
    p.b.settings.presets.retain(|x| x.name != "Codex");
    p.run_a();
    p.run_b();
    let step = &p.on_b().reviews[0].agent;
    assert_eq!(
        step.preset_id,
        Some(Uuid::nil()),
        "it resolves to nothing here"
    );
    assert_eq!(
        step.preset_name.as_deref(),
        Some("Codex"),
        "but keeps its name"
    );
    assert!(!p.on_b().enabled);

    // B changes something that has nothing to do with the step.
    p.b.settings.workflows[0].prompt = "Tidy up instead.".into();
    p.run_b();
    p.run_a();
    let mine = &p.a.settings.workflows[0];
    assert_eq!(mine.prompt, "Tidy up instead.", "the change arrived");
    assert_eq!(
        mine.reviews[0].agent.preset_id,
        Some(codex_a),
        "and Codex is still Codex on A"
    );
    assert_eq!(mine.reviews[0].agent.preset_name, None);
    assert!(mine.enabled, "nothing about where or how it runs changed");

    // Settled, and still named on B after a round trip.
    let before = p.puts();
    p.run_b();
    p.run_a();
    p.run_b();
    assert_eq!(p.puts(), before);
    assert_eq!(
        p.on_b().reviews[0].agent.preset_name.as_deref(),
        Some("Codex")
    );
}

#[test]
fn a_newer_workflow_is_never_added_and_never_tombstoned() {
    let mut p = workflow_pair();
    p.run_b();
    p.write_newer(LATER_MS);
    let held = server_item(&p.fake, p.id).unwrap();
    let before = p.puts();

    let mut notes = Vec::new();
    for _ in 0..4 {
        notes.extend(p.run_b().notes);
    }
    assert!(p.b.settings.workflows.is_empty(), "nothing was added");
    assert_eq!(
        notes,
        vec![NEWER.to_string()],
        "one note for the event, not one per cycle"
    );
    assert_eq!(p.puts(), before, "nothing was written");
    assert!(
        !put_log(&p.fake).contains(&("workflows".to_string(), true)),
        "no tombstone"
    );
    assert_eq!(server_item(&p.fake, p.id).unwrap(), held);
    assert!(marked_too_new(&p.b, Collection::Workflows, p.id));
    assert_eq!(recorded(&p.b, Collection::Workflows, p.id), None);

    // Having it on the server doesn't stop B's other items from syncing.
    p.b.settings.snippets[0].text = "changed on B".into();
    p.run_b();
    assert_eq!(p.puts(), before + 1);
    assert_eq!(server_item(&p.fake, p.id).unwrap(), held);
}

#[test]
fn a_workflow_changed_by_a_newer_muxel_is_switched_off_and_never_overwritten() {
    let mut p = workflow_pair();
    p.run_a();
    p.run_b();
    p.b.settings.workflows[0].enabled = true;
    p.run_b();
    let before_copy = p.on_b().clone();
    let before_state = recorded(&p.b, Collection::Workflows, p.id);
    assert!(before_state.is_some());

    p.write_newer(LATER_MS);
    let held = server_item(&p.fake, p.id).unwrap();
    let before = p.puts();

    let mut notes = p.run_b().notes;
    assert!(!p.on_b().enabled, "switched off");
    let mut expect = before_copy.clone();
    expect.enabled = false;
    assert_eq!(
        *p.on_b(),
        expect,
        "and nothing else changed: it isn't converted"
    );
    for _ in 0..3 {
        notes.extend(p.run_b().notes);
    }
    assert_eq!(notes, vec![NEWER_AND_OFF.to_string()], "the note, once");
    assert_eq!(
        recorded(&p.b, Collection::Workflows, p.id),
        before_state,
        "nothing is recorded for it"
    );
    assert!(marked_too_new(&p.b, Collection::Workflows, p.id));

    // A local edit of that copy is not pushed over the newer item…
    p.b.settings.workflows[0].prompt = "edited on B".into();
    for _ in 0..3 {
        assert!(p.run_b().notes.is_empty());
    }
    assert_eq!(p.puts(), before);
    assert_eq!(server_item(&p.fake, p.id).unwrap(), held);
    // …and neither is deleting it here.
    p.b.settings.workflows.clear();
    for _ in 0..3 {
        p.run_b();
    }
    assert_eq!(p.puts(), before);
    assert_eq!(server_item(&p.fake, p.id).unwrap(), held);
    assert!(!put_log(&p.fake).contains(&("workflows".to_string(), true)));

    // A device that hasn't seen it yet gets the same treatment.
    let out = p.run_a();
    assert_eq!(out.notes, vec![NEWER_AND_OFF.to_string()]);
    assert!(!p.a.settings.workflows[0].enabled);
    p.a.settings.workflows[0].prompt = "edited on A".into();
    p.run_a();
    p.run_a();
    assert_eq!(p.puts(), before);
    assert_eq!(server_item(&p.fake, p.id).unwrap(), held);
}

#[test]
fn an_edit_made_before_a_newer_item_arrives_is_not_pushed_over_it_either() {
    let mut p = workflow_pair();
    p.run_a();
    p.run_b();
    p.b.settings.workflows[0].enabled = true;
    p.run_b();
    // B's user edits the workflow; before B's next cycle a newer muxel
    // changes it elsewhere.
    p.b.settings.workflows[0].prompt = "edited on B first".into();
    p.write_newer(LATER_MS);
    let held = server_item(&p.fake, p.id).unwrap();
    let before = p.puts();

    let mut notes = p.run_b().notes;
    for _ in 0..3 {
        notes.extend(p.run_b().notes);
    }
    assert_eq!(
        p.puts(),
        before,
        "the edit was not pushed over the newer item"
    );
    assert_eq!(server_item(&p.fake, p.id).unwrap(), held);
    assert!(marked_too_new(&p.b, Collection::Workflows, p.id));
    assert_eq!(notes, vec![NEWER_AND_OFF.to_string()]);
    assert!(!p.on_b().enabled, "it is off here too");
    assert_eq!(
        p.on_b().prompt,
        "edited on B first",
        "the edit stays on this computer"
    );
}

#[test]
fn a_workflow_that_arrives_readable_again_is_applied_and_syncs_normally() {
    let mut p = workflow_pair();
    p.run_a();
    p.run_b();
    p.b.settings.workflows[0].enabled = true;
    p.run_b();
    p.write_newer(LATER_MS);
    p.run_b();
    assert!(marked_too_new(&p.b, Collection::Workflows, p.id));
    assert!(!p.on_b().enabled);

    // The same item, written again in a version this muxel reads.
    let readable = json!({
        "v": 1,
        "name": "Nightly fixer",
        "project_key": PROJECT_KEY,
        "prompt": "Back in a form this muxel reads.",
        "author": {"preset_name": "Claude", "auto_mode_presses": 0},
        "reviews": [],
    });
    write_raw(
        &p.fake,
        &p.newer,
        "workflows",
        p.id,
        Some(readable),
        LATER_MS + 1_000,
    );
    let out = p.run_b();
    assert_eq!(p.on_b().prompt, "Back in a form this muxel reads.");
    assert!(p.on_b().reviews.is_empty(), "it is read as it is now");
    assert!(!p.on_b().enabled, "it was switched off, and stays off");
    assert!(out.notes.is_empty(), "{:?}", out.notes);
    assert!(!marked_too_new(&p.b, Collection::Workflows, p.id));
    assert!(recorded(&p.b, Collection::Workflows, p.id).is_some_and(|s| s.version == 3));

    // Normal syncing again: B's edit is pushed, and A gets it.
    let before = p.puts();
    p.b.settings.workflows[0].prompt = "Edited on B afterwards.".into();
    p.run_b();
    assert_eq!(p.puts(), before + 1, "B's edit goes out");
    p.run_a();
    assert_eq!(p.a.settings.workflows[0].prompt, "Edited on B afterwards.");
    let after = p.puts();
    p.run_b();
    p.run_a();
    assert_eq!(p.puts(), after, "and settles");
}

#[test]
fn a_collection_the_server_does_not_list_is_held_back_without_an_error() {
    let mut p = workflow_pair();
    const ALL: [&str; 9] = [
        "runners",
        "loops",
        "snippets",
        "hosts",
        "identities",
        "appearance",
        "keybindings",
        "tasks",
        "workflows",
    ];
    let listing = |skip: &[&str]| -> Vec<String> {
        ALL.iter()
            .filter(|c| !skip.contains(c))
            .map(|c| c.to_string())
            .collect()
    };
    let list = |p: &Pair, names: Vec<String>| p.fake.0.lock().unwrap().personal_collections = names;
    let wrote = |p: &Pair, collection: &str| {
        put_log(&p.fake)
            .iter()
            .filter(|(c, _)| c == collection)
            .count()
    };

    // The personal scope exists (a device that has just created it hasn't been
    // told what the server takes), then the server lists all but workflows.
    p.run_b();
    list(&p, listing(&["workflows"]));
    p.a.settings.snippets[0].text = "changed on A".into();
    let out = p.run_a(); // an error here fails the test
    assert_eq!(out.unsupported, vec![Collection::Workflows]);
    assert_eq!(wrote(&p, "workflows"), 0, "no workflows write was made");
    assert!(wrote(&p, "snippets") > 0, "the others still sync");
    assert!(out.notes.is_empty());
    let out = p.run_a();
    assert_eq!(
        out.unsupported,
        vec![Collection::Workflows],
        "still held back"
    );
    assert_eq!(wrote(&p, "workflows"), 0);
    p.run_b();
    assert!(
        p.b.settings
            .snippets
            .iter()
            .any(|s| s.text == "changed on A")
    );
    assert!(p.b.settings.workflows.is_empty());
    assert!(p.run_b().unsupported.is_empty(), "B had nothing to send");

    // The server doesn't say: it is pushed as it always was.
    list(&p, Vec::new());
    let out = p.run_a();
    assert!(out.unsupported.is_empty());
    assert_eq!(wrote(&p, "workflows"), 1);
    p.run_b();
    assert_eq!(p.b.settings.workflows.len(), 1);

    // A deletion is held back too, and the item stays on the server.
    list(&p, listing(&["workflows"]));
    p.a.settings.workflows.clear();
    let out = p.run_a();
    assert_eq!(out.unsupported, vec![Collection::Workflows]);
    assert!(!put_log(&p.fake).contains(&("workflows".to_string(), true)));
    assert!(!server_item(&p.fake, p.id).unwrap().1);

    // Several, in order and once each (a new workflow is a second thing held
    // back in a collection that already has a deletion waiting).
    list(&p, listing(&["loops", "workflows"]));
    p.a.settings
        .loops
        .push(muxel_core::Loop::new("nightly", PROJECT_A));
    p.a.settings
        .workflows
        .push(Workflow::new("Another", PROJECT_A));
    let out = p.run_a();
    assert_eq!(
        out.unsupported,
        vec![Collection::Loops, Collection::Workflows]
    );

    // Once the server lists it, what was held back goes out, deletion included.
    list(&p, listing(&[]));
    let out = p.run_a();
    assert!(out.unsupported.is_empty());
    assert!(put_log(&p.fake).contains(&("workflows".to_string(), true)));
    assert!(server_item(&p.fake, p.id).unwrap().1);
}

#[test]
fn a_category_switched_on_later_receives_what_passed_while_it_was_off() {
    let mut p = workflow_pair();
    let with = |workflows: SyncMode, loops: SyncMode| CloudSettings {
        enabled: true,
        categories: SyncCategories {
            workflows,
            loops,
            ..SyncCategories::default()
        },
        ..Default::default()
    };
    let off = with(SyncMode::Off, SyncMode::Off);
    let nightly = muxel_core::Loop::new("nightly", PROJECT_A);

    // B syncs with both categories off, while A makes a workflow and a loop.
    cycle_with(&mut p.b, &off, &p.proj_b);
    p.a.settings.loops.push(nightly.clone());
    p.run_a();
    for _ in 0..2 {
        cycle_with(&mut p.b, &off, &p.proj_b);
    }
    assert_ne!(last_cursor(&p.fake), 0, "B's cursor has passed them");
    assert!(p.b.settings.workflows.is_empty());
    assert!(!p.b.settings.loops.iter().any(|l| l.id == nightly.id));

    // Workflows go to two-way: B receives the workflow on its next cycle.
    let out = cycle_with(&mut p.b, &with(SyncMode::TwoWay, SyncMode::Off), &p.proj_b);
    assert_eq!(count(&out.notes, ARRIVED_OFF), 1, "{:?}", out.notes);
    assert_eq!(p.b.settings.workflows.len(), 1);
    assert_eq!(p.on_b().project_id, PROJECT_B);
    assert!(!p.on_b().enabled);
    assert!(
        !p.b.settings.loops.iter().any(|l| l.id == nightly.id),
        "the loops category is still off"
    );

    // Loops go from off to both: the existing gap is closed the same way.
    let out = cycle_with(&mut p.b, &cloud_on(), &p.proj_b);
    let got = p.b.settings.loops.iter().find(|l| l.id == nightly.id);
    assert!(got.is_some_and(|l| !l.enabled), "the loop arrives, off");
    assert!(
        out.notes
            .iter()
            .any(|n| n == "Synced loop \u{201c}nightly\u{201d} arrived switched off"),
        "{:?}",
        out.notes
    );
    assert_eq!(p.b.settings.workflows.len(), 1, "and not twice");

    // Then it settles: no more starting over, and nothing written.
    let before = p.puts();
    for _ in 0..2 {
        cycle_with(&mut p.b, &cloud_on(), &p.proj_b);
        assert_ne!(last_cursor(&p.fake), 0, "no more starting over");
    }
    p.run_a();
    assert_eq!(p.puts(), before);
}

#[test]
fn a_state_from_before_pulled_existed_re_reads_once_and_shrinking_never_resets() {
    let mut p = workflow_pair();
    p.run_a();
    p.run_b();
    p.run_b();
    let seq = p.fake.0.lock().unwrap().seq;
    assert!(seq > 0);
    assert_eq!(p.b.state.sync.cursor, seq);
    assert_eq!(
        last_cursor(&p.fake),
        seq,
        "a settled device asks from where it was"
    );
    assert!(p.b.state.pulled.contains(&"workflows".to_string()));
    let sorted = {
        let mut s = p.b.state.pulled.clone();
        s.sort();
        s
    };
    assert_eq!(p.b.state.pulled, sorted, "kept sorted");

    // State as an earlier muxel saved it: no record of what was pulled.
    p.b.state.pulled.clear();
    let settings = serde_json::to_value(&p.b.settings).unwrap();
    let before = p.puts();
    p.run_b();
    assert_eq!(last_cursor(&p.fake), 0, "it re-reads from the start, once");
    assert_eq!(p.b.state.sync.cursor, seq);
    assert!(!p.b.state.pulled.is_empty());
    assert_eq!(
        serde_json::to_value(&p.b.settings).unwrap(),
        settings,
        "what it already had is stale, and changes nothing"
    );
    assert_eq!(p.puts(), before);
    p.run_b();
    assert_eq!(last_cursor(&p.fake), seq, "and doesn't do it again");

    // Pulling fewer collections is no reason to start over. Pulling one again
    // is, as for any collection that is new to a cycle.
    let fewer = CloudSettings {
        enabled: true,
        categories: SyncCategories {
            workflows: SyncMode::Push,
            ..SyncCategories::default()
        },
        ..Default::default()
    };
    cycle_with(&mut p.b, &fewer, &p.proj_b);
    assert_eq!(last_cursor(&p.fake), seq, "shrinking doesn't reset");
    assert!(!p.b.state.pulled.contains(&"workflows".to_string()));
    cycle_with(&mut p.b, &cloud_on(), &p.proj_b);
    assert_eq!(last_cursor(&p.fake), 0, "workflows are pulled again");
    assert_eq!(p.b.state.sync.cursor, seq);
    cycle_with(&mut p.b, &cloud_on(), &p.proj_b);
    assert_eq!(last_cursor(&p.fake), seq);
    assert_eq!(p.puts(), before, "none of this wrote anything");
}

// ---------------------------------------------------------------------------
// A cursor reset (a collection pulled again, or a new key) re-reads everything.
// What was already applied is stale by its stamp and must change nothing, an
// unpushed local edit included.
// ---------------------------------------------------------------------------

/// Make `d`'s next cycle read from the start, one of the two ways it happens:
/// a collection it didn't pull last time, or a key it didn't hold.
fn force_a_re_read(d: &mut Dev, how: &str) {
    match how {
        "pulled" => d.state.pulled.clear(),
        "held_keys" => d.state.held_keys.clear(),
        _ => unreachable!(),
    }
}

fn a_personal_task_edit_survives_a_re_read(how: &str) {
    let fake = Fake::default();
    let acct = user(&fake);
    let mut a = device(&fake, &acct);
    let mut b = device(&fake, &acct);
    a.personal_tasks = vec![Task::new("original", Some(acct.id), 1)];
    cycle(&mut a, &[]);
    cycle(&mut b, &[]);
    cycle(&mut b, &[]);
    assert_eq!(b.personal_tasks.len(), 1, "{how}");
    let settled = puts(&fake);

    // The edit is made after B's last cycle; B's next one starts over.
    b.personal_tasks[0].title = "edited on B".into();
    force_a_re_read(&mut b, how);
    cycle(&mut b, &[]);
    assert_eq!(
        last_cursor(&fake),
        0,
        "{how}: the cycle read from the start"
    );
    cycle(&mut b, &[]);
    assert!(puts(&fake) > settled, "{how}: the edit was pushed");
    assert_eq!(b.personal_tasks[0].title, "edited on B", "{how}");
    cycle(&mut a, &[]);
    assert_eq!(
        a.personal_tasks[0].title, "edited on B",
        "{how}: and it arrived"
    );

    // And then it is quiet.
    let after = puts(&fake);
    cycle(&mut b, &[]);
    cycle(&mut a, &[]);
    assert_eq!(puts(&fake), after, "{how}: nothing more to write");
}

#[test]
fn a_personal_task_edited_here_and_not_yet_pushed_survives_a_collection_pulled_again() {
    a_personal_task_edit_survives_a_re_read("pulled");
}

#[test]
fn a_personal_task_edited_here_and_not_yet_pushed_survives_a_new_key() {
    a_personal_task_edit_survives_a_re_read("held_keys");
}

fn a_team_task_edit_survives_a_re_read(how: &str) {
    let fake = Fake::default();
    let (team, oa, mut o) = team_with_owner(&fake);
    o.team_tasks
        .insert(team, vec![Task::new("original", Some(oa.id), 1)]);
    cycle(&mut o, &[]);
    // The owner's second computer.
    let mut o2 = device(&fake, &oa);
    cycle(&mut o2, &[]);
    cycle(&mut o2, &[]);
    assert_eq!(o2.team_tasks[&team].len(), 1, "{how}");
    let settled = puts(&fake);

    o2.team_tasks.get_mut(&team).unwrap()[0].title = "edited on the second".into();
    force_a_re_read(&mut o2, how);
    cycle(&mut o2, &[]);
    assert_eq!(
        last_cursor(&fake),
        0,
        "{how}: the cycle read from the start"
    );
    cycle(&mut o2, &[]);
    assert!(puts(&fake) > settled, "{how}: the edit was pushed");
    assert_eq!(
        o2.team_tasks[&team][0].title, "edited on the second",
        "{how}"
    );
    cycle(&mut o, &[]);
    assert_eq!(
        o.team_tasks[&team][0].title, "edited on the second",
        "{how}: and it arrived"
    );

    let after = puts(&fake);
    cycle(&mut o2, &[]);
    cycle(&mut o, &[]);
    assert_eq!(puts(&fake), after, "{how}: nothing more to write");
}

#[test]
fn a_team_task_edited_here_and_not_yet_pushed_survives_a_collection_pulled_again() {
    a_team_task_edit_survives_a_re_read("pulled");
}

#[test]
fn a_team_task_edited_here_and_not_yet_pushed_survives_a_new_key() {
    a_team_task_edit_survives_a_re_read("held_keys");
}

// ---------------------------------------------------------------------------
// A build that reads newer workflow items than the one before it.
// ---------------------------------------------------------------------------

#[test]
fn engine_state_saved_before_these_fields_loads_with_them_unset() {
    let old: EngineState = serde_json::from_str(r#"{"sync":{"cursor":3}}"#).unwrap();
    assert_eq!(old.sync.cursor, 3);
    assert!(old.pulled.is_empty());
    assert_eq!(old.workflow_item_version, 0);
}

#[test]
fn a_build_that_reads_newer_workflow_items_forgets_its_marks_and_looks_again() {
    let mut p = workflow_pair();
    p.run_a();
    p.run_b();
    p.run_b();
    assert_eq!(p.b.state.workflow_item_version, WORKFLOW_ITEM_VERSION);
    let seq = p.fake.0.lock().unwrap().seq;
    let scope = personal_scope(&p.b);
    let mark = item_key(Collection::Workflows, p.id);
    let other = item_key(Collection::Loops, Uuid::from_u128(5));

    // The state as an older muxel left it: a mark for an item this build
    // reads, and the version that muxel could read.
    {
        let s = p.b.state.sync.scope(scope);
        s.too_new.insert(mark.clone());
        s.too_new.insert(other.clone());
    }
    p.b.state.workflow_item_version = 0;
    let settings = serde_json::to_value(&p.b.settings).unwrap();
    let before = p.puts();
    p.run_b();
    assert_eq!(last_cursor(&p.fake), 0, "it reads everything again");
    assert_eq!(p.b.state.sync.cursor, seq);
    assert!(
        !marked_too_new(&p.b, Collection::Workflows, p.id),
        "cleared"
    );
    assert!(
        p.b.state.sync.scopes[&scope].too_new.contains(&other),
        "only workflow marks are"
    );
    assert_eq!(p.b.state.workflow_item_version, WORKFLOW_ITEM_VERSION);
    assert_eq!(serde_json::to_value(&p.b.settings).unwrap(), settings);
    assert_eq!(p.puts(), before);
    p.run_b();
    assert_eq!(last_cursor(&p.fake), seq, "once");

    // With the current version stored, a mark stays and nothing starts over.
    p.b.state.sync.scope(scope).too_new.insert(mark.clone());
    p.run_b();
    assert_eq!(last_cursor(&p.fake), seq);
    assert!(marked_too_new(&p.b, Collection::Workflows, p.id));
    p.b.state.sync.scope(scope).too_new.remove(&mark);

    // An item that is still too new is marked again by the re-read, and is
    // neither written over nor deleted.
    p.write_newer(LATER_MS);
    let held = server_item(&p.fake, p.id).unwrap();
    p.run_b();
    assert!(marked_too_new(&p.b, Collection::Workflows, p.id));
    p.b.state.workflow_item_version = 0;
    let before = p.puts();
    p.run_b();
    assert_eq!(last_cursor(&p.fake), 0);
    assert!(
        marked_too_new(&p.b, Collection::Workflows, p.id),
        "set again by what it read"
    );
    p.b.settings.workflows[0].prompt = "edited on B".into();
    p.run_b();
    p.run_b();
    assert_eq!(p.puts(), before);
    assert_eq!(server_item(&p.fake, p.id).unwrap(), held);
}

// ---------------------------------------------------------------------------
// Workflows an older muxel dropped from `config.toml`: looked for on the server
// before anything is deleted.
// ---------------------------------------------------------------------------

/// A pair that has synced one workflow, which B's user switched on, and whose
/// B then has no workflows in its settings, as after a save of `config.toml` by
/// a muxel that does not know them. B still has what it recorded.
fn pair_where_b_lost_its_workflow() -> Pair {
    let mut p = workflow_pair();
    p.run_a();
    p.run_b();
    assert_eq!(p.b.settings.workflows.len(), 1);
    p.b.settings.workflows[0].enabled = true;
    p.run_b();
    assert!(recorded(&p.b, Collection::Workflows, p.id).is_some());
    p.b.settings.workflows.clear();
    p
}

const WORKFLOWS: &str = "workflows";

fn tombstoned(fake: &Fake) -> bool {
    put_log(fake).contains(&(WORKFLOWS.to_string(), true))
}

#[test]
fn a_workflow_an_older_muxel_dropped_comes_back_off_and_is_never_deleted() {
    let mut p = pair_where_b_lost_its_workflow();
    let held = server_item(&p.fake, p.id).unwrap();
    let before = p.puts();

    p.b.recheck_workflows = true;
    let out = p.run_b();
    assert!(out.workflows_rechecked);
    assert_eq!(count(&out.notes, ARRIVED_OFF), 1, "{:?}", out.notes);
    assert_eq!(out.notes.len(), 1, "{:?}", out.notes);
    assert_eq!(p.b.settings.workflows.len(), 1);
    assert_eq!(p.on_b().id, p.id);
    assert!(!p.on_b().enabled, "it comes back switched off");
    assert_eq!(p.on_b().prompt, "Fix the flaky test.");
    assert_eq!(p.on_b().project_id, PROJECT_B);

    // However often the cycles run, with the request still up as it is until a
    // cycle has saved its state, nothing is written and nothing is announced.
    for _ in 0..3 {
        let a = p.run_a();
        let b = p.run_b();
        assert!(a.notes.is_empty() && b.notes.is_empty());
        assert!(!tombstoned(&p.fake), "a deletion was sent");
    }
    assert_eq!(
        p.puts(),
        before,
        "nothing was written, not even a tombstone"
    );
    assert_eq!(server_item(&p.fake, p.id).unwrap(), held);
    assert!(p.a.settings.workflows[0].enabled, "A still has its own");
    assert_eq!(p.a.settings.workflows.len(), 1);

    // Once the request is down, a further cycle on each writes nothing either.
    p.b.recheck_workflows = false;
    for _ in 0..2 {
        assert!(p.run_a().notes.is_empty());
        assert!(p.run_b().notes.is_empty());
    }
    assert_eq!(p.puts(), before);
    assert!(!tombstoned(&p.fake));
    assert_eq!(server_item(&p.fake, p.id).unwrap(), held);
    assert!(!p.on_b().enabled);
}

#[test]
fn the_same_loss_without_the_request_deletes_the_workflow_on_every_device() {
    let mut p = pair_where_b_lost_its_workflow();
    let out = p.run_b();
    assert!(!out.workflows_rechecked);
    assert!(
        tombstoned(&p.fake),
        "today's deletion, which the request stops"
    );
    assert!(server_item(&p.fake, p.id).unwrap().1);
    p.run_a();
    assert!(p.a.settings.workflows.is_empty());
}

#[test]
fn a_recheck_with_nothing_recorded_for_workflows_starts_nothing_over() {
    let mut p = workflow_pair();
    p.a.settings.workflows.clear();
    p.run_a();
    p.run_b();
    let cursor = p.b.state.sync.cursor;
    assert!(cursor > 0, "there is something on the server");
    let scope = personal_scope(&p.b);
    let records = p.b.state.sync.scopes[&scope].items.clone();
    assert!(!records.is_empty());
    let before = p.puts();

    p.b.recheck_workflows = true;
    let out = p.run_b();
    assert!(out.workflows_rechecked, "it ran, and found nothing");
    assert_eq!(
        last_cursor(&p.fake),
        cursor,
        "not read again from the start"
    );
    assert_eq!(p.b.state.sync.scopes[&scope].items, records);
    assert_eq!(p.puts(), before);
    assert!(p.b.settings.workflows.is_empty() && out.notes.is_empty());
}

#[test]
fn a_recheck_leaves_a_workflow_that_is_here_to_sync_as_usual() {
    let mut p = workflow_pair();
    p.run_a();
    p.run_b();
    let recorded_before = recorded(&p.b, Collection::Workflows, p.id).unwrap();
    let version = server_item(&p.fake, p.id).unwrap().0;
    let cursor = p.b.state.sync.cursor;

    // Both edited the prompt; A's reaches the server first, and B's, not sent
    // yet, is the one the user made on top of what B saw.
    p.a.settings.workflows[0].prompt = "Edited on A.".into();
    p.run_a();
    p.b.settings.workflows[0].prompt = "Edited on B, not sent yet.".into();
    let cursor_after_a = p.fake.0.lock().unwrap().seq;
    assert!(cursor_after_a > cursor);
    let before = p.puts();

    p.b.recheck_workflows = true;
    let out = p.run_b();
    assert!(out.workflows_rechecked);
    assert_eq!(
        last_cursor(&p.fake),
        cursor,
        "not read again from the start"
    );
    assert!(out.notes.is_empty(), "{:?}", out.notes);
    assert!(!tombstoned(&p.fake));
    assert_eq!(p.puts(), before + 1, "the edit was pushed");
    assert_eq!(p.on_b().prompt, "Edited on B, not sent yet.");
    let recorded_after = recorded(&p.b, Collection::Workflows, p.id).unwrap();
    assert!(recorded_after.version > recorded_before.version);
    assert_eq!(
        server_item(&p.fake, p.id).unwrap().0,
        version + 2,
        "A's edit, then B's on top of it"
    );

    p.run_a();
    assert_eq!(
        p.a.settings.workflows[0].prompt,
        "Edited on B, not sent yet."
    );
    assert!(p.a.settings.workflows[0].enabled);
    assert_eq!(p.puts(), before + 1);
}

#[test]
fn a_recheck_forgets_only_the_workflow_that_is_missing() {
    let mut p = workflow_pair();
    let mut second = p.a.settings.workflows[0].clone();
    second.id = Uuid::from_u128(0x78);
    second.name = "Weekly docs".into();
    p.a.settings.workflows.push(second.clone());
    p.run_a();
    p.run_b();
    assert_eq!(p.b.settings.workflows.len(), 2);
    // After a look, B's user switched the second on; the first was dropped.
    p.b.settings
        .workflows
        .iter_mut()
        .for_each(|w| w.enabled = true);
    p.b.settings.workflows.retain(|w| w.id != p.id);
    let kept = recorded(&p.b, Collection::Workflows, second.id).unwrap();
    let held = (
        server_item(&p.fake, p.id).unwrap(),
        server_item(&p.fake, second.id).unwrap(),
    );
    let before = p.puts();

    p.b.recheck_workflows = true;
    let out = p.run_b();
    assert!(out.workflows_rechecked);
    assert_eq!(last_cursor(&p.fake), 0, "something was forgotten");
    assert_eq!(count(&out.notes, ARRIVED_OFF), 1, "{:?}", out.notes);
    assert_eq!(out.notes.len(), 1, "{:?}", out.notes);
    let find = |p: &Pair, id: Uuid| p.b.settings.workflows.iter().find(|w| w.id == id).cloned();
    let (restored, unharmed) = (find(&p, p.id).unwrap(), find(&p, second.id).unwrap());
    assert!(!restored.enabled, "the forgotten one comes back off");
    assert!(unharmed.enabled, "the other was not read again");
    assert_eq!(recorded(&p.b, Collection::Workflows, second.id), Some(kept));
    assert_eq!(p.puts(), before);
    assert!(!tombstoned(&p.fake));
    assert_eq!(
        (
            server_item(&p.fake, p.id).unwrap(),
            server_item(&p.fake, second.id).unwrap()
        ),
        held
    );
}

#[test]
fn a_recheck_is_only_done_when_it_is_asked_for_and_there_is_a_personal_scope_to_do_it_in() {
    let mut p = workflow_pair();
    assert!(!p.run_a().workflows_rechecked);
    assert!(!p.run_b().workflows_rechecked);
    assert!(!p.run_b().workflows_rechecked);

    // A plan without personal sync has no personal scope: nothing was looked at,
    // so the request must stay.
    let fake = Fake::default();
    fake.0.lock().unwrap().no_personal_sync = true;
    let acct = user(&fake);
    let mut d = device(&fake, &acct);
    d.recheck_workflows = true;
    let out = cycle_with(&mut d, &cloud_on(), &[]);
    assert!(!out.workflows_rechecked);
    assert!(
        d.client
            .scopes()
            .unwrap()
            .iter()
            .all(|s| s.kind != ScopeKind::Personal)
    );
}

// ---------------------------------------------------------------------------
// Workflows shared with a team: the engine sends a team copy without what each
// member decides for themselves, whatever was queued.
// ---------------------------------------------------------------------------

use muxel_core::cloud::items::{Resolver, WorkflowItem, extract, team_library};
use muxel_core::library::WorkflowContent;
use muxel_core::workflow::{ChainTrigger, ChainWhen, OnPass};

const TEAM_WORKFLOW: Uuid = Uuid::from_u128(0x7e);
const CHAINED_AFTER: Uuid = Uuid::from_u128(0x7f);

/// What the app queues to share a workflow that has every field a team copy
/// leaves out set, if nothing cleared them: the workflow as `extract` makes the
/// item. The fields are checked, so this cannot start passing for nothing.
fn share_workflow(team: Uuid) -> muxel_cloud::engine::TeamSettingWrite {
    let mut settings = Settings::default();
    let mut w = Workflow::new("Nightly fixer", PROJECT_A);
    w.id = TEAM_WORKFLOW;
    w.prompt = "Fix the flaky test.".into();
    w.author = StepAgent {
        preset_id: Some(preset_named(&settings, "Claude")),
        model: Some("opus".into()),
        auto_mode_presses: 2,
        ..StepAgent::default()
    };
    w.reviews = vec![ReviewStep {
        id: REVIEW_ID,
        name: "Codex pass".into(),
        agent: StepAgent {
            preset_id: Some(preset_named(&settings, "Codex")),
            effort: Some("high".into()),
            ..StepAgent::default()
        },
        prompt: "Review the diff.".into(),
    }];
    w.max_fix_rounds = 2;
    w.only_when_changed = true;
    w.max_runs_per_day = 3;
    w.step_timeout_minutes = 45;
    w.keep_panes = true;
    // What each member decides for themselves.
    w.isolation = Isolation::InPlace;
    w.on_pass = OnPass::DraftPr;
    w.task_on_changes = true;
    w.after = Some(ChainTrigger {
        workflow_id: CHAINED_AFTER,
        when: ChainWhen::Passed,
    });
    settings.workflows = vec![w];
    let projects = vec![(PROJECT_A, PROJECT_KEY.to_string())];
    let carry = HashMap::new();
    let resolver = Resolver {
        presets: &settings.presets,
        projects: &projects,
        carry: &carry,
    };
    let data = extract(&settings, &resolver, &[Collection::Workflows])
        .remove(0)
        .data;
    let item: WorkflowItem = serde_json::from_value(data.clone()).unwrap();
    assert_eq!(item.project_key.as_deref(), Some(PROJECT_KEY));
    assert_eq!(item.isolation, Isolation::InPlace);
    assert_eq!(item.on_pass, OnPass::DraftPr);
    assert!(item.task_on_changes);
    assert_eq!(item.after.map(|a| a.workflow_id), Some(CHAINED_AFTER));
    muxel_cloud::engine::TeamSettingWrite {
        team,
        collection: Collection::Workflows,
        id: TEAM_WORKFLOW,
        data: Some(data),
    }
}

/// The five fields of a team copy that each member decides, as the item
/// carries them, and the rest of it as it was shared.
fn assert_team_copy(item: &Value) {
    let item: WorkflowItem = serde_json::from_value(item.clone()).unwrap();
    assert_eq!(item.project_key, None);
    assert_eq!(item.isolation, Isolation::default());
    assert_eq!(item.on_pass, OnPass::default());
    assert!(!item.task_on_changes);
    assert_eq!(item.after, None);
    assert_eq!(item.v, WORKFLOW_ITEM_VERSION);
    assert_eq!(item.name, "Nightly fixer");
    assert_eq!(item.prompt, "Fix the flaky test.");
    assert_eq!(item.author.preset_name.as_deref(), Some("Claude"));
    assert_eq!(item.author.model.as_deref(), Some("opus"));
    assert_eq!(item.author.auto_mode_presses, 2);
    assert_eq!(item.reviews.len(), 1);
    assert_eq!(item.reviews[0].id, REVIEW_ID);
    assert_eq!(item.reviews[0].agent.preset_name.as_deref(), Some("Codex"));
    assert_eq!(item.max_fix_rounds, 2);
    assert!(item.only_when_changed && item.keep_panes);
    assert_eq!(item.max_runs_per_day, 3);
    assert_eq!(item.step_timeout_minutes, 45);
}

/// A team with an owner and a member who may only read settings, both
/// synced and granted their keys, and a device of each.
fn team_with_member(fake: &Fake) -> (Uuid, Dev, Dev) {
    let (oa, ma) = (user(fake), user(fake));
    let team = Uuid::new_v4();
    fake.0.lock().unwrap().teams.insert(
        team,
        (
            "T".into(),
            vec![(oa.id, "owner".into()), (ma.id, "member".into())],
        ),
    );
    let mut o = device(fake, &oa);
    let mut m = device(fake, &ma);
    cycle(&mut o, &[]);
    cycle(&mut m, &[]);
    cycle(&mut o, &[]); // grants the member's keys
    (team, o, m)
}

/// [`cycle_writing`] that leaves errors to the caller.
fn cycle_writing_any(
    d: &mut Dev,
    writes: &[muxel_cloud::engine::TeamSettingWrite],
) -> muxel_cloud::engine::Output {
    let cloud = cloud_on();
    let engine = Engine {
        client: &d.client,
        session: &d.session,
    };
    let input = Input {
        cloud: &cloud,
        settings: &d.settings,
        projects: &[],
        personal_tasks: &d.personal_tasks,
        team_tasks: &d.team_tasks,
        team_setting_writes: writes,
        member_decisions: &[],
        presence: &[],
        task_deletions: &[],
        recheck_workflows: false,
        now_ms: NOW_MS,
    };
    engine.cycle(&input, &mut d.state).expect("cycle")
}

#[test]
fn a_shared_workflow_reaches_a_member_without_what_each_member_decides() {
    let fake = Fake::default();
    let (team, mut o, mut m) = team_with_member(&fake);
    let write = share_workflow(team);

    // The sharer's own view of the team holds the same copy the team gets.
    let out = cycle_writing(&mut o, std::slice::from_ref(&write));
    assert_eq!(out.teams[0].items["workflows"].len(), 1);
    assert_team_copy(&out.teams[0].items["workflows"][0].1);

    let out = cycle(&mut m, &[]);
    let shared = &out.teams[0].items["workflows"];
    assert_eq!(shared.len(), 1, "the member receives it");
    assert_eq!(shared[0].0, TEAM_WORKFLOW);
    // The engine cleared them, though what it was given had them set.
    assert_team_copy(&shared[0].1);

    // Read as the team's library, it is one workflow with the right content,
    // the same content as the full item reads as: the five fields change nothing.
    let library = team_library(&out.teams[0].items);
    assert_eq!(library.workflows.len(), 1);
    let got = &library.workflows[0];
    assert_eq!(got.id, TEAM_WORKFLOW);
    assert_eq!(got.name, "Nightly fixer");
    let full: WorkflowItem = serde_json::from_value(write.data.clone().unwrap()).unwrap();
    assert_eq!(
        WorkflowContent::from_item(full),
        Some((got.name.clone(), got.content.clone()))
    );
    assert_eq!(got.content.prompt, "Fix the flaky test.");
    assert_eq!(got.content.author.preset, "Claude");
    assert_eq!(got.content.author.model.as_deref(), Some("opus"));
    assert_eq!(got.content.reviews.len(), 1);
    assert_eq!(got.content.reviews[0].agent.preset, "Codex");
    assert_eq!(got.content.max_fix_rounds, 2);
    assert_eq!(got.content.max_runs_per_day, 3);
    assert_eq!(got.content.step_timeout_minutes, 45);

    // Nothing of it lands in the member's own workflows.
    assert!(m.settings.workflows.is_empty());

    // Stopping the share removes it for the member, and from the library.
    let stop = muxel_cloud::engine::TeamSettingWrite {
        data: None,
        ..write
    };
    cycle_writing(&mut o, std::slice::from_ref(&stop));
    let out = cycle(&mut m, &[]);
    assert!(
        out.teams[0]
            .items
            .get("workflows")
            .is_none_or(|v| v.is_empty()),
        "{:?}",
        out.teams[0].items
    );
    assert!(team_library(&out.teams[0].items).workflows.is_empty());
}

#[test]
fn a_shared_workflow_is_re_sealed_under_a_new_key_as_it_was_cleared() {
    // A re-seal sends the cached copy again only if its hash is the one
    // recorded when it was written, so the engine must have hashed, sealed and
    // cached the same cleared copy.
    let fake = Fake::default();
    let (team, mut o, mut m) = team_with_member(&fake);
    cycle_writing(&mut o, &[share_workflow(team)]);
    require_rotation(&fake, team);
    let out = cycle(&mut o, &[]);
    assert!(
        out.notes
            .iter()
            .any(|n| n == "Re-sealed 1 team item under the current key"),
        "{:?}",
        out.notes
    );
    {
        let w = fake.0.lock().unwrap();
        let item = w
            .items
            .iter()
            .find(|i| i.id == TEAM_WORKFLOW)
            .expect("on the server");
        let env: Value = serde_json::from_slice(&B64.decode(&item.envelope).unwrap()).unwrap();
        assert_eq!(env["generation"], 2, "under the new key");
    }
    let out = cycle(&mut m, &[]);
    assert_eq!(out.teams[0].items["workflows"].len(), 1);
    assert_team_copy(&out.teams[0].items["workflows"][0].1);
    // Nothing left to re-seal, and nothing to send again.
    let before = puts(&fake);
    let out = cycle(&mut o, &[]);
    assert!(!out.notes.iter().any(|n| n.starts_with("Re-sealed")));
    assert_eq!(puts(&fake), before);
}

#[test]
fn a_member_who_may_not_write_team_settings_cannot_share_a_workflow() {
    let fake = Fake::default();
    let (team, mut o, mut m) = team_with_member(&fake);
    let write = share_workflow(team);

    // The server refuses the write (403), and the member is told.
    let before = puts(&fake);
    let out = cycle_writing_any(&mut m, std::slice::from_ref(&write));
    assert_eq!(puts(&fake), before + 1, "it was sent, and refused");
    assert!(
        out.errors.iter().any(|e| e.starts_with("share workflows")),
        "{:?}",
        out.errors
    );
    assert!(
        !fake
            .0
            .lock()
            .unwrap()
            .items
            .iter()
            .any(|i| i.collection == "workflows")
    );
    let out = cycle(&mut o, &[]);
    assert!(!out.teams[0].items.contains_key("workflows"));

    // A server that took it anyway is not believed: the team ignores a copy
    // from someone who may not write settings.
    fake.0.lock().unwrap().allow_any_write = true;
    cycle_writing_any(&mut m, std::slice::from_ref(&write));
    fake.0.lock().unwrap().allow_any_write = false;
    assert!(
        fake.0
            .lock()
            .unwrap()
            .items
            .iter()
            .any(|i| i.collection == "workflows")
    );
    let out = cycle_any(&mut o, &[]);
    assert!(
        out.errors.iter().any(|e| e.contains("may not write")),
        "{:?}",
        out.errors
    );
    assert!(
        out.teams[0]
            .items
            .get("workflows")
            .is_none_or(|v| v.is_empty())
    );
    assert!(team_library(&out.teams[0].items).workflows.is_empty());
}

// ---------------------------------------------------------------------------
// Settings that couldn't be loaded, with defaults saved in their place.
// ---------------------------------------------------------------------------

/// Two devices of one account with the same settings, and B's then replaced by
/// the defaults. B still has what it recorded.
fn pair_where_b_starts_from_defaults(fake: &Fake) -> (Dev, Dev) {
    let acct = user(fake);
    let (mut a, mut b) = (device(fake, &acct), device(fake, &acct));
    a.settings.remotes = vec![
        serde_json::from_value(serde_json::json!({
            "id": Uuid::new_v4(), "name": "box", "hostname": "box.example",
        }))
        .unwrap(),
    ];
    a.settings.theme = "Nord".into();
    a.settings.terminal_passthrough_keys = vec!["ctrl-b".into()];
    // A built-in snippet that the user made their own.
    a.settings.snippets[0].text = "keep going".into();
    a.settings.snippets.pop();
    let all = every_category();
    cycle_with(&mut a, &all, &[]);
    cycle_with(&mut b, &all, &[]);
    cycle_with(&mut a, &all, &[]);
    assert_eq!(b.settings.remotes.len(), 1);
    assert_eq!(b.settings.theme, "Nord");
    assert_eq!(b.settings.terminal_passthrough_keys, vec!["ctrl-b"]);
    b.settings = Settings {
        defaults_since: 5,
        ..Settings::default()
    };
    (a, b)
}

/// The keybindings too, which aren't synced by default.
fn every_category() -> CloudSettings {
    let mut cloud = cloud_on();
    cloud.categories.keybindings = SyncMode::TwoWay;
    cloud
}

fn deletions(fake: &Fake) -> usize {
    put_log(fake).iter().filter(|(_, deleted)| *deleted).count()
}

#[test]
fn defaults_in_place_of_lost_settings_delete_nothing_and_the_settings_come_back() {
    let fake = Fake::default();
    let (mut a, mut b) = pair_where_b_starts_from_defaults(&fake);
    let deleted = deletions(&fake);
    // Something the user added before the sync ran again.
    let mut added = b.settings.snippets[0].clone();
    added.id = Uuid::new_v4();
    added.name = "Added meanwhile".into();
    b.settings.snippets.push(added);

    // The defaults don't sync the keybindings, until the user has them do so.
    cycle_with(&mut b, &cloud_on(), &[]);
    for _ in 0..2 {
        cycle_with(&mut b, &every_category(), &[]);
        cycle_with(&mut a, &every_category(), &[]);
    }
    assert_eq!(deletions(&fake), deleted, "nothing was deleted");
    for d in [&a, &b] {
        assert_eq!(d.settings.remotes.len(), 1);
        assert_eq!(d.settings.theme, "Nord");
        assert_eq!(d.settings.terminal_passthrough_keys, vec!["ctrl-b"]);
        let texts = |name: &str| -> Vec<&str> {
            let named = d.settings.snippets.iter().filter(|s| s.name == name);
            named.map(|s| s.text.as_str()).collect()
        };
        // As on a new device, the built-in one it was made from is there too.
        assert!(texts("Continue").contains(&"keep going"));
        assert_eq!(texts("Added meanwhile").len(), 1);
    }
}

/// What the time is for.
#[test]
fn the_same_defaults_without_their_time_delete_the_settings_everywhere() {
    let fake = Fake::default();
    let (mut a, mut b) = pair_where_b_starts_from_defaults(&fake);
    let deleted = deletions(&fake);
    b.settings.defaults_since = 0;
    cycle(&mut b, &[]);
    assert!(deletions(&fake) > deleted);
    cycle(&mut a, &[]);
    assert!(a.settings.remotes.is_empty() && a.settings.theme.is_empty());
}

/// Once it is over, B deletes and edits like any device.
#[test]
fn a_device_that_got_its_settings_back_can_delete_again() {
    let fake = Fake::default();
    let (mut a, mut b) = pair_where_b_starts_from_defaults(&fake);
    cycle(&mut b, &[]);
    assert_eq!(b.settings.remotes.len(), 1);
    b.settings.remotes.clear();
    b.settings.theme = "Dusk".into();
    cycle(&mut b, &[]);
    cycle(&mut a, &[]);
    assert!(a.settings.remotes.is_empty());
    assert_eq!(a.settings.theme, "Dusk");
}

/// The user repairs the old file and puts it back over the settings that have
/// been synced since.
#[test]
fn an_older_file_put_back_neither_deletes_nor_reverts_what_came_after_it() {
    let fake = Fake::default();
    let (mut a, mut b) = pair_where_b_starts_from_defaults(&fake);
    let old = a.settings.clone();
    cycle(&mut b, &[]);
    let mut newer = a.settings.remotes[0].clone();
    newer.id = Uuid::new_v4();
    newer.name = "newer".into();
    a.settings.remotes[0].hostname = "moved.example".into();
    a.settings.remotes.push(newer);
    a.settings.theme = "Dusk".into();
    // One snippet is deleted on each of them.
    let gone = [old.snippets[0].id, old.snippets[1].id];
    a.settings.snippets.retain(|s| s.id != gone[0]);
    cycle(&mut a, &[]);
    cycle(&mut b, &[]);
    assert_eq!(b.settings.remotes.len(), 2);
    b.settings.snippets.retain(|s| s.id != gone[1]);
    cycle(&mut b, &[]);

    let deleted = deletions(&fake);
    b.settings = old;
    for _ in 0..2 {
        cycle(&mut b, &[]);
        cycle(&mut a, &[]);
    }
    assert_eq!(deletions(&fake), deleted);
    for d in [&a, &b] {
        let mut hosts: Vec<_> = d.settings.remotes.iter().map(|h| &h.hostname).collect();
        hosts.sort();
        assert_eq!(hosts, ["box.example", "moved.example"]);
        assert_eq!(d.settings.theme, "Dusk");
        let back = d.settings.snippets.iter().filter(|s| gone.contains(&s.id));
        assert_eq!(back.count(), 0, "what was deleted stays deleted");
    }
}

/// A category that is only uploaded can't be read back, and still isn't deleted.
#[test]
fn defaults_delete_nothing_from_a_category_that_is_only_uploaded() {
    let fake = Fake::default();
    let (_, mut b) = pair_where_b_starts_from_defaults(&fake);
    let mut upload = cloud_on();
    upload.categories.hosts = SyncMode::Push;
    let deleted = deletions(&fake);
    for _ in 0..2 {
        cycle_with(&mut b, &upload, &[]);
    }
    assert_eq!(deletions(&fake), deleted);
    assert!(b.settings.remotes.is_empty());
}

/// A window that still has the settings can run the cycle after one that had the
/// defaults did.
#[test]
fn another_time_with_the_settings_all_there_changes_nothing() {
    let fake = Fake::default();
    let (mut a, _) = pair_where_b_starts_from_defaults(&fake);
    a.settings.defaults_since = 5;
    let all = |d: &Dev| serde_json::to_value(&d.settings).unwrap();
    let (before, writes) = (all(&a), puts(&fake));
    cycle(&mut a, &[]);
    assert_eq!(all(&a), before);
    assert_eq!(puts(&fake), writes);
}
