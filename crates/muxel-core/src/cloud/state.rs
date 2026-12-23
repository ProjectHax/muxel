//! Client-side sync bookkeeping and the pure push/pull decisions.
//!
//! A cycle is: pull `/changes` → [`decide_remote`] per item → apply → then
//! [`plan_push`] from the local settings. Pulling first means a fresh device
//! takes the synced appearance instead of pushing its defaults over it.
//!
//! Conflicts are last-writer-wins by HLC, with one rule for edits made between
//! cycles: a local change not yet pushed wins over a remote one that arrives in
//! the same cycle (it is the user's most recent action on this device and was
//! made on top of what they saw). It is pushed with a stamp newer than anything
//! seen, so every device converges on it.

use std::collections::{BTreeSet, HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use super::hlc::Hlc;
use super::items::{Carry, Collection, LocalItem};

/// What this device last synced for one item.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemState {
    /// Server version (for `base_version` on the next write).
    pub version: u64,
    /// Newest HLC applied or pushed; older remote stamps are rejected.
    pub hlc: Hlc,
    /// Content hash of the item as last synced (see [`content_hash`]).
    pub hash: u64,
    #[serde(default)]
    pub deleted: bool,
    /// Who signed the copy last synced. A team item whose author is no longer
    /// a writer there gets re-sealed by one who is.
    #[serde(default)]
    pub author: Option<Uuid>,
    /// Key generation that copy was sealed under (0 = not recorded).
    #[serde(default)]
    pub generation: u32,
}

/// One scope's bookkeeping.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScopeState {
    /// Keyed `"<collection>:<item uuid>"` (JSON object keys must be strings).
    #[serde(default)]
    pub items: HashMap<String, ItemState>,
    #[serde(default)]
    pub carry: HashMap<Uuid, Carry>,
    /// Items (as [`item_key`] makes them) whose newest copy on the server was
    /// written by a newer muxel than this one and so was never read. Nothing is
    /// written or deleted for them from here, whatever the local copy does: the
    /// newer copy would be lost on every device. Cleared when the item next
    /// arrives in a form this build reads.
    #[serde(default)]
    pub too_new: BTreeSet<String>,
}

pub fn item_key(c: Collection, id: Uuid) -> String {
    format!("{}:{}", c.as_str(), id)
}

impl ScopeState {
    pub fn get(&self, c: Collection, id: Uuid) -> Option<&ItemState> {
        self.items.get(&item_key(c, id))
    }

    pub fn set(&mut self, c: Collection, id: Uuid, s: ItemState) {
        self.items.insert(item_key(c, id), s);
    }

    /// Whether `id` has ever been synced in any settings collection.
    pub fn knows(&self, id: Uuid) -> bool {
        let suffix = format!(":{id}");
        self.items.keys().any(|k| k.ends_with(&suffix))
    }

    /// Forget what was recorded for the items of `collection` that are not in
    /// `local`, as if they had never been synced here, and return how many. A
    /// record of a deletion, another collection's records, the records of items
    /// that are in `local`, and the [`ScopeState::too_new`] marks are left as
    /// they are.
    ///
    /// Without a record, an item missing here is not read as deleted here (see
    /// [`plan_push`]), and the next pull applies the server's copy as a new one.
    pub fn forget_missing(&mut self, collection: Collection, local: &HashSet<Uuid>) -> usize {
        let before = self.items.len();
        self.items.retain(|key, state| {
            let Some((c, id)) = key
                .split_once(':')
                .and_then(|(c, id)| Some((Collection::parse(c)?, Uuid::parse_str(id).ok()?)))
            else {
                return true;
            };
            state.deleted || c != collection || local.contains(&id)
        });
        before - self.items.len()
    }

    /// Forget everything recorded for the items of `collection`, deletions too, as
    /// on a device that never synced it. The next pull applies what the server has,
    /// and removes what was deleted there.
    pub fn forget_all(&mut self, collection: Collection) {
        let of = |key: &str| key.split_once(':').and_then(|(c, _)| Collection::parse(c));
        self.items.retain(|key, _| of(key) != Some(collection));
    }
}

