//! Agents' skills for a browser. The desktop's page has one state; here each request
//! says whose skills it is about, and looks at them anew.

use super::super::MuxelApp;
use super::super::skills_ui::{
    agent_icon, category_title, change, curated_text, install_curated, lock_warning,
    protection_text, release, short_date, skills_work_dir,
};
use super::content::asks_about_key;
use super::files::Wanted;
use crate::i18n::{t, tf};
use crate::skills::{self as sk, Candidate, ChangeReport, Fetched, Machine, Snapshot, UpdateState};
use muxel_core::skills::curated::{self, CATALOG};
use muxel_core::skills::placement::LocKind;
use muxel_core::skills::{Scope, SkillAgent};
use muxel_core::{RemoteHost, SshAuth};
use muxel_web::{self as web, Ask, SkillsAct, SkillsOf, Told};
use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex};
use uuid::Uuid;

/// A repository that was looked into, by the name a browser knows it by.
type Found = (Uuid, Arc<Fetched>);

/// By browser, the repository it looked for skills in last. Its copy is on the disk
/// until then.
#[derive(Clone, Default)]
pub(super) struct FoundSkills(Arc<Mutex<HashMap<Uuid, Found>>>);

impl FoundSkills {
    fn keep(&self, browser: Uuid, found: Fetched) -> Found {
        let found = (Uuid::new_v4(), Arc::new(found));
        let before = self.0.lock().unwrap().insert(browser, found.clone());
        release(before.map(|(_, before)| before));
        found
    }

    fn get(&self, id: Uuid) -> Option<Arc<Fetched>> {
        let kept = self.0.lock().unwrap();
        let mut kept = kept.values();
        kept.find(|(kept, _)| *kept == id)
            .map(|(_, found)| found.clone())
    }

    pub(super) fn forget(&self, browser: Uuid) {
        let kept = self.0.lock().unwrap().remove(&browser);
        release(kept.map(|(_, found)| found));
    }
}

fn gone() -> String {
    t("That host or project no longer exists.").to_string()
}

fn agents(programs: &[String]) -> BTreeSet<SkillAgent> {
    let known = programs.iter();
    known
        .filter_map(|program| SkillAgent::from_program(program))
        .collect()
}

fn shown_skills(now: &Snapshot) -> web::Skills {
    let skills = now.rows.iter().map(|row| {
        let source = row.record.as_ref();
        let page = source.and_then(|record| {
            let source = muxel_core::skills::source::parse(&record.source_url).ok()?;
            source.web_url()
        });
        web::Skill {
            id: row.key.clone(),
            name: row.name.clone(),
            description: row.description.clone(),
            license: row.license.clone(),
            source: source.map(|record| record.source.clone()),
            source_page: page,
            updated: source
                .filter(|record| !record.updated_at.is_empty())
                .map(|record| short_date(&record.updated_at)),
            managed: row.read_only().map(protection_text),
            agents: row
                .visible_to(&now.home, &now.scope, &now.detected)
                .into_iter()
                .map(|agent| agent.program().to_string())
                .collect(),
            places: row
                .locations
                .iter()
                .map(|place| match &place.kind {
                    _ if place.broken => format!("{} ({})", place.path, t("broken link")),
                    LocKind::Link { target } => format!("{} → {target}", place.path),
                    LocKind::Real => place.path.clone(),
                })
                .collect(),
        }
    });
    let recommended = CATALOG.iter().map(|one| {
        let (title, description) = curated_text(one);
        let there = |name: &&str| now.row(name).is_some();
        web::RecommendedSkill {
            id: one.id.to_string(),
            category: category_title(one.category).to_string(),
            title: title.to_string(),
            description: description.to_string(),
            page: one.web_url(),
            installed: !one.skills.is_empty() && one.skills.iter().all(there),
        }
    });
    web::Skills {
        agents: now
            .detected
            .iter()
            .map(|agent| web::SkillAgent {
                id: agent.program().to_string(),
                label: agent.label().to_string(),
                icon: agent_icon(*agent).trim_start_matches("icons/").to_string(),
            })
            .collect(),
        skills: skills.collect(),
        warning: lock_warning(now).map(|warning| warning.to_string()),
        recommended: recommended.collect(),
    }
}

