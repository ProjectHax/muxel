//! The engine against a real server implementing the protocol. Ignored by
//! default; run with a server and device tokens:
//!
//! ```sh
//! MUXEL_CLOUD_LIVE='{"url":"http://localhost:8000","owner_a":"mxd_…","owner_b":"mxd_…",
//!                   "member":"mxd_…","assignee":"mxd_…"}' \
//!   cargo test -p muxel-cloud --test live -- --ignored --nocapture
//! ```
//!
//! `owner_a`/`owner_b` are two devices of one user who owns a paid team that
//! `member` and `assignee` belong to (with those roles). Accounts must be fresh.

use std::collections::HashMap;

use muxel_cloud::account;
use muxel_cloud::api::{Client, Http, Scope, ScopeKind};
use muxel_cloud::crypto;
use muxel_cloud::engine::{
    Engine, EngineState, Input, Output, Session, TeamSettingWrite, TeamView, apply_deltas,
};
use muxel_core::Settings;
use muxel_core::cloud::CloudSettings;
use muxel_core::cloud::activity::{AgentActivity, Presence, ProjectActivity};
use muxel_core::cloud::items::{Collection, Resolver, WorkflowItem, extract, team_library};
use muxel_core::cloud::tasks::{ProgressNote, Task};
use muxel_core::workflow::{
    ChainTrigger, ChainWhen, Isolation, OnPass, ReviewStep, StepAgent, Workflow,
};
use serde_json::Value;
use uuid::Uuid;

struct Dev {
    session: Session,
    client: Client<Http>,
    state: EngineState,
    settings: Settings,
    personal: Vec<Task>,
    team: HashMap<Uuid, Vec<Task>>,
    /// Every local project as `(id, portable key)`, as a workflow resolves them.
    projects: Vec<(Uuid, String)>,
}

/// Sign in a device the way muxel does: `setup` with whatever AUK this device
/// has; a second device of an account unlocks with the Recovery Key.
fn dev(url: &str, token: &str, recovery: Option<&str>) -> (Dev, Option<String>) {
    let client = Client::new(Http::new(url), Some(token.to_string()));
    let (account, auk, shown) = match account::setup(&client, None).expect("setup") {
        account::Setup::Ready {
            account,
            auk,
            created,
        } => (account, auk, created.map(|rk| rk.display())),
        account::Setup::NeedsRecovery { account } => {
            let typed = recovery.expect("an existing account needs its Recovery Key");
            assert!(account::recover(&account, "MXL-0000-0000-0000-0000-0000-0000-00").is_err());
            let auk = account::recover(&account, typed).expect("recover");
            (account, auk, None)
        }
    };
    // A new Recovery Key replaces the old one.
    if let Some(old) = &shown {
        let (rk, bundle) = account::new_recovery_key(&client, &account, &auk).expect("rotate");
        let fetched = client.account_keys().unwrap().unwrap();
        assert_eq!(fetched, bundle);
        let rotated = account::AccountFile {
            bundle,
            ..account.clone()
        };
        assert!(account::recover(&rotated, old).is_err());
        account::recover(&rotated, &rk.display()).expect("new key opens it");
        return finish(client, rotated, auk, Some(rk.display()));
    }
    finish(client, account, auk, shown)
}

fn finish(
    client: Client<Http>,
    account: account::AccountFile,
    auk: muxel_cloud::crypto::Key,
    shown: Option<String>,
) -> (Dev, Option<String>) {
    // With the AUK stored, setup unlocks straight away.
    let again = account::setup(&client, account::decode_auk(&account::encode_auk(&auk)));
    assert!(matches!(
        again,
        Ok(account::Setup::Ready { created: None, .. })
    ));
    let d = Dev {
        session: account::session(&account, &auk).unwrap(),
        client,
        state: EngineState::default(),
        settings: Settings::default(),
        personal: Vec::new(),
        team: HashMap::new(),
        projects: Vec::new(),
    };
    (d, shown)
}

