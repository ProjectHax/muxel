//! Agents' skills.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Whose skills: the user's, or a project's, on this computer or a host.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct SkillsOf {
    pub host: Option<Uuid>,
    pub project: Option<Uuid>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Skills {
    /// The agents that are there.
    pub agents: Vec<SkillAgent>,
    pub skills: Vec<Skill>,
    /// What to know before changing any.
    pub warning: Option<String>,
    pub recommended: Vec<RecommendedSkill>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct SkillAgent {
    /// Its program, which names it.
    pub id: String,
    pub label: String,
    pub icon: String,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Skill {
    /// Its folder's name, which names it.
    pub id: String,
    pub name: String,
    pub description: String,
    pub license: Option<String>,
    /// Where it came from, unless it was installed by hand.
    pub source: Option<String>,
    pub source_page: Option<String>,
    pub updated: Option<String>,
    /// Who manages it, if muxel may not change it.
    pub managed: Option<String>,
    /// The agents that see it.
    pub agents: Vec<String>,
    pub places: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct RecommendedSkill {
    pub id: String,
    pub category: String,
    pub title: String,
    pub description: String,
    pub page: String,
    pub installed: bool,
}

/// The skills in a repository.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct FoundSkills {
    /// Names what was found in [`SkillsAct::Install`].
    pub id: Uuid,
    pub source: String,
    pub skills: Vec<FoundSkill>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct FoundSkill {
    /// The name of the folder it gets.
    pub id: String,
    pub description: String,
    /// What to know before installing it.
    pub notes: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub enum SkillsAct {
    /// Those with these numbers in what was found.
    Install {
        found: Uuid,
        picks: Vec<usize>,
        agents: Vec<String>,
    },
    InstallRecommended {
        id: String,
        agents: Vec<String>,
    },
    SetAgents {
        id: String,
        agents: Vec<String>,
    },
    Update {
        id: String,
    },
    Remove {
        id: String,
    },
}

/// How a change went, and what is there now.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct SkillsChanged {
    pub failed: Vec<String>,
    pub notes: Vec<String>,
    pub now: Skills,
}

/// By skill, what looking for an update found.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct SkillUpdates {
    pub available: Vec<String>,
    /// With what to say about each.
    pub trouble: Vec<(String, String)>,
}
