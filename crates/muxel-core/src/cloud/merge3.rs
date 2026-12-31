//! Three-way merge of the synced settings fields between windows.
//!
//! Each muxel window is its own process and saves its whole settings. When the
//! sync coordinator writes pulled changes to `config.toml`, another window's
//! in-memory copy is stale until it reloads — and if it saved in between, it
//! would write the pre-pull items back (and the coordinator would then push
//! that revert everywhere as a "local edit"). To prevent that, every window
//! remembers the synced fields as it last loaded or saved them (the *base*),
//! and before reloading or saving merges per item:
//!
//! - changed locally since the base → keep the local version;
//! - otherwise → take the disk version (including additions and deletions).
//!
//! The Cloud settings themselves (sync on/off, what to sync) ride along: they
//! never leave the computer, but every window must agree on them.

use serde::Serialize;
use serde::de::DeserializeOwned;
use uuid::Uuid;

use super::CloudSettings;
use super::items::{Appearance, Keybindings};
use crate::workflow::Workflow;
use crate::{Identity, Loop, RemoteHost, Runner, Settings, Snippet};

/// The settings fields cloud sync writes, plus the Cloud settings.
#[derive(Clone, Debug)]
pub struct SyncedFields {
    pub cloud: CloudSettings,
    pub runners: Vec<Runner>,
    pub snippets: Vec<Snippet>,
    pub loops: Vec<Loop>,
    pub workflows: Vec<Workflow>,
    pub remotes: Vec<RemoteHost>,
    pub identities: Vec<Identity>,
    pub appearance: Appearance,
    pub keybindings: Keybindings,
}

impl SyncedFields {
    pub fn of(s: &Settings) -> Self {
        Self {
            cloud: s.cloud.clone(),
            runners: s.runners.clone(),
            snippets: s.snippets.clone(),
            loops: s.loops.clone(),
            workflows: s.workflows.clone(),
            remotes: s.remotes.clone(),
            identities: s.identities.clone(),
            appearance: Appearance::from_settings(s),
            keybindings: Keybindings {
                keybindings: s.keybindings.clone(),
                terminal_passthrough_keys: s.terminal_passthrough_keys.clone(),
            },
        }
    }

    pub fn write_to(&self, s: &mut Settings) {
        s.cloud = self.cloud.clone();
        s.runners = self.runners.clone();
        s.snippets = self.snippets.clone();
        s.loops = self.loops.clone();
        s.workflows = self.workflows.clone();
        s.remotes = self.remotes.clone();
        s.identities = self.identities.clone();
        self.appearance.apply_to(s);
        s.keybindings = self.keybindings.keybindings.clone();
        s.terminal_passthrough_keys = self.keybindings.terminal_passthrough_keys.clone();
    }
}

fn same<T: Serialize>(a: &T, b: &T) -> bool {
    serde_json::to_value(a).ok() == serde_json::to_value(b).ok()
}

/// Per-item merge of one list keyed by id. Order follows `disk`, with items
/// only the local side added appended in their local order.
fn merge_list<T: Clone + Serialize>(
    base: &[T],
    local: &[T],
    disk: &[T],
    id: impl Fn(&T) -> Uuid,
) -> Vec<T> {
    let find = |list: &[T], k: Uuid| list.iter().find(|x| id(x) == k).cloned();
    let mut out = Vec::new();
    for d in disk {
        let k = id(d);
        match (find(base, k), find(local, k)) {
            // Changed here since the base: ours wins.
            (Some(b), Some(l)) if !same(&b, &l) => out.push(l),
            // Deleted here since the base: stays deleted unless disk changed it.
            (Some(b), None) if same(&b, d) => {}
            _ => out.push(d.clone()),
        }
    }
    for l in local {
        let k = id(l);
        if out.iter().any(|x| id(x) == k) || disk.iter().any(|x| id(x) == k) {
            continue;
        }
        match find(base, k) {
            // Added here: keep.
            None => out.push(l.clone()),
            // Deleted on disk; keep only if we changed it since.
            Some(b) if !same(&b, l) => out.push(l.clone()),
            Some(_) => {}
        }
    }
    out
}

/// Field by field (recursing into objects): a field changed here since the
/// base keeps the local value, any other takes disk's.
fn merge_value<T: Clone + Serialize + DeserializeOwned>(base: &T, local: &T, disk: &T) -> T {
    fn json(
        base: &serde_json::Value,
        local: &serde_json::Value,
        disk: &serde_json::Value,
    ) -> serde_json::Value {
        use serde_json::Value::Object;
        match (base, local, disk) {
            (Object(b), Object(l), Object(d)) => {
                let mut out = d.clone();
                for (k, lv) in l {
                    let merged = match (b.get(k), d.get(k)) {
                        (Some(bv), Some(dv)) => json(bv, lv, dv),
                        // New here, or gone on disk: keep ours.
                        _ => lv.clone(),
                    };
                    out.insert(k.clone(), merged);
                }
                Object(out)
            }
            _ if base == local => disk.clone(),
            _ => local.clone(),
        }
    }
    let (Ok(b), Ok(l), Ok(d)) = (
        serde_json::to_value(base),
        serde_json::to_value(local),
        serde_json::to_value(disk),
    ) else {
        return local.clone();
    };
    serde_json::from_value(json(&b, &l, &d)).unwrap_or_else(|_| local.clone())
}