/// One cycle that also shares `writes` with their teams, leaving per-item
/// errors to the caller.
fn cycle_any(d: &mut Dev, presence: &[(Uuid, Presence)], writes: &[TeamSettingWrite]) -> Output {
    let cloud = CloudSettings {
        enabled: true,
        ..Default::default()
    };
    let engine = Engine {
        client: &d.client,
        session: &d.session,
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let input = Input {
        cloud: &cloud,
        settings: &d.settings,
        projects: &d.projects,
        personal_tasks: &d.personal,
        team_tasks: &d.team,
        team_setting_writes: writes,
        member_decisions: &[],
        presence,
        task_deletions: &[],
        recheck_workflows: false,
        now_ms: now,
    };
    let out = engine.cycle(&input, &mut d.state).expect("cycle");
    apply_deltas(
        &mut d.settings,
        &out.settings_changes,
        &d.projects,
        &d.state,
    );
    if let Some(t) = &out.personal_tasks {
        d.personal = t.clone();
    }
    for (k, v) in &out.team_tasks {
        d.team.insert(*k, v.clone());
    }
    out
}

fn cycle(d: &mut Dev, presence: &[(Uuid, Presence)]) -> Output {
    let out = cycle_any(d, presence, &[]);
    assert!(out.errors.is_empty(), "errors: {:?}", out.errors);
    out
}

/// A cycle that also shares `writes` with their teams.
fn cycle_writing(d: &mut Dev, writes: &[TeamSettingWrite]) -> Output {
    let out = cycle_any(d, &[], writes);
    assert!(out.errors.is_empty(), "errors: {:?}", out.errors);
    out
}

// ---------------------------------------------------------------------------
// Workflows: the `workflows` collection, in the personal scope and in a team's
// settings scope. The in-memory server of tests/engine.rs takes whatever it is
// sent; only this proves the real one lists, accepts and refuses it as it should.
// ---------------------------------------------------------------------------

/// The project of a workflow on each of the owner's devices: one key, two ids.
const PROJECT_A: Uuid = Uuid::from_u128(0xa0);
const PROJECT_B: Uuid = Uuid::from_u128(0xb0);
const PROJECT_KEY: &str = "git:github.com/o/widgets";
const REVIEW_ID: Uuid = Uuid::from_u128(0xa1);
/// The workflow a shared one is chained after: something each member decides.
const CHAINED_AFTER: Uuid = Uuid::from_u128(0x7f);
const ARRIVED_OFF: &str = "Synced workflow \u{201c}Nightly fixer\u{201d} arrived switched off";

fn preset_named(s: &Settings, name: &str) -> Uuid {
    s.presets
        .iter()
        .find(|p| p.name == name)
        .unwrap_or_else(|| panic!("default settings have a {name} preset"))
        .id
}

/// A workflow where Claude writes and Codex reviews, on the presets of `settings`.
fn nightly_fixer(settings: &Settings, project: Uuid) -> Workflow {
    let mut w = Workflow::new("Nightly fixer", project);
    w.prompt = "Fix the flaky test.".into();
    w.author = StepAgent {
        preset_id: Some(preset_named(settings, "Claude")),
        model: Some("opus".into()),
        auto_mode_presses: 2,
        ..StepAgent::default()
    };
    w.reviews = vec![ReviewStep {
        id: REVIEW_ID,
        name: "Codex pass".into(),
        agent: StepAgent {
            preset_id: Some(preset_named(settings, "Codex")),
            effort: Some("high".into()),
            ..StepAgent::default()
        },
        prompt: "Review the diff.".into(),
    }];
    w.max_fix_rounds = 2;
    w
}

/// The scope of `kind` (a team's, when `team` is given) as the server shows it to `d`.
fn scope_of(d: &Dev, kind: ScopeKind, team: Option<Uuid>) -> Scope {
    d.client
        .scopes()
        .unwrap()
        .into_iter()
        .find(|s| s.kind == kind && s.team_id == team)
        .unwrap_or_else(|| panic!("the server shows no {kind:?} scope (team {team:?})"))
}

/// The server says it takes `workflows` in the scope of `kind`. A scope that
/// lists nothing would be taken to take everything, so it has to say so.
fn assert_lists_workflows(d: &Dev, kind: ScopeKind, team: Option<Uuid>, who: &str) {
    let scope = scope_of(d, kind, team);
    assert!(
        scope.collections.iter().any(|c| c == "workflows"),
        "{who}: the server doesn't list workflows for the {kind:?} scope: {:?}",
        scope.collections
    );
}

/// The version `d` has recorded for a personal workflow, and whether that
/// version is a deletion. A write bumps the version, so one that is still the
/// same after a cycle was not written to.
fn recorded(d: &Dev, id: Uuid) -> Option<(u64, bool)> {
    let personal = scope_of(d, ScopeKind::Personal, None).id;
    d.state
        .sync
        .scopes
        .get(&personal)
        .and_then(|s| s.get(Collection::Workflows, id))
        .map(|i| (i.version, i.deleted))
}

/// A cycle of a device syncing workflows, in which the server held none back.
fn cycle_workflows(d: &mut Dev, who: &str) -> Output {
    let out = cycle(d, &[]);
    assert!(
        out.unsupported.is_empty(),
        "{who}: the server doesn't take these personal collections: {:?}",
        out.unsupported
    );
    out
}

/// A cycle with nothing to do: nothing is applied, and no workflow is mentioned.
fn assert_quiet(out: &Output, who: &str) {
    assert!(
        out.settings_changes.is_empty(),
        "{who}: a cycle with nothing to do changed settings: {:?}",
        out.settings_changes
    );
    assert!(
        out.notes.iter().all(|n| !n.contains("workflow")),
        "{who}: a cycle with nothing to do said something about a workflow: {:?}",
        out.notes
    );
}

/// A workflow between the owner's two devices, through the personal scope: it
/// arrives switched off, settles, follows an edit, and a deletion.
fn personal_workflow(a: &mut Dev, b: &mut Dev) {
    a.projects = vec![(PROJECT_A, PROJECT_KEY.to_string())];
    b.projects = vec![(PROJECT_B, PROJECT_KEY.to_string())];
    assert_lists_workflows(a, ScopeKind::Personal, None, "device a");
    assert_lists_workflows(b, ScopeKind::Personal, None, "device b");
    let (claude_a, codex_a) = (
        preset_named(&a.settings, "Claude"),
        preset_named(&a.settings, "Codex"),
    );
    let (claude_b, codex_b) = (
        preset_named(&b.settings, "Claude"),
        preset_named(&b.settings, "Codex"),
    );
    assert!(
        claude_a != claude_b && codex_a != codex_b,
        "preset ids are per device, or resolving them by name proves nothing"
    );

    let mut w = nightly_fixer(&a.settings, PROJECT_A);
    w.enabled = true;
    let id = w.id;
    a.settings.workflows.push(w);

    // a sends it; b pulls it, and has it switched off.
    cycle_workflows(a, "device a");
    assert_eq!(
        recorded(a, id),
        Some((1, false)),
        "the server stored a's new workflow as version 1"
    );
    let out = cycle_workflows(b, "device b");
    let arrived = out.notes.iter().filter(|n| *n == ARRIVED_OFF).count();
    assert_eq!(
        arrived, 1,
        "b is told once that the workflow arrived switched off: {:?}",
        out.notes
    );
    assert_eq!(
        recorded(b, id),
        Some((1, false)),
        "b pulled version 1 of it"
    );
    assert_eq!(b.settings.workflows.len(), 1, "b has the workflow");
    let got = &b.settings.workflows[0];
    assert_eq!(got.id, id, "b's workflow has a's id");
    assert_eq!(got.name, "Nightly fixer");
    assert!(!got.enabled, "a pulled workflow arrives switched off");
    assert_eq!(
        got.project_id, PROJECT_B,
        "the project is b's, found by the key a sent"
    );
    assert_eq!(got.project_key, None, "b has the project, so keeps no key");
    assert_eq!(got.prompt, "Fix the flaky test.");
    assert_eq!(
        got.author.preset_id,
        Some(claude_b),
        "the author is b's own Claude preset, found by name"
    );
    assert_eq!(got.author.preset_name, None);
    assert_eq!(got.author.model.as_deref(), Some("opus"));
    assert_eq!(got.author.auto_mode_presses, 2);
    assert_eq!(got.reviews.len(), 1, "the review step arrives");
    assert_eq!(got.reviews[0].id, REVIEW_ID);
    assert_eq!(got.reviews[0].name, "Codex pass");
    assert_eq!(
        got.reviews[0].agent.preset_id,
        Some(codex_b),
        "the reviewer is b's own Codex preset, found by name"
    );
    assert_eq!(got.reviews[0].agent.effort.as_deref(), Some("high"));
    assert_eq!(got.reviews[0].prompt, "Review the diff.");
    assert_eq!(got.max_fix_rounds, 2);
    // a's own copy is untouched, on a's own ids.
    let mine = &a.settings.workflows[0];
    assert!(mine.enabled, "a's copy stays switched on");
    assert_eq!(mine.project_id, PROJECT_A);
    assert_eq!(mine.author.preset_id, Some(claude_a));
    assert_eq!(mine.reviews[0].agent.preset_id, Some(codex_a));

    // Settled: neither device changes anything or writes anything.
    for _ in 0..2 {
        assert_quiet(&cycle_workflows(a, "device a"), "device a");
        assert_quiet(&cycle_workflows(b, "device b"), "device b");
    }
    assert_eq!(recorded(a, id), Some((1, false)), "a wrote it again");
    assert_eq!(recorded(b, id), Some((1, false)), "b wrote it back");
    assert_eq!(a.settings.workflows.len(), 1);
    assert_eq!(b.settings.workflows.len(), 1);
    assert!(!b.settings.workflows[0].enabled);

    // a edits the prompt, and b receives the edit.
    a.settings.workflows[0].prompt = "Fix the flaky test, then the slow one.".into();
    cycle_workflows(a, "device a");
    assert_eq!(
        recorded(a, id),
        Some((2, false)),
        "the server stored a's edit as version 2"
    );
    cycle_workflows(b, "device b");
    assert_eq!(
        b.settings.workflows[0].prompt, "Fix the flaky test, then the slow one.",
        "b received a's edit"
    );
    assert_eq!(recorded(b, id), Some((2, false)), "b pulled version 2");
    assert_eq!(
        b.settings.workflows.len(),
        1,
        "an edit is not a new workflow"
    );
    assert!(!b.settings.workflows[0].enabled);
    for _ in 0..2 {
        assert_quiet(&cycle_workflows(a, "device a"), "device a");
        assert_quiet(&cycle_workflows(b, "device b"), "device b");
    }
    assert_eq!(recorded(a, id), Some((2, false)), "a wrote it again");
    assert_eq!(recorded(b, id), Some((2, false)), "b wrote it back");

    // a deletes it, and b loses it, and it stays gone.
    a.settings.workflows.clear();
    cycle_workflows(a, "device a");
    assert_eq!(
        recorded(a, id),
        Some((3, true)),
        "the server stored a's deletion as version 3"
    );
    cycle_workflows(b, "device b");
    assert!(
        b.settings.workflows.is_empty(),
        "b lost the workflow a deleted: {:?}",
        b.settings.workflows
    );
    assert_eq!(recorded(b, id), Some((3, true)), "b pulled the deletion");
    for _ in 0..2 {
        assert_quiet(&cycle_workflows(a, "device a"), "device a");
        assert_quiet(&cycle_workflows(b, "device b"), "device b");
    }
    assert!(
        a.settings.workflows.is_empty() && b.settings.workflows.is_empty(),
        "a deleted workflow came back"
    );
    assert_eq!(recorded(a, id), Some((3, true)));
    assert_eq!(recorded(b, id), Some((3, true)));
}

/// What the app queues to share a workflow that has the five fields a team
/// copy leaves out all set: the workflow as `extract` makes the item. The
/// fields are checked, so a sharer that cleared them itself could not pass.
fn share_workflow(team: Uuid) -> TeamSettingWrite {
    let mut settings = Settings::default();
    let mut w = nightly_fixer(&settings, PROJECT_A);
    w.isolation = Isolation::InPlace;
    w.on_pass = OnPass::DraftPr;
    w.task_on_changes = true;
    w.after = Some(ChainTrigger {
        workflow_id: CHAINED_AFTER,
        when: ChainWhen::Passed,
    });
    let id = w.id;
    settings.workflows = vec![w];
    let projects = vec![(PROJECT_A, PROJECT_KEY.to_string())];
    let carry = HashMap::new();
    let resolver = Resolver {
        presets: &settings.presets,
        projects: &projects,
        carry: &carry,
    };
    let item = extract(&settings, &resolver, &[Collection::Workflows]).remove(0);
    assert_eq!(item.id, id);
    let full: WorkflowItem = serde_json::from_value(item.data.clone()).unwrap();
    assert_eq!(full.project_key.as_deref(), Some(PROJECT_KEY));
    assert_eq!(full.isolation, Isolation::InPlace);
    assert_eq!(full.on_pass, OnPass::DraftPr);
    assert!(full.task_on_changes);
    assert_eq!(full.after.map(|a| a.workflow_id), Some(CHAINED_AFTER));
    TeamSettingWrite {
        team,
        collection: Collection::Workflows,
        id,
        data: Some(item.data),
    }
}

/// The team copy of [`share_workflow`] as `who` holds it: the five fields each
/// member decides are cleared, and the rest is as it was shared.
fn assert_team_copy(item: &Value, who: &str) {
    let item: WorkflowItem = serde_json::from_value(item.clone())
        .unwrap_or_else(|e| panic!("{who}: not a workflow item: {e}"));
    assert_eq!(item.project_key, None, "{who}: the copy names a project");
    assert_eq!(
        item.isolation,
        Isolation::default(),
        "{who}: the copy says where it runs"
    );
    assert_eq!(
        item.on_pass,
        OnPass::default(),
        "{who}: the copy says what happens on a pass"
    );
    assert!(!item.task_on_changes, "{who}: the copy files tasks");
    assert_eq!(item.after, None, "{who}: the copy is chained after another");
    assert_eq!(item.name, "Nightly fixer", "{who}: the name");
    assert_eq!(item.prompt, "Fix the flaky test.", "{who}: the prompt");
    assert_eq!(item.author.preset_name.as_deref(), Some("Claude"), "{who}");
    assert_eq!(item.author.model.as_deref(), Some("opus"), "{who}");
    assert_eq!(item.author.auto_mode_presses, 2, "{who}");
    assert_eq!(item.reviews.len(), 1, "{who}: the review step");
    assert_eq!(item.reviews[0].id, REVIEW_ID, "{who}");
    assert_eq!(item.reviews[0].name, "Codex pass", "{who}");
    assert_eq!(
        item.reviews[0].agent.preset_name.as_deref(),
        Some("Codex"),
        "{who}"
    );
    assert_eq!(
        item.reviews[0].agent.effort.as_deref(),
        Some("high"),
        "{who}"
    );
    assert_eq!(item.max_fix_rounds, 2, "{who}");
}

fn team_of(out: &Output, team: Uuid) -> &TeamView {
    out.teams
        .iter()
        .find(|t| t.id == team)
        .expect("the team is listed")
}

/// The workflows in a team's shared settings, as `out` shows them.
fn shared_workflows(out: &Output, team: Uuid) -> &[(Uuid, Value)] {
    team_of(out, team)
        .items
        .get("workflows")
        .map(Vec::as_slice)
        .unwrap_or_default()
}

/// A workflow shared with the team by its owner reaches a member without what
/// each member decides, is removed when un-shared, and cannot be shared by a
/// member, whose role may read shared settings but not write them. (The
/// assignee's role reads no shared settings, and the test asserts nothing
/// about them for it.)
fn team_workflow(team: Uuid, owner: &mut Dev, member: &mut Dev) {
    assert_lists_workflows(owner, ScopeKind::TeamSettings, Some(team), "the owner");
    assert_lists_workflows(member, ScopeKind::TeamSettings, Some(team), "the member");

    // The owner shares it. The owner's own view of the team holds the copy the
    // team gets, though what was queued had the five fields set.
    let write = share_workflow(team);
    let out = cycle_writing(owner, std::slice::from_ref(&write));
    let shared = shared_workflows(&out, team);
    assert_eq!(
        shared.len(),
        1,
        "the owner's view of the team holds the workflow it shared: {:?}",
        team_of(&out, team).items
    );
    assert_eq!(shared[0].0, write.id, "the owner's view: the item's id");
    assert_team_copy(&shared[0].1, "the owner's view");

    // The member receives it, without the five fields.
    let out = cycle(member, &[]);
    let view = team_of(&out, team);
    let shared = shared_workflows(&out, team);
    assert_eq!(
        shared.len(),
        1,
        "the member receives the shared workflow (waiting for keys: {}): {:?}",
        view.waiting_for_keys,
        view.items
    );
    assert_eq!(shared[0].0, write.id, "the member receives the item shared");
    assert_team_copy(&shared[0].1, "the member");
    // Read as the team's library, it is that one workflow.
    let library = team_library(&view.items);
    assert_eq!(
        library.workflows.len(),
        1,
        "one workflow in the team library"
    );
    let got = &library.workflows[0];
    assert_eq!(got.id, write.id);
    assert_eq!(got.name, "Nightly fixer");
    assert_eq!(got.content.prompt, "Fix the flaky test.");
    assert_eq!(got.content.author.preset, "Claude");
    assert_eq!(got.content.author.model.as_deref(), Some("opus"));
    assert_eq!(got.content.reviews.len(), 1);
    assert_eq!(got.content.reviews[0].agent.preset, "Codex");
    assert_eq!(got.content.max_fix_rounds, 2);
    assert!(
        member.settings.workflows.is_empty(),
        "a shared workflow landed in the member's own workflows"
    );

    // Un-sharing removes it, for the owner's view and the member's.
    let stop = TeamSettingWrite {
        data: None,
        ..write.clone()
    };
    let out = cycle_writing(owner, std::slice::from_ref(&stop));
    assert!(
        shared_workflows(&out, team).is_empty(),
        "the owner's view still holds the workflow it stopped sharing: {:?}",
        team_of(&out, team).items
    );
    let out = cycle(member, &[]);
    assert!(
        shared_workflows(&out, team).is_empty(),
        "the member still holds the workflow the owner stopped sharing: {:?}",
        team_of(&out, team).items
    );
    assert!(
        team_library(&team_of(&out, team).items)
            .workflows
            .is_empty(),
        "the stopped workflow is still in the member's team library"
    );

    // The member may not share one: the server refuses, the member is told,
    // and the refusal is an answer, so the share is not tried again.
    let attempt = share_workflow(team);
    let out = cycle_any(member, &[], std::slice::from_ref(&attempt));
    assert_eq!(
        out.errors,
        vec!["share workflows: your team role doesn't allow that"],
        "the member's share is refused (403) and said so"
    );
    assert_eq!(
        member.state.shares_settled,
        vec![0],
        "a refusal is an answer, not a share to send again"
    );
    assert!(
        shared_workflows(&out, team).is_empty(),
        "the member's own view holds a workflow the server refused: {:?}",
        team_of(&out, team).items
    );
    let out = cycle(owner, &[]);
    assert!(
        shared_workflows(&out, team).is_empty(),
        "a workflow the member tried to share appears for the owner: {:?}",
        team_of(&out, team).items
    );
}

#[test]
#[ignore = "needs a live server; see the module docs"]
fn against_a_live_server() {
    let Ok(cfg) = std::env::var("MUXEL_CLOUD_LIVE") else {
        eprintln!("MUXEL_CLOUD_LIVE not set; skipping");
        return;
    };
    let cfg: Value = serde_json::from_str(&cfg).expect("MUXEL_CLOUD_LIVE is JSON");
    let url = cfg["url"].as_str().unwrap();
    let tok = |k: &str| {
        cfg[k]
            .as_str()
            .unwrap_or_else(|| panic!("missing {k}"))
            .to_string()
    };

    let (mut a, rk) = dev(url, &tok("owner_a"), None);
    let rk = rk.expect("a fresh account shows its Recovery Key");
    let (mut b, shown) = dev(url, &tok("owner_b"), Some(&rk));
    assert!(shown.is_none());
    let (mut m, _) = dev(url, &tok("member"), None);
    let (mut s, _) = dev(url, &tok("assignee"), None);
    let assignee = s.session.user;

    // Personal sync between the owner's two devices.
    a.settings.theme = "Nord".into();
    a.personal
        .push(Task::new("personal task", Some(a.session.user), 1));
    let out = cycle(&mut a, &[]);
    let team = out.teams.first().expect("owner is in a team").id;
    cycle(&mut b, &[]);
    assert_eq!(b.settings.theme, "Nord");
    assert_eq!(b.personal.len(), 1);

    // Fingerprints computed by the server match ours.
    let members = a.client.members(team).unwrap();
    for mem in &members {
        let (Some(e), Some(sg), Some(fp)) = (&mem.enc_pub, &mem.sign_pub, &mem.fingerprint) else {
            continue;
        };
        let ours = crypto::fingerprint(
            &crypto::pub32(e, "enc").unwrap(),
            &crypto::pub32(sg, "sign").unwrap(),
        );
        assert_eq!(&ours, fp, "fingerprint format differs from the server's");
    }

    // Team: the owner (already cycled) created scopes; members get keys —
    // either at creation or as pending grants the owner fulfils now.
    cycle(&mut a, &[]);
    let mut t1 = Task::new("for the assignee", Some(a.session.user), 2);
    t1.assignee = Some(assignee);
    let t2 = Task::new("backlog", Some(a.session.user), 3);
    a.team.insert(team, vec![t1.clone(), t2]);
    cycle(&mut a, &[]);

    cycle(&mut m, &[]);
    assert_eq!(m.team.get(&team).map_or(0, Vec::len), 2, "member sees all");
    cycle(&mut s, &[]);
    let seen: Vec<_> = s.team[&team].iter().map(|t| t.title.as_str()).collect();
    assert_eq!(seen, vec!["for the assignee"], "assignee sees only theirs");

    s.team.get_mut(&team).unwrap()[0].add_note(ProgressNote {
        at_ms: 99,
        by_user: Some(assignee),
        by_agent: Some("claude".into()),
        text: "halfway".into(),
        percent: Some(50),
    });
    cycle(&mut s, &[]);
    cycle(&mut a, &[]);
    let got = a.team[&team].iter().find(|t| t.id == t1.id).unwrap();
    assert_eq!(got.percent, Some(50));

    let presence = Presence {
        at_ms: 1,
        device_name: "member laptop".into(),
        projects: vec![ProjectActivity {
            project_key: "name:demo".into(),
            project_name: "demo".into(),
            agents: vec![AgentActivity {
                program: "codex".into(),
                status: "working".into(),
                ..Default::default()
            }],
        }],
    };
    cycle(&mut m, &[(team, presence)]);
    let out = cycle(&mut a, &[]);
    let view = out.teams.iter().find(|t| t.id == team).unwrap();
    assert!(
        view.activity
            .iter()
            .any(|x| x.presence.projects[0].agents[0].program == "codex"),
        "owner sees the member's activity"
    );
    let steady = cycle(&mut a, &[]);
    assert!(steady.settings_changes.is_empty());

    personal_workflow(&mut a, &mut b);
    team_workflow(team, &mut a, &mut m);
    eprintln!("live protocol check passed against {url}");
}
