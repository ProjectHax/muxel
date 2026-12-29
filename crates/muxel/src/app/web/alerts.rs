//! What browsers ring and notify of. Each browser looks at a pane of its own, so what is
//! news to one isn't to another, or to the desktop.

use super::super::{AgentStatus, MuxelApp, NotifKind, notif_alert_sound};
use crate::sound;
use gpui::{App, Context};
use muxel_core::audio::encode_wav;
use muxel_core::sound_alert::{AlertGate, AlertSound, volume_gain};
use muxel_web::{Note, Reply, Sound};
use std::collections::HashMap;
use std::path::Path;
use std::time::Instant;
use uuid::Uuid;

/// What one browser has heard of.
#[derive(Default)]
pub(super) struct Hears {
    /// The pane its user is looking at.
    looks_at: Option<Uuid>,
    gate: AlertGate,
}

impl MuxelApp {
    /// The browser that says so has `pane` in front of its user now, or nothing.
    pub(super) fn web_looks_at(&mut self, pane: Option<Uuid>) {
        if let Some(browser) = self.asker() {
            self.web.hears.entry(browser).or_default().looks_at = pane;
        }
    }

    /// Somebody looked at `pane` in a browser. Browsers are shown that an agent is done
    /// before the tick takes note of it. If it was marked as seen by then, the tick would take
    /// it for an old one, and nobody would be alerted or have the reply read out.
    pub(super) fn web_saw(&mut self, pane: Uuid, cx: &App) {
        let done = self
            .terminal_view(pane)
            .is_some_and(|view| view.read(cx).status() == AgentStatus::Done);
        let noted = self
            .last_status
            .get(&pane)
            .is_some_and(|seen| seen.status == AgentStatus::Done);
        if done && !noted {
            self.web.seen_early.insert(pane);
        } else {
            self.attend_instance(pane, cx);
        }
    }

    /// Now that the tick took note of them. Whether there were any.
    pub(in super::super) fn attend_what_browsers_saw(&mut self, cx: &App) -> bool {
        let seen = std::mem::take(&mut self.web.seen_early);
        for pane in &seen {
            self.attend_instance(*pane, cx);
        }
        !seen.is_empty()
    }

    /// Agent or shell `pane` finished something or waits, if that is `news`.
    pub(in super::super) fn tell_browsers_of_pane(
        &mut self,
        pane: Uuid,
        news: Option<NotifKind>,
        agent: bool,
        now: Instant,
    ) {
        if self.web.browsers.is_empty() {
            return;
        }
        let sound = news.and_then(notif_alert_sound);
        let sound = sound.filter(|sound| agent && sound.enabled(&self.settings));
        let always = self.settings.done_chime_always();
        let note = news.map(|kind| {
            let (title, project) = self.pane_and_project_name(pane);
            Note {
                title: format!("{title} {}", kind.label()),
                text: project,
                pane: Some(pane),
            }
        });
        for (id, (_, teller)) in &self.web.browsers {
            let hears = self.web.hears.entry(*id).or_default();
            let looks = hears.looks_at == Some(pane);
            match looks {
                true if always => hears.gate.attended_ringing(pane, AlertSound::Done),
                true => hears.gate.attended(pane),
                false => {}
            }
            if let Some(sound) = sound
                && (!looks || (always && sound == AlertSound::Done))
            {
                hears.gate.arm(pane, sound, now);
            }
            if let Some(note) = note.as_ref().filter(|_| !looks) {
                teller.notify(note.clone());
            }
        }
    }

    /// Ring what has settled. `states` has what each agent's pane would ring for now.
    pub(in super::super) fn ring_browsers(
        &mut self,
        states: &HashMap<Uuid, Option<AlertSound>>,
        now: Instant,
    ) {
        for (id, (_, teller)) in &self.web.browsers {
            let hears = self.web.hears.entry(*id).or_default();
            let due = hears
                .gate
                .due(|pane| states.get(&pane).copied().flatten(), now);
            if let Some(sound) = due.filter(|sound| sound.enabled(&self.settings)) {
                teller.chime(as_shown(sound));
            }
        }
    }

    /// The agent in `pane` is done. A browser may want to read out what it said.
    pub(in super::super) fn tell_browsers_of_reply(&self, pane: Uuid, cx: &App) {
        if self.web.browsers.is_empty() || !self.can_auto_read(pane, cx) {
            return;
        }
        for (_, teller) in self.web.browsers.values() {
            teller.replied(pane);
        }
    }

    /// Something that isn't about how a pane does.
    pub(in super::super) fn tell_browsers(&self, note: Option<Note>, sound: Option<AlertSound>) {
        for (_, teller) in self.web.browsers.values() {
            if let Some(sound) = sound {
                teller.chime(as_shown(sound));
            }
            if let Some(note) = &note {
                teller.notify(note.clone());
            }
        }
    }

    /// The WAV of an alert, the user's own if there is one that plays.
    pub(super) fn sound_for_browser(
        &self,
        sound: Sound,
        answer: Reply<Vec<u8>>,
        cx: &mut Context<Self>,
    ) {
        let sound = match sound {
            Sound::Done => AlertSound::Done,
            Sound::Blocked => AlertSound::Blocked,
            Sound::Reminder => AlertSound::Reminder,
            Sound::Task => AlertSound::Task,
        };
        let gain = volume_gain(self.settings.sound_volume);
        let file = sound.file(&self.settings).map(Path::to_path_buf);
        cx.background_executor()
            .spawn(async move {
                let mut clip = sound::load(sound, file);
                clip.samples.iter_mut().for_each(|sample| *sample *= gain);
                let _ = answer.send(Ok(encode_wav(&clip.samples, clip.rate)));
            })
            .detach();
    }
}

fn as_shown(sound: AlertSound) -> Sound {
    match sound {
        AlertSound::Done => Sound::Done,
        AlertSound::Blocked => Sound::Blocked,
        AlertSound::Reminder => Sound::Reminder,
        AlertSound::Task => Sound::Task,
    }
}