/// Merge `local` (this window) with `disk` (what's saved now), given the
/// `base` both started from.
pub fn merge3(base: &SyncedFields, local: &SyncedFields, disk: &SyncedFields) -> SyncedFields {
    SyncedFields {
        cloud: merge_value(&base.cloud, &local.cloud, &disk.cloud),
        runners: merge_list(&base.runners, &local.runners, &disk.runners, |x| x.id),
        snippets: merge_list(&base.snippets, &local.snippets, &disk.snippets, |x| x.id),
        loops: merge_list(&base.loops, &local.loops, &disk.loops, |x| x.id),
        workflows: merge_list(&base.workflows, &local.workflows, &disk.workflows, |x| x.id),
        remotes: merge_list(&base.remotes, &local.remotes, &disk.remotes, |x| x.id),
        identities: merge_list(&base.identities, &local.identities, &disk.identities, |x| {
            x.id
        }),
        appearance: merge_value(&base.appearance, &local.appearance, &disk.appearance),
        keybindings: merge_value(
            &base.keybindings.keybindings,
            &local.keybindings.keybindings,
            &disk.keybindings.keybindings,
        )
        .pipe(|keybindings| Keybindings {
            keybindings,
            terminal_passthrough_keys: merge_value(
                &base.keybindings.terminal_passthrough_keys,
                &local.keybindings.terminal_passthrough_keys,
                &disk.keybindings.terminal_passthrough_keys,
            ),
        }),
    }
}

/// One window's view of `config.toml` for the merge: the synced fields as it
/// last loaded or saved them.
#[derive(Clone, Debug, Default)]
pub struct WindowSync {
    base: Option<SyncedFields>,
}

impl WindowSync {
    /// The window loaded or saved `s`.
    pub fn saw(&mut self, s: &Settings) {
        self.base = Some(SyncedFields::of(s));
    }

    pub fn has_base(&self) -> bool {
        self.base.is_some()
    }

    /// Fold what's on `disk` into `live`, keeping this window's changes since
    /// it last saw the file. Returns `(changed, appearance_changed)`. Without
    /// a base (never loaded), `live` wins, as a plain save always did.
    ///
    /// A `disk` that [`Settings::workflows_saved`] does not mark was last
    /// written by a muxel that does not know workflows, and says nothing about
    /// them: its side of the merge is taken to hold the base's workflows (or
    /// `live`'s, with no base), so none is deleted, added or changed by it.
    pub fn merge_disk(&mut self, live: &mut Settings, disk: &Settings) -> (bool, bool) {
        let mut disk_fields = SyncedFields::of(disk);
        let Some(base) = self.base.take() else {
            if !disk.workflows_saved {
                disk_fields.workflows = live.workflows.clone();
            }
            self.base = Some(disk_fields);
            return (false, false);
        };
        if !disk.workflows_saved {
            disk_fields.workflows = base.workflows.clone();
        }
        let local = SyncedFields::of(live);
        let merged = merge3(&base, &local, &disk_fields);
        let changed = !same_fields(&local, &merged);
        let appearance = !same(&local.appearance, &merged.appearance);
        merged.write_to(live);
        self.base = Some(disk_fields);
        (changed, appearance)
    }

    /// [`Self::merge_disk`], for a `disk` that another window started from the
    /// defaults (see [`Settings::defaults_since`]). What it lacks, and what is
    /// still as the defaults have it, says nothing about the settings here, and
    /// every item this window has stays as it is. What was added there, and an
    /// option that was changed there, is taken. The file is left for this window to
    /// save over.
    pub fn merge_stand_in(&mut self, live: &mut Settings, disk: &Settings) -> (bool, bool) {
        let local = SyncedFields::of(live);
        let base = self.base.take().unwrap_or_else(|| local.clone());
        let settings = Settings::default();
        let defaults = SyncedFields::of(&settings);
        let mut told = SyncedFields::of(disk);
        // Every start makes the built-in ones with ids of their own.
        told.snippets.retain(|s| {
            let built_in = |d: &Snippet| {
                same(
                    &Snippet {
                        id: s.id,
                        ..d.clone()
                    },
                    s,
                )
            };
            !defaults.snippets.iter().any(built_in)
        });
        told.runners.retain(|r| {
            let built_in = |d: &Runner| {
                same(
                    &Runner {
                        id: r.id,
                        ..d.clone()
                    },
                    r,
                )
            };
            !defaults.runners.iter().any(built_in)
        });
        // The presets too, so one from there is found here by its name.
        let own_preset = |id: &mut Option<Uuid>| {
            let theirs = disk.presets.iter().find(|p| Some(p.id) == *id);
            if let Some(theirs) = theirs
                && let Some(own) = live.presets.iter().find(|p| p.name == theirs.name)
            {
                *id = Some(own.id);
            }
        };
        told.runners
            .iter_mut()
            .for_each(|r| own_preset(&mut r.preset_id));
        told.loops
            .iter_mut()
            .for_each(|l| own_preset(&mut l.preset_id));
        for w in &mut told.workflows {
            own_preset(&mut w.author.preset_id);
            for review in &mut w.reviews {
                own_preset(&mut review.agent.preset_id);
            }
        }
        let told = SyncedFields {
            cloud: merge_value(&defaults.cloud, &told.cloud, &base.cloud),
            runners: with_added(&base.runners, told.runners, |x| x.id),
            snippets: with_added(&base.snippets, told.snippets, |x| x.id),
            loops: with_added(&base.loops, told.loops, |x| x.id),
            workflows: with_added(&base.workflows, told.workflows, |x| x.id),
            remotes: with_added(&base.remotes, told.remotes, |x| x.id),
            identities: with_added(&base.identities, told.identities, |x| x.id),
            appearance: merge_value(&defaults.appearance, &told.appearance, &base.appearance),
            keybindings: Keybindings {
                keybindings: merge_value(
                    &defaults.keybindings.keybindings,
                    &told.keybindings.keybindings,
                    &base.keybindings.keybindings,
                ),
                terminal_passthrough_keys: merge_value(
                    &defaults.keybindings.terminal_passthrough_keys,
                    &told.keybindings.terminal_passthrough_keys,
                    &base.keybindings.terminal_passthrough_keys,
                ),
            },
        };
        let merged = merge3(&base, &local, &told);
        let changed = !same_fields(&local, &merged);
        let appearance = !same(&local.appearance, &merged.appearance);
        merged.write_to(live);
        // Until it is saved, this window's own are still what it last saw.
        self.base = Some(base);
        (changed, appearance)
    }
}