fn shown_candidate(one: &Candidate) -> web::FoundSkill {
    let about = &one.found.frontmatter;
    let license = about.license.as_ref();
    let license = license.map(|license| tf("License: {license}", &[("license", license)]));
    let scripts = one.found.has_scripts;
    let scripts = scripts.then(|| t("Includes scripts the agent may run").to_string());
    web::FoundSkill {
        id: one.name.clone(),
        description: about.description.clone(),
        notes: license.into_iter().chain(scripts).collect(),
    }
}

impl MuxelApp {
    /// What a browser asks about skills. Gives back what is about something else.
    pub(super) fn web_look_at_skills(
        &self,
        browser: Option<Uuid>,
        ask: Ask,
    ) -> Result<Result<Wanted, String>, Ask> {
        Ok(match ask {
            Ask::Skills { of } => self.web_skills_of(of).map(|(machine, scope)| {
                about(host_of(&machine), move || {
                    let now = sk::connect(machine).and_then(|host| sk::scan(&host, &scope))?;
                    Ok(Told::Skills(shown_skills(&now)))
                })
            }),
            Ask::FindSkills { source } => self.web_find_skills(browser, source),
            Ask::SkillUpdates { of } => self.web_skill_updates(of),
            Ask::ChangeSkills { of, act } => self.web_change_skills(of, act),
            other => return Err(other),
        })
    }

    fn web_skills_of(&self, of: SkillsOf) -> Result<(Machine, Scope), String> {
        let on = of.project.map(|pid| {
            let project = self.workspace.project(pid)?;
            Some(project.remote.as_ref().map(|remote| remote.host_id))
        });
        // A folder's path means something on its own computer only.
        if on.is_some_and(|on| on != Some(of.host)) {
            return Err(gone());
        }
        let machine = self.skills_on(of.host).ok_or_else(gone)?;
        if let Machine::Remote(to) = &machine
            && to.host.auth == SshAuth::Password
            && to.password.is_none()
        {
            return Err(t("Save a password for this host first.").to_string());
        }
        Ok((machine, self.skills_of(of.project).ok_or_else(gone)?))
    }

    fn web_find_skills(&self, browser: Option<Uuid>, source: String) -> Result<Wanted, String> {
        let no_folder = || t("muxel has no data folder to download into.").to_string();
        let work = skills_work_dir().ok_or_else(no_folder)?;
        let browser = browser.ok_or_else(|| t("Reload the page first.").to_string())?;
        let (env, found) = (self.git_env.clone(), self.web.found_skills.clone());
        Ok(Wanted::new(move || {
            let fetched = sk::fetch(&env, &work, &source);
            let fetched = fetched.map_err(|error| sk::fetch_error_text(&error))?;
            if fetched.skills.is_empty() {
                return Err(t("No skills were found in that repository.").to_string());
            }
            let (id, fetched) = found.keep(browser, fetched);
            Ok(Told::FindSkills(web::FoundSkills {
                id,
                source: fetched.source.display.clone(),
                skills: fetched.skills.iter().map(shown_candidate).collect(),
            }))
        }))
    }

    fn web_skill_updates(&self, of: SkillsOf) -> Result<Wanted, String> {
        let (machine, scope) = self.web_skills_of(of)?;
        let no_folder = || t("muxel has no data folder to download into.").to_string();
        let work = skills_work_dir().ok_or_else(no_folder)?;
        let env = self.git_env.clone();
        Ok(about(host_of(&machine), move || {
            let now = sk::connect(machine).and_then(|host| sk::scan(&host, &scope))?;
            let mut updates = web::SkillUpdates {
                available: Vec::new(),
                trouble: Vec::new(),
            };
            for (skill, state) in sk::check_updates(&env, &work, &now) {
                match state {
                    UpdateState::UpToDate => {}
                    UpdateState::Available(_) => updates.available.push(skill),
                    UpdateState::Gone => {
                        let gone = t("The skill is no longer in its repository.");
                        updates.trouble.push((skill, gone.to_string()));
                    }
                    UpdateState::Failed(why) => updates.trouble.push((skill, why)),
                }
            }
            Ok(Told::SkillUpdates(updates))
        }))
    }