/// Everything the device persists about sync (in the data dir, not config).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncState {
    /// `/changes` cursor.
    #[serde(default)]
    pub cursor: u64,
    /// Newest HLC this device has produced or observed.
    #[serde(default)]
    pub last_hlc: Hlc,
    /// Keyed by scope id.
    #[serde(default)]
    pub scopes: HashMap<Uuid, ScopeState>,
}

impl SyncState {
    /// A fresh stamp for a local write, after everything seen so far.
    pub fn stamp(&mut self, now_ms: u64, device: Uuid) -> Hlc {
        self.last_hlc = Hlc::tick(self.last_hlc, now_ms, device);
        self.last_hlc
    }

    /// Record a stamp seen from elsewhere so later local stamps sort after it.
    pub fn observe(&mut self, hlc: Hlc) {
        if hlc > self.last_hlc {
            self.last_hlc = hlc;
        }
    }

    pub fn scope(&mut self, id: Uuid) -> &mut ScopeState {
        self.scopes.entry(id).or_default()
    }
}

/// FNV-1a over the canonical JSON text: a cheap change detector, not a MAC.
pub fn content_hash(v: Option<&Value>) -> u64 {
    let text = match v {
        Some(v) => serde_json::to_string(v).unwrap_or_default(),
        None => String::from("\u{0}deleted"),
    };
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in text.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RemoteDecision {
    /// Apply the remote item locally.
    Apply,
    /// Older than (or equal to) what this device already has: a replay or a
    /// server rollback. Ignore it.
    Stale,
    /// The local item changed since the last sync; keep it (it is pushed next).
    LocalWins,
}

/// Decide what to do with a remote item stamped `remote` given this device's
/// state for it and the item's current local content hash (`None` = absent).
pub fn decide_remote(
    state: Option<&ItemState>,
    local_hash: Option<u64>,
    remote: Hlc,
) -> RemoteDecision {
    let Some(st) = state else {
        return RemoteDecision::Apply;
    };
    if remote <= st.hlc {
        return RemoteDecision::Stale;
    }
    let local_dirty = match local_hash {
        Some(h) => st.deleted || h != st.hash,
        None => !st.deleted,
    };
    if local_dirty {
        RemoteDecision::LocalWins
    } else {
        RemoteDecision::Apply
    }
}

/// One write to send.
#[derive(Clone, Debug, PartialEq)]
pub struct Push {
    pub collection: Collection,
    pub id: Uuid,
    pub base_version: u64,
    /// `None` = delete.
    pub data: Option<Value>,
    pub hash: u64,
}

/// The writes needed to bring the server up to date with `local`, limited to
/// `collections` (those whose mode pushes). Singletons are never deleted. An
/// item in [`ScopeState::too_new`] gets neither a write nor a tombstone.
pub fn plan_push(scope: &ScopeState, local: &[LocalItem], collections: &[Collection]) -> Vec<Push> {
    let mut out = Vec::new();
    for item in local.iter().filter(|i| collections.contains(&i.collection)) {
        if scope.too_new.contains(&item_key(item.collection, item.id)) {
            continue;
        }
        let hash = content_hash(Some(&item.data));
        match scope.get(item.collection, item.id) {
            Some(st) if !st.deleted && st.hash == hash => {}
            st => out.push(Push {
                collection: item.collection,
                id: item.id,
                base_version: st.map_or(0, |s| s.version),
                data: Some(item.data.clone()),
                hash,
            }),
        }
    }
    for (key, st) in &scope.items {
        if st.deleted || scope.too_new.contains(key) {
            continue;
        }
        let Some((c, id)) = key
            .split_once(':')
            .and_then(|(c, id)| Some((Collection::parse(c)?, Uuid::parse_str(id).ok()?)))
        else {
            continue;
        };
        if !collections.contains(&c)
            || matches!(
                c,
                Collection::Appearance | Collection::Keybindings | Collection::Tasks
            )
        {
            continue;
        }
        if !local.iter().any(|i| i.collection == c && i.id == id) {
            out.push(Push {
                collection: c,
                id,
                base_version: st.version,
                data: None,
                hash: content_hash(None),
            });
        }
    }
    out.sort_by_key(|a| (a.collection, a.id));
    out
}

#[cfg(test)]
mod tests {
    use super::{
        ItemState, Push, RemoteDecision, ScopeState, SyncState, content_hash, decide_remote,
        item_key, plan_push,
    };
    use crate::cloud::hlc::Hlc;
    use crate::cloud::items::{Collection, LocalItem};
    use serde_json::json;
    use std::collections::HashSet;
    use uuid::Uuid;

    fn hlc(ms: u64) -> Hlc {
        Hlc {
            wall_ms: ms,
            counter: 0,
            device: Uuid::from_u128(1),
        }
    }

    fn item(id: u128, v: serde_json::Value) -> LocalItem {
        LocalItem {
            collection: Collection::Snippets,
            id: Uuid::from_u128(id),
            data: v,
        }
    }

    #[test]
    fn remote_decisions() {
        assert_eq!(decide_remote(None, None, hlc(1)), RemoteDecision::Apply);
        let st = ItemState {
            version: 1,
            hlc: hlc(10),
            hash: 5,
            deleted: false,
            ..Default::default()
        };
        assert_eq!(
            decide_remote(Some(&st), Some(5), hlc(9)),
            RemoteDecision::Stale
        );
        assert_eq!(
            decide_remote(Some(&st), Some(5), hlc(10)),
            RemoteDecision::Stale
        );
        assert_eq!(
            decide_remote(Some(&st), Some(5), hlc(11)),
            RemoteDecision::Apply
        );
        assert_eq!(
            decide_remote(Some(&st), Some(6), hlc(11)),
            RemoteDecision::LocalWins
        );
        assert_eq!(
            decide_remote(Some(&st), None, hlc(11)),
            RemoteDecision::LocalWins
        );
    }

    #[test]
    fn push_plan_covers_new_changed_deleted() {
        let mut scope = ScopeState::default();
        let same = json!({"name": "same"});
        scope.set(
            Collection::Snippets,
            Uuid::from_u128(1),
            ItemState {
                version: 3,
                hlc: hlc(1),
                hash: content_hash(Some(&same)),
                deleted: false,
                ..Default::default()
            },
        );
        scope.set(
            Collection::Snippets,
            Uuid::from_u128(2),
            ItemState {
                version: 4,
                hlc: hlc(1),
                hash: 0,
                deleted: false,
                ..Default::default()
            },
        );
        scope.set(
            Collection::Snippets,
            Uuid::from_u128(3),
            ItemState {
                version: 7,
                hlc: hlc(1),
                hash: 0,
                deleted: false,
                ..Default::default()
            },
        );
        let local = vec![
            item(1, same),
            item(2, json!({"name": "edited"})),
            item(4, json!({"name": "new"})),
        ];
        let plan = plan_push(&scope, &local, &[Collection::Snippets]);
        let summary: Vec<(u128, u64, bool)> = plan
            .iter()
            .map(|p: &Push| (p.id.as_u128(), p.base_version, p.data.is_some()))
            .collect();
        assert_eq!(summary, vec![(2, 4, true), (3, 7, false), (4, 0, true)]);
        assert!(plan_push(&scope, &local, &[Collection::Loops]).is_empty());
    }

    /// What a plan does, as `(item id, base version, is a write)`.
    fn summary(plan: &[Push]) -> Vec<(u128, u64, bool)> {
        plan.iter()
            .map(|p| (p.id.as_u128(), p.base_version, p.data.is_some()))
            .collect()
    }

    fn recorded(version: u64, hash: u64) -> ItemState {
        ItemState {
            version,
            hlc: hlc(1),
            hash,
            deleted: false,
            ..Default::default()
        }
    }

    #[test]
    fn nothing_is_written_or_deleted_for_an_item_that_is_too_new() {
        let wf = |id: u128, v: serde_json::Value| LocalItem {
            collection: Collection::Workflows,
            id: Uuid::from_u128(id),
            data: v,
        };
        let mut scope = ScopeState::default();
        // 1: unchanged. 2: edited here. 3: gone from here. 4: gone from here.
        // 5: edited here. 6: new here (never synced).
        let same = json!({"name": "same"});
        scope.set(
            Collection::Workflows,
            Uuid::from_u128(1),
            recorded(2, content_hash(Some(&same))),
        );
        for id in [2, 3, 4, 5] {
            scope.set(
                Collection::Workflows,
                Uuid::from_u128(id),
                recorded(id as u64, 0),
            );
        }
        let local = vec![
            wf(1, same),
            wf(2, json!({"name": "edited"})),
            wf(5, json!({"name": "edited too"})),
            wf(6, json!({"name": "new"})),
        ];
        let all = [Collection::Workflows];
        let before = plan_push(&scope, &local, &all);
        assert_eq!(
            summary(&before),
            vec![
                (2, 2, true),
                (3, 3, false),
                (4, 4, false),
                (5, 5, true),
                (6, 0, true)
            ],
            "all of these would be sent without the mark"
        );

        // 2 (edited), 3 (gone) and 6 (new) are too new; 4 and 5 are not.
        for id in [2, 3, 6] {
            scope
                .too_new
                .insert(item_key(Collection::Workflows, Uuid::from_u128(id)));
        }
        let after = plan_push(&scope, &local, &all);
        assert_eq!(
            summary(&after),
            vec![(4, 4, false), (5, 5, true)],
            "no write for the edited one, no tombstone for the missing one, and the rest unaffected"
        );
        // The mark is only about the plan: the recorded state is left as it was.
        assert_eq!(
            scope
                .get(Collection::Workflows, Uuid::from_u128(3))
                .unwrap()
                .version,
            3
        );
    }

    #[test]
    fn the_too_new_mark_is_for_one_item_in_one_collection() {
        let mut scope = ScopeState::default();
        let id = Uuid::from_u128(7);
        scope.too_new.insert(item_key(Collection::Workflows, id));
        // The same id in another collection, and another id in this one.
        for c in [Collection::Loops, Collection::Snippets] {
            scope.set(c, id, recorded(3, 0));
        }
        scope.set(Collection::Workflows, Uuid::from_u128(8), recorded(4, 0));
        let local = vec![LocalItem {
            collection: Collection::Loops,
            id,
            data: json!({"name": "edited"}),
        }];
        let plan = plan_push(
            &scope,
            &local,
            &[
                Collection::Loops,
                Collection::Snippets,
                Collection::Workflows,
            ],
        );
        let got: Vec<_> = plan
            .iter()
            .map(|p| (p.collection, p.id.as_u128(), p.data.is_some()))
            .collect();
        assert_eq!(
            got,
            vec![
                (Collection::Loops, 7, true),
                (Collection::Snippets, 7, false),
                (Collection::Workflows, 8, false),
            ]
        );
    }

    #[test]
    fn sync_state_saved_before_too_new_existed_loads_with_it_empty() {
        // A scope as an earlier muxel wrote it, and a whole state around one.
        let old_scope = r#"{"items":{},"carry":{}}"#;
        let scope: ScopeState = serde_json::from_str(old_scope).unwrap();
        assert!(scope.too_new.is_empty());
        let scope: ScopeState = serde_json::from_str("{}").unwrap();
        assert!(scope.too_new.is_empty());
        let id = Uuid::from_u128(5);
        let old_state =
            format!(r#"{{"cursor":4,"scopes":{{"{id}":{{"items":{{}},"carry":{{}}}}}}}}"#);
        let state: SyncState = serde_json::from_str(&old_state).unwrap();
        assert_eq!(state.cursor, 4);
        assert!(state.scopes[&id].too_new.is_empty());

        // And the field survives a round trip when it is set.
        let mut scope = ScopeState::default();
        scope
            .too_new
            .insert(item_key(Collection::Workflows, Uuid::from_u128(9)));
        let text = serde_json::to_string(&scope).unwrap();
        assert_eq!(serde_json::from_str::<ScopeState>(&text).unwrap(), scope);
    }

    fn local_ids(ids: &[u128]) -> HashSet<Uuid> {
        ids.iter().map(|id| Uuid::from_u128(*id)).collect()
    }

    #[test]
    fn forgetting_missing_items_leaves_everything_else_recorded() {
        let mut scope = ScopeState::default();
        let w = Collection::Workflows;
        // Workflows 1 and 2 are here, 3 and 4 are not; 5 is a recorded deletion.
        for id in [1, 2, 3, 4] {
            scope.set(w, Uuid::from_u128(id), recorded(id as u64, 9));
        }
        scope.set(
            w,
            Uuid::from_u128(5),
            ItemState {
                deleted: true,
                ..recorded(5, 9)
            },
        );
        // The same ids in another collection, and a mark on a missing workflow.
        for c in [Collection::Loops, Collection::Snippets] {
            scope.set(c, Uuid::from_u128(3), recorded(3, 9));
        }
        scope.too_new.insert(item_key(w, Uuid::from_u128(4)));
        scope.carry.insert(Uuid::from_u128(3), Default::default());
        let before = scope.clone();

        assert_eq!(scope.forget_missing(w, &local_ids(&[1, 2, 6])), 2);
        assert!(scope.get(w, Uuid::from_u128(3)).is_none());
        assert!(scope.get(w, Uuid::from_u128(4)).is_none());
        for id in [1, 2, 5] {
            let id = Uuid::from_u128(id);
            assert_eq!(scope.get(w, id), before.get(w, id), "{id}");
        }
        for c in [Collection::Loops, Collection::Snippets] {
            let id = Uuid::from_u128(3);
            assert_eq!(scope.get(c, id), before.get(c, id));
        }
        assert_eq!(scope.too_new, before.too_new);
        assert_eq!(scope.carry, before.carry);

        // Nothing left to forget: nothing is counted or changed.
        let after = scope.clone();
        assert_eq!(scope.forget_missing(w, &local_ids(&[1, 2, 6])), 0);
        assert_eq!(scope, after);
        // A record this build cannot read is not its to forget.
        scope.items.insert("not a key".into(), recorded(1, 1));
        scope
            .items
            .insert("workflows:not-a-uuid".into(), recorded(1, 1));
        assert_eq!(scope.forget_missing(w, &local_ids(&[])), 2);
        assert_eq!(scope.items.len(), 5);
    }

    #[test]
    fn an_item_whose_record_was_forgotten_is_not_deleted_by_the_push_plan() {
        let mut scope = ScopeState::default();
        let w = Collection::Workflows;
        scope.set(w, Uuid::from_u128(1), recorded(3, 0));
        let all = [w];
        assert_eq!(summary(&plan_push(&scope, &[], &all)), vec![(1, 3, false)]);
        assert_eq!(scope.forget_missing(w, &local_ids(&[])), 1);
        assert!(plan_push(&scope, &[], &all).is_empty());
    }

    #[test]
    fn stamps_follow_observed() {
        let mut s = SyncState::default();
        let d = Uuid::from_u128(2);
        s.observe(hlc(1_000));
        let mine = s.stamp(10, d);
        assert!(mine > hlc(1_000));
    }

    #[test]
    fn state_roundtrips_as_json() {
        let mut s = SyncState {
            cursor: 9,
            ..Default::default()
        };
        s.scope(Uuid::from_u128(5)).set(
            Collection::Loops,
            Uuid::from_u128(6),
            ItemState {
                version: 1,
                hlc: hlc(2),
                hash: 3,
                deleted: false,
                ..Default::default()
            },
        );
        let text = serde_json::to_string(&s).unwrap();
        assert_eq!(serde_json::from_str::<SyncState>(&text).unwrap(), s);
        assert!(s.scopes[&Uuid::from_u128(5)].knows(Uuid::from_u128(6)));
    }
}