/// `base`, then the items only `told` has.
fn with_added<T: Clone>(base: &[T], mut told: Vec<T>, id: impl Fn(&T) -> Uuid) -> Vec<T> {
    told.retain(|t| !base.iter().any(|b| id(b) == id(t)));
    [base.to_vec(), told].concat()
}

fn same_fields(a: &SyncedFields, b: &SyncedFields) -> bool {
    same(&a.cloud, &b.cloud)
        && same(&a.runners, &b.runners)
        && same(&a.snippets, &b.snippets)
        && same(&a.loops, &b.loops)
        && same(&a.workflows, &b.workflows)
        && same(&a.remotes, &b.remotes)
        && same(&a.identities, &b.identities)
        && same(&a.appearance, &b.appearance)
        && same(&a.keybindings, &b.keybindings)
}

trait Pipe: Sized {
    fn pipe<R>(self, f: impl FnOnce(Self) -> R) -> R {
        f(self)
    }
}
impl<T> Pipe for T {}

#[cfg(test)]
mod tests {
    use super::{SyncedFields, WindowSync, merge3};
    use crate::cloud::items::{Appearance, Keybindings};
    use crate::cloud::{ActivityPrivacy, CloudSettings, SyncCategories, SyncMode};
    use crate::workflow::{
        ChainTrigger, ChainWhen, DayMask, Isolation, OnPass, ReviewStep, StepAgent, TimeOfDay,
        Trigger, Workflow, WorkflowSchedule,
    };
    use crate::{Identity, KeyBindingCfg, Loop, RemoteHost, Runner, Settings, Snippet};
    use uuid::Uuid;

    fn snip(name: &str, text: &str) -> Snippet {
        let mut s = Snippet::defaults().remove(0);
        s.id = uuid::Uuid::new_v4();
        s.name = name.into();
        s.text = text.into();
        s
    }

    #[test]
    fn pulled_changes_survive_a_stale_window_saving() {
        let base = Settings {
            snippets: vec![snip("a", "old")],
            ..Default::default()
        };
        // Disk got a pulled edit; this window only changed the theme.
        let mut disk = base.clone();
        disk.snippets[0].text = "pulled".into();
        let mut local = base.clone();
        local.theme = "Nord".into();
        let m = merge3(
            &SyncedFields::of(&base),
            &SyncedFields::of(&local),
            &SyncedFields::of(&disk),
        );
        assert_eq!(m.snippets[0].text, "pulled");
        assert_eq!(m.appearance.theme, "Nord");
    }