    fn web_change_skills(&self, of: SkillsOf, act: SkillsAct) -> Result<Wanted, String> {
        let (machine, scope) = self.web_skills_of(of)?;
        let no_folder = || t("muxel has no data folder to download into.").to_string();
        let work = skills_work_dir().ok_or_else(no_folder)?;
        let env = self.git_env.clone();
        let found = match &act {
            SkillsAct::Install { found, .. } => {
                let again = || t("Look in that repository again first.").to_string();
                Some(self.web.found_skills.get(*found).ok_or_else(again)?)
            }
            _ => None,
        };
        let host = host_of(&machine);
        let changed = Wanted::new(move || {
            let (report, now) = match act {
                SkillsAct::Install {
                    picks, agents: to, ..
                } => {
                    let found = found.ok_or_else(gone)?;
                    let names = picks.iter().filter_map(|at| found.skills.get(*at));
                    let names: Vec<String> = names.map(|one| one.name.clone()).collect();
                    change(machine, &scope, &names, |host, now| {
                        sk::install(host, now, &found, &picks, &agents(&to))
                    })
                }
                SkillsAct::InstallRecommended { id, agents: to } => {
                    let one = curated::find(&id).ok_or_else(gone)?;
                    install_curated(&env, &work, machine, &scope, one, &agents(&to))
                }
                SkillsAct::SetAgents { id, agents: to } => {
                    mine(machine, &scope, &id, |host, now| {
                        sk::set_agents(host, now, &id, &agents(&to))
                    })
                }
                SkillsAct::Update { id } => mine(machine, &scope, &id, |host, now| {
                    sk::update(&env, &work, host, now, &id)
                }),
                SkillsAct::Remove { id } => {
                    mine(machine, &scope, &id, |host, now| sk::remove(host, now, &id))
                }
            };
            let failed = report.failed.iter();
            Ok(Told::ChangeSkills(web::SkillsChanged {
                failed: failed
                    .map(|(name, why)| tf("{name}: {error}", &[("name", name), ("error", why)]))
                    .collect(),
                notes: report.lock_warning.into_iter().collect(),
                now: shown_skills(&now?),
            }))
        });
        Ok(changed.then(Box::new(move |app, told, _window, cx| {
            app.skills_changed(cx);
            if let (Err(why), Some(host)) = (told, &host) {
                app.ask_about_host_key(Some(host), why, cx);
            }
        })))
    }
}

fn host_of(machine: &Machine) -> Option<RemoteHost> {
    match machine {
        Machine::Local => None,
        Machine::Remote(to) => Some(to.host.clone()),
    }
}

/// Find something out on `host`, or else here.
fn about(
    host: Option<RemoteHost>,
    look: impl FnOnce() -> Result<Told, String> + Send + 'static,
) -> Wanted {
    match host {
        Some(host) => Wanted::new(look).then(asks_about_key(host)),
        None => Wanted::new(look),
    }
}

/// Change a skill that muxel may change.
fn mine(
    machine: Machine,
    scope: &Scope,
    skill: &str,
    op: impl FnOnce(&sk::Host, &Snapshot) -> ChangeReport,
) -> (ChangeReport, Result<Snapshot, String>) {
    change(machine, scope, &[skill.to_string()], |host, now| {
        let why = match now.row(skill) {
            None => Some(t("The skill isn't there any more.").to_string()),
            Some(row) => row.read_only().map(protection_text),
        };
        match why {
            None => op(host, now),
            Some(why) => ChangeReport {
                failed: vec![(skill.to_string(), why)],
                ..Default::default()
            },
        }
    })
}
