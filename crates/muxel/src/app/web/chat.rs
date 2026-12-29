//! Chats for a browser: the ones that the desktop's Chat view shows, answered by the
//! same hub.

use super::super::MuxelApp;
use super::ask::Did;
use super::files::Wanted;
use crate::chat_hub::{ChatHub, Draft};
use crate::chat_view::{harness_icon_path, why_refused};
use crate::i18n::t;
use gpui::{Context, Entity};
use muxel_core::chat::harness::looks_signed_out;
use muxel_core::chat::models::images_for;
use muxel_core::chat::{AttachmentKind, ChatPicks, Harness, Outcome, attach};
use muxel_web::{Ask, ChatCli, ChatEntry, ChatNow, Chats, FoundChats, SentChat, Told};
use std::collections::HashMap;
use std::path::PathBuf;
use uuid::Uuid;

/// What a browser may have waiting to be sent, in files and in bytes.
const MOST_FILES: usize = 20;
const MOST_BYTES: usize = 40_000_000;

/// The files each browser is about to send, by names that its page gave them.
#[derive(Default)]
pub(super) struct ChatFiles(HashMap<Uuid, Vec<(Uuid, Draft)>>);

impl ChatFiles {
    pub(super) fn forget(&mut self, browser: Uuid) {
        self.0.remove(&browser);
    }

    pub(super) fn drop(&mut self, browser: Uuid, file: Uuid) {
        if let Some(files) = self.0.get_mut(&browser) {
            files.retain(|(id, _)| *id != file);
        }
    }

    fn add(&mut self, browser: Uuid, file: Uuid, draft: Draft) -> Result<(), String> {
        let files = self.0.entry(browser).or_default();
        let bytes: usize = files.iter().map(|(_, draft)| draft.bytes.len()).sum();
        if files.len() >= MOST_FILES || bytes + draft.bytes.len() > MOST_BYTES {
            return Err(t("That is too much for one message").to_string());
        }
        files.push((file, draft));
        Ok(())
    }

    fn find(&self, browser: Uuid, wanted: &[Uuid]) -> Result<Vec<Draft>, String> {
        let there = self.0.get(&browser).map(Vec::as_slice).unwrap_or_default();
        let find = |wanted: &Uuid| {
            let found = there.iter().find(|(id, _)| id == wanted);
            found
                .map(|(_, draft)| draft.clone())
                .ok_or_else(|| t("An attached file didn't arrive. Attach it again.").to_string())
        };
        wanted.iter().map(find).collect()
    }
}

fn listed(hub: &ChatHub) -> Chats {
    let chats = hub.chats().iter().map(|chat| ChatEntry {
        id: chat.id,
        title: chat.title.clone(),
        updated: chat.updated_at,
        harness: chat.picks.harness,
        running: hub.is_running(chat.id),
    });
    let clis = Harness::ALL.map(|harness| {
        let list = hub.models(harness);
        ChatCli {
            harness,
            label: harness.label().to_string(),
            icon: harness_icon_path(harness)
                .trim_start_matches("icons/")
                .to_string(),
            installed: hub.is_installed(harness),
            web: harness.has_web(),
            images: harness.takes_images(),
            efforts: harness
                .usual_efforts()
                .iter()
                .map(|e| e.to_string())
                .collect(),
            models: list.models,
            loading: list.loading,
            error: list.error,
        }
    });
    Chats {
        chats: chats.collect(),
        listed: hub.is_listed(),
        clis: clis.into(),
        start: hub.new_picks(),
        unsaved: hub.save_error().map(String::from),
    }
}

fn now(hub: &ChatHub, id: Uuid, from: usize) -> Option<ChatNow> {
    let chat = hub.chat(id)?;
    // The chat may have become shorter in another window.
    let from = if from < chat.messages.len() { from } else { 0 };
    let last = chat.messages.last();
    let failed = last.filter(|last| last.outcome == Outcome::Failed);
    let signed_out = failed.and_then(|last| {
        looks_signed_out(last.error.as_deref()?).then_some(last.picks.as_ref()?.harness)
    });
    Some(ChatNow {
        title: chat.title.clone(),
        picks: chat.picks.clone(),
        running: hub.is_running(id),
        trouble: hub.trouble(id).map(String::from),
        sign_in: signed_out.map(|harness| harness.sign_in_command().to_string()),
        from,
        messages: chat.messages[from..].to_vec(),
    })
}

impl MuxelApp {
    /// The hub as it is, for a page that looks at it all the time.
    fn web_chats(&mut self, cx: &mut Context<Self>) -> Entity<ChatHub> {
        match self.chat_ui.hub() {
            Some(hub) => hub.clone(),
            None => self.chat_hub(cx),
        }
    }