    #[test]
    fn local_edits_adds_and_deletes_win_over_untouched_disk() {
        let base = Settings {
            snippets: vec![snip("a", "1"), snip("b", "2"), snip("c", "3")],
            ..Default::default()
        };
        let mut local = base.clone();
        local.snippets[0].text = "edited here".into();
        local.snippets.remove(1);
        local.snippets.push(snip("d", "added here"));
        let mut disk = base.clone();
        disk.snippets.push(snip("e", "added there"));
        let m = merge3(
            &SyncedFields::of(&base),
            &SyncedFields::of(&local),
            &SyncedFields::of(&disk),
        );
        let names: Vec<_> = m.snippets.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, vec!["a", "c", "e", "d"]);
        assert_eq!(m.snippets[0].text, "edited here");
    }

    #[test]
    fn deleted_on_disk_stays_deleted_unless_edited_here() {
        let base = Settings {
            snippets: vec![snip("a", "1"), snip("b", "2")],
            ..Default::default()
        };
        let mut disk = base.clone();
        disk.snippets.clear();
        let mut local = base.clone();
        local.snippets[1].text = "edited".into();
        let m = merge3(
            &SyncedFields::of(&base),
            &SyncedFields::of(&local),
            &SyncedFields::of(&disk),
        );
        let names: Vec<_> = m.snippets.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, vec!["b"]);
    }

    #[test]
    fn defaults_saved_by_another_window_delete_nothing_here() {
        let host: RemoteHost = serde_json::from_value(serde_json::json!({
            "id": Uuid::new_v4(), "name": "box", "hostname": "box.example",
        }))
        .unwrap();
        let mine = Settings {
            snippets: vec![snip("a", "1"), snip("b", "2")],
            remotes: vec![host],
            keybindings: vec![KeyBindingCfg {
                action: "split".into(),
                keystroke: "ctrl-d".into(),
            }],
            theme: "Nord".into(),
            cloud: CloudSettings {
                enabled: true,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut sync = WindowSync::default();
        sync.saw(&mine);
        // The other window's own additions, made on top of the defaults.
        let mut disk = Settings::default();
        assert!(!disk.snippets.is_empty() && !disk.runners.is_empty());
        disk.snippets.push(snip("c", "3"));
        disk.theme_mode = "light".into();

        let mut live = mine.clone();
        assert_eq!(sync.merge_stand_in(&mut live, &disk), (true, true));
        let names: Vec<_> = live.snippets.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, vec!["a", "b", "c"], "no second set of built-in ones");
        assert_eq!(live.runners.len(), mine.runners.len());
        assert_eq!((live.remotes.len(), live.keybindings.len()), (1, 1));
        assert_eq!(
            (live.theme.as_str(), live.theme_mode.as_str()),
            ("Nord", "light")
        );
        assert!(live.cloud.enabled);

        // Again, as when saving it failed, takes nothing away.
        let kept = live.clone();
        assert_eq!(sync.merge_stand_in(&mut live, &disk), (false, false));
        assert!(super::same(&live.snippets, &kept.snippets));

        // The other window takes it in as any save, its built-in ones included.
        let mut other = WindowSync::default();
        other.saw(&disk);
        let mut theirs = disk.clone();
        other.merge_disk(&mut theirs, &live);
        assert!(super::same(&theirs.snippets, &live.snippets));
        assert_eq!(theirs.remotes.len(), 1);
    }

    /// What this window has stays its own, saved or not, whatever a sync made of it
    /// in the other window. A preset that has another id there is found by its name.
    #[test]
    fn a_stand_in_changes_nothing_that_is_here_and_adds_what_is_new() {
        let mine = Settings {
            snippets: vec![snip("a", "1"), snip("b", "2"), snip("c", "3")],
            loops: vec![Loop::new("nightly", Uuid::new_v4())],
            workflows: vec![Workflow::new("review", Uuid::new_v4())],
            theme: "Nord".into(),
            ..Default::default()
        };
        let mut sync = WindowSync::default();
        sync.saw(&mine);
        let mut disk = Settings {
            snippets: mine.snippets.clone(),
            loops: mine.loops.clone(),
            workflows: mine.workflows.clone(),
            ..Default::default()
        };
        let preset = |s: &Settings, name: &str| {
            let preset = s.presets.iter().find(|p| p.name == name);
            Some(preset.expect("a built-in preset").id)
        };
        assert_ne!(preset(&disk, "Codex"), preset(&mine, "Codex"));
        disk.loops[0].enabled = false;
        disk.loops[0].preset_id = preset(&disk, "Codex");
        disk.snippets[2].text = "4".into();
        let mut added = Loop::new("added", Uuid::new_v4());
        added.preset_id = preset(&disk, "Codex");
        disk.loops.push(added);
        let mut added = Workflow::new("added", Uuid::new_v4());
        added.author.preset_id = preset(&disk, "Codex");
        disk.workflows.push(added);

        let mut live = mine.clone();
        live.snippets.remove(0);
        live.snippets[0].text = "5".into();
        live.theme = "Dusk".into();
        sync.merge_stand_in(&mut live, &disk);
        let texts: Vec<_> = live.snippets.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(texts, vec!["5", "3"]);
        assert_eq!(live.theme, "Dusk");
        assert!(super::same(&live.loops[0], &mine.loops[0]));
        assert!(super::same(&live.workflows[0], &mine.workflows[0]));
        assert_eq!(live.loops[1].preset_id, preset(&mine, "Codex"));
        assert_eq!(live.workflows[1].author.preset_id, preset(&mine, "Codex"));
    }

    /// Two windows of one profile sharing `config.toml` (`disk`). A window
    /// saves by merging with disk, then writing; it reloads (on a stamp
    /// change) by merging without writing.
    struct Window {
        live: Settings,
        sync: WindowSync,
    }

    impl Window {
        fn open(disk: &Settings) -> Self {
            let mut sync = WindowSync::default();
            sync.saw(disk);
            Window {
                live: disk.clone(),
                sync,
            }
        }
        fn save(&mut self, disk: &mut Settings) {
            self.sync.merge_disk(&mut self.live, disk);
            *disk = self.live.clone();
            self.sync.saw(disk);
        }
        fn reload(&mut self, disk: &Settings) {
            self.sync.merge_disk(&mut self.live, disk);
        }
    }

    #[test]
    fn a_stale_window_never_reverts_what_another_saved() {
        let mut disk = Settings::default();
        let mut a = Window::open(&disk);
        let mut b = Window::open(&disk);
        // A signs in and its coordinator pulls a snippet and a theme.
        a.live.cloud.enabled = true;
        a.live.snippets.push(snip("pulled", "x"));
        a.live.theme = "Nord".into();
        a.save(&mut disk);
        // B missed the stamp and saves an unrelated edit.
        b.live.font_size += 1.0;
        b.save(&mut disk);
        assert!(disk.cloud.enabled, "B turned sync back off");
        assert!(disk.snippets.iter().any(|s| s.name == "pulled"));
        assert_eq!(disk.theme, "Nord");
        assert_eq!(disk.font_size, Settings::default().font_size + 1.0);
        // A reloads and sees B's change.
        a.reload(&disk);
        assert_eq!(a.live.font_size, disk.font_size);
    }

    #[test]
    fn pausing_in_one_window_reaches_the_coordinator() {
        let mut disk = Settings::default();
        disk.cloud.enabled = true;
        let mut coord = Window::open(&disk);
        let mut other = Window::open(&disk);
        other.live.cloud.enabled = false;
        other.save(&mut disk);
        coord.reload(&disk);
        assert!(!coord.live.cloud.enabled);
        // And the coordinator's next save doesn't switch it back on.
        coord.live.snippets.push(snip("new", "y"));
        coord.save(&mut disk);
        assert!(!disk.cloud.enabled);
    }

    fn workflow(name: &str) -> Workflow {
        let mut w = Workflow::new(name, Uuid::from_u128(42));
        w.id = Uuid::new_v4();
        w.prompt = "Tidy up.".into();
        w
    }

    #[test]
    fn a_pulled_workflow_survives_a_stale_window_saving() {
        let mut disk = Settings::default();
        let mut coordinator = Window::open(&disk);
        let mut stale = Window::open(&disk);
        // The coordinator pulls a workflow and saves.
        coordinator.live.workflows.push(workflow("pulled"));
        coordinator.save(&mut disk);
        // The other window never saw it and saves an unrelated edit.
        stale.live.font_size += 1.0;
        stale.save(&mut disk);
        let names: Vec<_> = disk.workflows.iter().map(|w| w.name.as_str()).collect();
        assert_eq!(names, ["pulled"], "the stale window reverted the pull");
        assert_eq!(disk.font_size, Settings::default().font_size + 1.0);
        // And it is in the stale window's own copy once it reloads.
        stale.reload(&disk);
        assert_eq!(stale.live.workflows.len(), 1);

        // The same through the merge itself, with a copy from before the pull.
        let base = Settings::default();
        let mut pulled = base.clone();
        pulled.workflows.push(workflow("pulled"));
        let mut stale = base.clone();
        stale.theme = "Nord".into();
        let m = merge3(
            &SyncedFields::of(&base),
            &SyncedFields::of(&stale),
            &SyncedFields::of(&pulled),
        );
        assert_eq!(m.workflows.len(), 1);
        assert_eq!(m.workflows[0].name, "pulled");
        assert_eq!(m.appearance.theme, "Nord");
    }

    #[test]
    fn a_pulled_edit_or_deletion_of_a_workflow_reaches_a_window_that_did_not_touch_it() {
        let (keep, edit, drop) = (workflow("keep"), workflow("edit"), workflow("drop"));
        let base = Settings {
            workflows: vec![keep.clone(), edit.clone(), drop.clone()],
            ..Default::default()
        };
        let mut disk = base.clone();
        disk.workflows[1].prompt = "pulled edit".into();
        disk.workflows.remove(2);
        let mut local = base.clone();
        local.theme = "Nord".into();
        let m = merge3(
            &SyncedFields::of(&base),
            &SyncedFields::of(&local),
            &SyncedFields::of(&disk),
        );
        let seen: Vec<_> = m
            .workflows
            .iter()
            .map(|w| (w.name.as_str(), w.prompt.as_str()))
            .collect();
        assert_eq!(seen, [("keep", "Tidy up."), ("edit", "pulled edit")]);
    }

    #[test]
    fn an_enabled_toggle_made_in_this_window_is_not_reverted() {
        let toggled = workflow("toggled");
        let mut disk = Settings {
            workflows: vec![toggled.clone()],
            ..Default::default()
        };
        let mut here = Window::open(&disk);
        let mut coordinator = Window::open(&disk);
        // The user switches it on here; the coordinator meanwhile pulls
        // another workflow and saves.
        here.live.workflows[0].enabled = true;
        coordinator.live.workflows.push(workflow("pulled"));
        coordinator.save(&mut disk);
        here.save(&mut disk);
        let find = |name: &str| disk.workflows.iter().find(|w| w.name == name).unwrap();
        assert!(find("toggled").enabled, "the toggle was reverted");
        assert!(!find("pulled").enabled);
        // The coordinator reloads and keeps what the user chose.
        coordinator.reload(&disk);
        assert!(coordinator.live.workflows[0].enabled);
        assert_eq!(coordinator.live.workflows.len(), 2);
        // Switching it off here is a change too.
        here.live.workflows[0].enabled = false;
        here.save(&mut disk);
        coordinator.reload(&disk);
        assert!(!coordinator.live.workflows[0].enabled);

        // Directly: ours wins over a disk copy that did not change.
        let base = Settings {
            workflows: vec![toggled.clone()],
            ..Default::default()
        };
        let mut local = base.clone();
        local.workflows[0].enabled = true;
        let m = merge3(
            &SyncedFields::of(&base),
            &SyncedFields::of(&local),
            &SyncedFields::of(&base),
        );
        assert!(m.workflows[0].enabled);
    }

    #[test]
    fn a_pulled_switch_off_reaches_a_window_that_did_not_change_it() {
        // The pull switched a widened workflow off; a window that only
        // changed the theme must not turn it back on.
        let mut on = workflow("widened");
        on.enabled = true;
        let base = Settings {
            workflows: vec![on],
            ..Default::default()
        };
        let mut disk = base.clone();
        disk.workflows[0].enabled = false;
        disk.workflows[0].isolation = Isolation::InPlace;
        let mut local = base.clone();
        local.theme = "Nord".into();
        let m = merge3(
            &SyncedFields::of(&base),
            &SyncedFields::of(&local),
            &SyncedFields::of(&disk),
        );
        assert!(!m.workflows[0].enabled);
        assert_eq!(m.workflows[0].isolation, Isolation::InPlace);
    }

    #[test]
    fn a_workflow_change_alone_counts_as_a_change() {
        let base = Settings::default();
        let mut sync = WindowSync::default();
        sync.saw(&base);
        let mut live = base.clone();
        let mut disk = base.clone();
        disk.workflows.push(workflow("pulled"));
        let (changed, appearance) = sync.merge_disk(&mut live, &disk);
        assert!(changed && !appearance);
        assert_eq!(live.workflows.len(), 1);
        // Seen once, it is no longer a change.
        let (changed, _) = sync.merge_disk(&mut live, &disk);
        assert!(!changed);
    }

    /// Everything a workflow has but command steps, none of it at its default.
    fn busy_workflow() -> Workflow {
        let step = |n: u128| StepAgent {
            preset_id: Some(Uuid::from_u128(n)),
            preset_name: Some(format!("preset {n}")),
            model: Some("m".into()),
            effort: Some("e".into()),
            auto_mode_presses: 3,
        };
        Workflow {
            id: Uuid::from_u128(1),
            name: "busy".into(),
            project_id: Uuid::from_u128(2),
            project_key: Some("name:busy".into()),
            project_name: "Busy".into(),
            prompt: "p".into(),
            author: step(10),
            reviews: vec![ReviewStep {
                id: Uuid::from_u128(3),
                name: "r".into(),
                agent: step(11),
                prompt: "rp".into(),
            }],
            commands: Vec::new(),
            max_fix_rounds: 2,
            isolation: Isolation::InPlace,
            schedule: WorkflowSchedule {
                trigger: Trigger::At {
                    times: vec![TimeOfDay { hour: 1, minute: 2 }],
                },
                days: DayMask::WEEKDAYS,
            },
            only_when_changed: true,
            max_runs_per_day: 5,
            step_timeout_minutes: 7,
            on_pass: OnPass::DraftPr,
            task_on_changes: true,
            after: Some(ChainTrigger {
                workflow_id: Uuid::from_u128(4),
                when: ChainWhen::Passed,
            }),
            keep_panes: true,
            enabled: true,
        }
    }

    /// One `(name, debug text)` per field of `f`. The destructuring has no
    /// `..`, so a field added to `SyncedFields` stops this compiling until the
    /// tests below cover it.
    fn fields(f: &SyncedFields) -> Vec<(&'static str, String)> {
        let SyncedFields {
            cloud,
            runners,
            snippets,
            loops,
            workflows,
            remotes,
            identities,
            appearance,
            keybindings,
        } = f;
        vec![
            ("cloud", format!("{cloud:?}")),
            ("runners", format!("{runners:?}")),
            ("snippets", format!("{snippets:?}")),
            ("loops", format!("{loops:?}")),
            ("workflows", format!("{workflows:?}")),
            ("remotes", format!("{remotes:?}")),
            ("identities", format!("{identities:?}")),
            ("appearance", format!("{appearance:?}")),
            ("keybindings", format!("{keybindings:?}")),
        ]
    }

    /// A `SyncedFields` with every field away from what a new profile has.
    fn every_field_set() -> SyncedFields {
        let blank = SyncedFields::of(&Settings::default());
        SyncedFields {
            cloud: CloudSettings {
                enabled: true,
                account_label: "someone@example.test".into(),
                server_url: "https://sync.example.test".into(),
                interval_secs: 90,
                categories: SyncCategories {
                    runners: SyncMode::Pull,
                    loops: SyncMode::Push,
                    snippets: SyncMode::Off,
                    hosts: SyncMode::Pull,
                    appearance: SyncMode::Push,
                    keybindings: SyncMode::TwoWay,
                    tasks: SyncMode::Off,
                    workflows: SyncMode::Pull,
                },
                privacy: ActivityPrivacy {
                    agent_status: false,
                    branch: false,
                    task_titles: false,
                    prompts: true,
                },
            },
            runners: vec![Runner {
                id: Uuid::from_u128(11),
                name: "Review".into(),
                preset_id: Some(Uuid::from_u128(12)),
                auto_mode_presses: 2,
                prompt: "Review it.".into(),
                placement: crate::RunnerPlacement::default(),
                require_input: false,
            }],
            snippets: vec![Snippet {
                id: Uuid::from_u128(13),
                name: "deploy".into(),
                text: "make deploy".into(),
                submit: true,
            }],
            loops: vec![Loop::new("nightly", Uuid::from_u128(14))],
            workflows: vec![busy_workflow()],
            remotes: vec![RemoteHost::new("box", "box.example.test")],
            identities: vec![Identity::new("work")],
            appearance: Appearance {
                theme: "Nord".into(),
                theme_mode: "dark".into(),
                language: Some("fr".into()),
                font_family: "Some Mono".into(),
                font_size: 17.0,
                ui_font_size: 15.0,
                zoom: 1.5,
                pane_border: "thick".into(),
                cursor_shape: "beam".into(),
                diff_split_view: !blank.appearance.diff_split_view,
                editor_font_family: "Other Mono".into(),
                editor_font_size: 19.0,
                editor_tab_size: 3,
                editor_soft_wrap: !blank.appearance.editor_soft_wrap,
                editor_line_numbers: !blank.appearance.editor_line_numbers,
                editor_indent_guides: !blank.appearance.editor_indent_guides,
            },
            keybindings: Keybindings {
                keybindings: vec![KeyBindingCfg {
                    action: "split".into(),
                    keystroke: "ctrl-d".into(),
                }],
                terminal_passthrough_keys: vec!["ctrl-q".into()],
            },
        }
    }

    #[test]
    fn every_synced_field_survives_of_write_to_of() {
        let full = every_field_set();
        // The data is non-default in every field, or the rest proves nothing.
        let blank = SyncedFields::of(&Settings::default());
        for ((name, set), (_, default)) in fields(&full).into_iter().zip(fields(&blank)) {
            assert_ne!(set, default, "{name} is still its default in the test");
        }
        let mut s = Settings::default();
        full.write_to(&mut s);
        let again = SyncedFields::of(&s);
        for ((name, before), (_, after)) in fields(&full).into_iter().zip(fields(&again)) {
            assert_eq!(before, after, "{name} did not survive of / write_to / of");
        }
    }

    #[test]
    fn every_synced_field_is_merged_from_both_sides() {
        let full = every_field_set();
        let blank = SyncedFields::of(&Settings::default());
        // Changed only here: this window's copy is kept.
        let merged = merge3(&blank, &full, &blank);
        for ((name, want), (_, got)) in fields(&full).into_iter().zip(fields(&merged)) {
            assert_eq!(want, got, "{name}: a change made here was lost");
        }
        // Changed only on disk: the disk's copy is taken.
        let merged = merge3(&blank, &blank, &full);
        for ((name, want), (_, got)) in fields(&full).into_iter().zip(fields(&merged)) {
            assert_eq!(want, got, "{name}: a change on disk was lost");
        }
        // Changed on neither side: nothing happens.
        let merged = merge3(&full, &full, &full);
        for ((name, want), (_, got)) in fields(&full).into_iter().zip(fields(&merged)) {
            assert_eq!(want, got, "{name} changed in a merge of nothing");
        }
    }

    /// `settings` as a muxel that does not know workflows saves them: no
    /// workflows, and not the mark that says the writer knew them.
    fn saved_without_workflows(settings: &Settings) -> Settings {
        let mut older = settings.clone();
        older.workflows.clear();
        older.workflows_saved = false;
        older
    }

    #[test]
    fn a_file_saved_by_a_muxel_without_workflows_does_not_delete_this_windows() {
        let (keep, other) = (workflow("keep"), workflow("other"));
        let disk = Settings {
            workflows: vec![keep.clone(), other.clone()],
            snippets: vec![snip("a", "1"), snip("b", "2")],
            ..Default::default()
        };
        let mut window = Window::open(&disk);
        // The older muxel saves with a theme, a snippet added and an edit.
        let mut older = saved_without_workflows(&disk);
        older.theme = "Nord".into();
        older.snippets.push(snip("added elsewhere", "3"));
        older.snippets[1].text = "edited elsewhere".into();
        // This window meanwhile deleted a snippet and changed a setting.
        window.live.snippets.remove(0);
        window.live.font_size += 1.0;

        let (changed, appearance) = window.sync.merge_disk(&mut window.live, &older);
        assert!(changed && appearance);
        assert_eq!(window.live.workflows, vec![keep.clone(), other.clone()]);
        // Every other field merges as it always did.
        assert_eq!(window.live.theme, "Nord");
        assert_eq!(window.live.font_size, Settings::default().font_size + 1.0);
        let snippets: Vec<_> = window
            .live
            .snippets
            .iter()
            .map(|s| (s.name.as_str(), s.text.as_str()))
            .collect();
        assert_eq!(
            snippets,
            [("b", "edited elsewhere"), ("added elsewhere", "3")]
        );

        // The window's next save writes them back, with the mark.
        let mut on_disk = older;
        window.save(&mut on_disk);
        assert_eq!(on_disk.workflows, vec![keep, other]);
        assert!(on_disk.workflows_saved);
        assert_eq!(on_disk.theme, "Nord");
    }

    #[test]
    fn a_file_saved_by_a_muxel_without_workflows_does_not_undo_what_this_window_changed() {
        let (keep, edit) = (workflow("keep"), workflow("edit"));
        let disk = Settings {
            workflows: vec![keep.clone(), edit.clone()],
            ..Default::default()
        };
        let mut window = Window::open(&disk);
        let older = saved_without_workflows(&disk);
        // Added, edited and deleted here, none of it saved yet.
        let added = workflow("added");
        window.live.workflows.push(added.clone());
        window.live.workflows[1].prompt = "edited here".into();
        window.live.workflows.remove(0);

        let (changed, _) = window.sync.merge_disk(&mut window.live, &older);
        assert!(!changed, "the older file has nothing to say about them");
        let mut edited = edit;
        edited.prompt = "edited here".into();
        assert_eq!(window.live.workflows, vec![edited.clone(), added.clone()]);
        // And it stays so however often that copy is read again.
        for _ in 0..3 {
            window.sync.merge_disk(&mut window.live, &older);
        }
        assert_eq!(window.live.workflows, vec![edited, added]);

        // The same through the merge: the disk side is the base's workflows.
        let base = SyncedFields::of(&disk);
        let local = SyncedFields::of(&window.live);
        let mut on_disk = SyncedFields::of(&older);
        on_disk.workflows = base.workflows.clone();
        assert_eq!(merge3(&base, &local, &on_disk).workflows, local.workflows);
    }

    #[test]
    fn a_file_with_the_mark_still_deletes_what_another_window_deleted() {
        let (keep, gone) = (workflow("keep"), workflow("gone"));
        let mut disk = Settings {
            workflows: vec![keep.clone(), gone],
            ..Default::default()
        };
        assert!(disk.workflows_saved);
        let mut window = Window::open(&disk);
        // Another window, which knows workflows, deletes one and saves.
        disk.workflows.remove(1);
        let (changed, _) = window.sync.merge_disk(&mut window.live, &disk);
        assert!(changed);
        assert_eq!(window.live.workflows, vec![keep]);
        // Written with the mark and none left, it deletes the last one too.
        disk.workflows.clear();
        window.reload(&disk);
        assert!(window.live.workflows.is_empty());
    }

    #[test]
    fn without_a_base_a_file_without_the_mark_starts_the_base_from_this_windows_workflows() {
        let kept = workflow("kept");
        let mut live = Settings {
            workflows: vec![kept.clone()],
            ..Default::default()
        };
        let older = saved_without_workflows(&Settings::default());
        let mut sync = WindowSync::default();
        assert_eq!(sync.merge_disk(&mut live, &older), (false, false));
        assert_eq!(live.workflows, vec![kept]);
        // The base holds the workflow, so a file from a muxel that knows
        // workflows, and has none, is a deletion that reaches this window.
        let knowing = Settings::default();
        let (changed, _) = sync.merge_disk(&mut live, &knowing);
        assert!(changed);
        assert!(live.workflows.is_empty());

        // A file with the mark and no base: this window's copy is left alone.
        let mut live = Settings {
            workflows: vec![workflow("mine")],
            ..Default::default()
        };
        let mut sync = WindowSync::default();
        assert_eq!(sync.merge_disk(&mut live, &knowing), (false, false));
        assert_eq!(live.workflows.len(), 1);
        let (changed, _) = sync.merge_disk(&mut live, &knowing);
        assert!(!changed, "added here since the base, and kept");
        assert_eq!(live.workflows.len(), 1);
    }

    /// A named way to copy one synced field from one `Settings` to another.
    type Take = (&'static str, fn(&mut Settings, &Settings));

    #[test]
    fn a_change_to_any_synced_field_is_reported_by_merge_disk() {
        let blank = Settings::default();
        let mut disk = Settings::default();
        every_field_set().write_to(&mut disk);
        // Each field on its own, so one that `same_fields` forgets is caught.
        let one_at_a_time: [Take; 9] = [
            ("cloud", |live, disk| live.cloud = disk.cloud.clone()),
            ("runners", |live, disk| live.runners = disk.runners.clone()),
            ("snippets", |live, disk| {
                live.snippets = disk.snippets.clone();
            }),
            ("loops", |live, disk| live.loops = disk.loops.clone()),
            ("workflows", |live, disk| {
                live.workflows = disk.workflows.clone();
            }),
            ("remotes", |live, disk| live.remotes = disk.remotes.clone()),
            ("identities", |live, disk| {
                live.identities = disk.identities.clone();
            }),
            ("appearance", |live, disk| live.theme = disk.theme.clone()),
            ("keybindings", |live, disk| {
                live.keybindings = disk.keybindings.clone();
            }),
        ];
        for (name, take) in one_at_a_time {
            let mut sync = WindowSync::default();
            sync.saw(&blank);
            let mut on_disk = blank.clone();
            take(&mut on_disk, &disk);
            let mut live = blank.clone();
            let (changed, _) = sync.merge_disk(&mut live, &on_disk);
            assert!(changed, "a change to {name} was not reported");
        }
    }
}
