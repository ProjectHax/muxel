//! Speaking to agents from a browser, and hearing them there. The browser has the
//! microphone and the speakers. What turns speech into text and text into speech is
//! muxel's own choice, from its settings.

use super::super::MuxelApp;
use super::files::Wanted;
use crate::i18n::{t, tf};
use crate::{stt, tts};
use gpui::{Context, WeakEntity};
use muxel_core::audio::encode_wav;
use muxel_core::{TtsEngine, readaloud, tts::SPEECH_RATE};
use muxel_web::{self as web, Reply, Told};
use uuid::Uuid;

/// Less than this is a slip of the finger.
const SHORTEST: usize = muxel_core::stt::WHISPER_RATE as usize / 5;

impl MuxelApp {
    /// What the agent in `pane` said last, to be read aloud.
    pub(super) fn web_reply(&self, pane: Uuid, cx: &gpui::App) -> Result<Wanted, String> {
        let none = || t("There's no reply to read in this pane yet.").to_string();
        self.known_pane(pane)?;
        let source = self.reply_source(pane, cx).ok_or_else(none)?;
        let scope = self.settings.read_aloud_scope;
        let options = self.settings.speak_options();
        let engine = self.settings.tts_engine;
        let rate = muxel_core::tts::clamp_rate(self.settings.tts_rate);
        Ok(Wanted::new(move || {
            let text = source.utterance(scope, &options).ok_or_else(none)?;
            Ok(Told::Reply(web::SpokenReply {
                pieces: readaloud::chunks(&text),
                by_muxel: engine != TtsEngine::System,
                rate,
            }))
        }))
    }

    /// Say `text` in muxel's voice, as a WAV.
    pub(super) fn speak_for_browser(
        &self,
        text: String,
        answer: Reply<Vec<u8>>,
        cx: &mut Context<Self>,
    ) {
        let mut voice = self.voice_config();
        // Making speech can take seconds, and there may be only two shared workers.
        cx.background_executor()
            .scheduler_executor()
            .spawn_dedicated(move |_| async move {
                if voice.engine == TtsEngine::Provider {
                    voice.api_key = crate::secrets::get_stt_api_key().unwrap_or_default();
                }
                let speech = tts::render(&text, &voice);
                let speech = speech.map(|samples| encode_wav(&samples, SPEECH_RATE));
                let _ = answer.send(speech.map_err(|error| format!("{error:#}")));
            })
            .detach();
    }

    /// Turn `sound` into words: one channel at the rate speech recognition works with,
    /// two bytes for each sample. They are typed into `pane`, or else given back.
    pub(super) fn dictated_in_browser(
        &mut self,
        browser: Option<Uuid>,
        pane: Option<Uuid>,
        sound: Vec<u8>,
        answer: Reply<String>,
        cx: &mut Context<Self>,
    ) {
        let browser = browser.filter(|browser| self.web.browsers.contains_key(browser));
        if !stt::engine_available(self.settings.stt_engine) {
            let why = t(
                "This build of muxel can't turn speech into text by itself. Choose a provider in muxel's settings.",
            );
            let _ = answer.send(Err(why.to_string()));
            return;
        }
        // Who gets the words is settled before they are known: by then something else can
        // run there.
        let prompt = pane.map(|pane| self.terminal_input_admission(pane, cx));
        if let Some(None) = prompt {
            let _ = answer.send(Err(t("This pane has no running terminal").to_string()));
            return;
        }
        let prompt = prompt.flatten();
        let recognizer = self.recognizer();
        let wake_targets = self.wake_targets(cx);
        let workspace = self.current_workspace;
        let samples: Vec<f32> = sound
            .chunks_exact(2)
            .map(|two| f32::from(i16::from_le_bytes([two[0], two[1]])) / 32_768.0)
            .collect();
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let words = cx
                .background_executor()
                .scheduler_executor()
                .spawn_dedicated(move |_| async move {
                    if samples.len() < SHORTEST {
                        anyhow::bail!("no speech captured");
                    }
                    recognizer.words(&samples, || false)
                })
                .await;
            let words = match words {
                Ok(words) => words,
                Err(error) => {
                    let _ = answer.send(Err(format!("{error:#}")));
                    return;
                }
            };
            let mut answer = Some(answer);
            Self::in_project_or_main(&this, None, cx, |app, window, cx| {
                let Some(answer) = answer.take() else { return };
                let done = app.on_behalf_of(browser, cx, |app, cx| {
                    let wakes = app.settings.stt_wake_command
                        && muxel_core::stt::matches_wake_phrase(
                            &words,
                            &app.settings.stt_wake_phrase,
                        );
                    if wakes {
                        app.wake_all_panes(wake_targets, workspace, window, cx);
                        return Ok(String::new());
                    }
                    let Some(prompt) = &prompt else {
                        return Ok(words);
                    };
                    let submit = app.settings.stt_autosubmit;
                    if words.is_empty() || app.paste_transcript(prompt, &words, submit, cx) {
                        return Ok(String::new());
                    }
                    let title = app.instance_title(prompt.iid, cx);
                    let why = tf("{title} couldn't take your words", &[("title", &title)]);
                    // To be copied from the notifications.
                    app.keep_words(why.clone(), t("Dictation").to_string(), words);
                    Err(why)
                });
                let _ = answer.send(done);
            });
        })
        .detach();
    }
}