    /// What a browser asks about chats. Gives back what is about something else.
    pub(super) fn web_look_at_chats(
        &mut self,
        browser: Option<Uuid>,
        ask: Ask,
        cx: &mut Context<Self>,
    ) -> Result<Result<Wanted, String>, Ask> {
        let told = |told: Told| Ok(Wanted::new(move || Ok(told)));
        Ok(match ask {
            Ask::Chats { using } => {
                let hub = self.web_chats(cx);
                if let Some(harness) = using {
                    hub.update(cx, |hub, cx| hub.ensure_models(harness, cx));
                }
                told(Told::Chats(listed(hub.read(cx))))
            }
            Ask::Chat { chat, from } => {
                let hub = self.web_chats(cx);
                hub.update(cx, |hub, _| hub.open(chat));
                let now = now(hub.read(cx), chat, from);
                let gone = || t("This chat can't be read.").to_string();
                now.ok_or_else(gone).and_then(|now| told(Told::Chat(now)))
            }
            Ask::FindChats { text } => {
                let store = self.web_chats(cx).read(cx).store();
                Ok(Wanted::new(move || {
                    let chats = store.search(text.trim()).into_iter().collect();
                    Ok(Told::FindChats(FoundChats { chats }))
                }))
            }
            Ask::SendChat {
                chat,
                picks,
                text,
                files,
            } => self
                .web_send_chat(browser, chat, *picks, text, &files, cx)
                .and_then(|chat| told(Told::SendChat(SentChat { chat }))),
            other => return Err(other),
        })
    }

    fn web_send_chat(
        &mut self,
        browser: Option<Uuid>,
        chat: Option<Uuid>,
        picks: ChatPicks,
        text: String,
        files: &[Uuid],
        cx: &mut Context<Self>,
    ) -> Result<Uuid, String> {
        let drafts = match browser {
            Some(browser) => self.web.chat_files.find(browser, files)?,
            None if files.is_empty() => Vec::new(),
            None => return Err(t("Not connected to muxel").to_string()),
        };
        let text = text.trim().to_string();
        if text.is_empty() && drafts.is_empty() {
            return Err(t("There is nothing to send.").to_string());
        }
        let hub = self.chat_hub(cx);
        let sent = hub.update(cx, |hub, cx| {
            let models = hub.models(picks.harness).models;
            let picks = picks.fitting(&models);
            let image = |draft: &Draft| draft.accepted.kind == AttachmentKind::Image;
            if drafts.iter().any(image)
                && !images_for(picks.harness, &models, picks.model.as_deref())
            {
                let why = t("This model doesn't take images. Remove them, or pick another model.");
                return Err(why.to_string());
            }
            hub.send(chat, picks, text, &drafts, cx)
        })?;
        for file in files {
            self.web.chat_files.drop(browser.unwrap_or_default(), *file);
        }
        Ok(sent)
    }

    pub(super) fn web_retry_chat(
        &mut self,
        chat: Uuid,
        picks: ChatPicks,
        cx: &mut Context<Self>,
    ) -> Did {
        let hub = self.chat_hub(cx);
        hub.update(cx, |hub, cx| {
            let picks = picks.fitting(&hub.models(picks.harness).models);
            hub.retry(chat, picks, cx)
        })?;
        Ok(None)
    }

    pub(super) fn web_stop_chat(&mut self, chat: Uuid, cx: &mut Context<Self>) {
        self.web_chats(cx).update(cx, |hub, _| hub.stop(chat));
    }

    pub(super) fn web_rename_chat(&mut self, chat: Uuid, to: &str, cx: &mut Context<Self>) -> Did {
        let hub = self.web_chats(cx);
        hub.update(cx, |hub, cx| hub.rename(chat, to, cx))?;
        Ok(None)
    }

    pub(super) fn web_delete_chat(&mut self, chat: Uuid, cx: &mut Context<Self>) {
        self.web_chats(cx)
            .update(cx, |hub, cx| hub.delete(chat, cx));
    }

    pub(super) fn web_list_chat_models(&mut self, harness: Harness, cx: &mut Context<Self>) {
        // A CLI may have been installed since.
        self.chat_hub(cx)
            .update(cx, |hub, cx| hub.refresh_models(harness, cx));
    }

    /// Keep a file until `browser` sends it.
    pub(super) fn web_take_chat_file(
        &mut self,
        browser: Option<Uuid>,
        file: Uuid,
        name: &str,
        bytes: Vec<u8>,
    ) -> Result<(), String> {
        let browser = browser.ok_or_else(|| t("Not connected to muxel").to_string())?;
        let accepted = attach::accept(&bytes).map_err(|why| why_refused(name, why))?;
        let draft = Draft {
            name: name.to_string(),
            accepted,
            bytes: bytes.into(),
        };
        self.web.chat_files.add(browser, file, draft)
    }

    /// Where the file is that went with a message.
    pub(super) fn web_chat_attachment(
        &mut self,
        chat: Uuid,
        file: &str,
        cx: &mut Context<Self>,
    ) -> Result<PathBuf, String> {
        let hub = self.web_chats(cx);
        hub.update(cx, |hub, _| hub.open(chat));
        let hub = hub.read(cx);
        let sent = hub.chat(chat).into_iter().flat_map(|chat| &chat.messages);
        let sent = sent.flat_map(|message| &message.attachments);
        sent.into_iter()
            .find(|sent| sent.file == file)
            .and_then(|sent| hub.attachment_path(chat, sent))
            .ok_or_else(|| t("That file is gone").to_string())
    }
}
