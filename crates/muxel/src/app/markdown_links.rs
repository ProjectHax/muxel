//! Links in rendered Markdown. [`muxel_core::markdown_link`] says where one goes:
//! the web and mail to the system, a file to muxel's editor. The rest is named in a
//! notification and not opened.

use super::*;
use gpui_component::text::TextView;
use muxel_core::markdown_link::{MarkdownLink, resolve};

/// gpui-component's view of Markdown, with muxel's links. `editor` is the view of
/// the file that `text` is from, where its links to other files start.
#[track_caller]
pub(crate) fn markdown(text: impl Into<SharedString>, editor: Option<EntityId>) -> TextView {
    gpui_component::text::markdown(text)
        .selectable(true)
        .on_link_click(open_link(editor))
}

/// What a click on a link does. Each view of Markdown needs this: without it,
/// gpui-component hands any address to the system, which starts what it names.
pub(crate) fn open_link(
    editor: Option<EntityId>,
) -> impl Fn(&SharedString, &ClickEvent, &mut Window, &mut App) + Send + Sync + 'static {
    move |href, event, _, cx| {
        let opens = match event {
            ClickEvent::Mouse(click) => {
                matches!(click.up.button, MouseButton::Left | MouseButton::Middle)
            }
            ClickEvent::Keyboard(_) => true,
            ClickEvent::Touch(click) => !click.long_press,
        };
        if opens {
            let href = href.clone();
            // The file can open in this window, which is busy with the click.
            cx.defer(move |cx| follow_link(&href, editor, cx));
        }
    }
}

fn follow_link(href: &str, editor: Option<EntityId>, cx: &mut App) {
    let handle = cx.try_global::<MuxelHandle>();
    let Some(app) = handle.and_then(|handle| handle.0.upgrade()) else {
        return;
    };
    let source = editor.and_then(|editor| {
        let app = app.read(cx);
        let mut views = app.editor_views();
        let (pane, view) = views.find(|(_, view)| view.entity_id() == editor)?;
        let folder = view.read(cx).path()?.parent()?.to_string_lossy();
        let pid = app.workspace.instance(pane)?.project_id;
        Some((pane, folder.into_owned(), app.project_window(pid)?))
    });
    let folder = source.as_ref().map(|(_, folder, _)| folder.as_str());
    match (resolve(href, folder), source) {
        (MarkdownLink::System, _) => cx.open_url(href.trim()),
        (MarkdownLink::Here, _) => {}
        (MarkdownLink::File { path, line }, Some((pane, _, window))) => {
            MuxelApp::update_in_window(&app.downgrade(), window, cx, |app, window, cx| {
                app.open_linked_file(pane, path, line, window, cx);
            });
        }
        _ => app.update(cx, |app, cx| {
            // A `data:` address can hold a whole picture.
            let address: String = href.chars().take(200).collect();
            app.add_event(NotifKind::Error, t("Link not opened"), address);
            cx.notify();
        }),
    }
}

impl MuxelApp {
    /// Open the file a link in the Markdown pane `pane` goes to, on the computer
    /// that pane's project is on.
    fn open_linked_file(
        &mut self,
        pane: Uuid,
        path: String,
        line: Option<u32>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(pid) = self.workspace.instance(pane).map(|i| i.project_id) else {
            return;
        };
        let file = PathBuf::from(&path);
        let named = [("path", path.as_str())];
        let remote = self.files_host(pid).is_some();
        // Without the built-in browser a PDF would go to the system's viewer. And a
        // picture is always loaded from this computer.
        let elsewhere = if crate::editor::is_pdf_path(&file) {
            !self.embeds_pages()
        } else {
            remote && crate::editor::is_image_path(&file)
        };
        if elsewhere {
            return self.linked_file_trouble(tf("muxel can't show {path}.", &named), cx);
        }
        let missing = tf("There is no file at {path}.", &named);
        if !remote {
            return if file.is_file() {
                self.show_linked_file(pane, pid, file, line, window, cx)
            } else {
                self.linked_file_trouble(missing, cx)
            };
        }
        let Some(loc) = self.repo_loc(pid) else {
            let unread = tf("{path} couldn't be read from the remote host.", &named);
            return self.linked_file_trouble(unread, cx);
        };
        // The editor shows a missing file as a new, empty one, so ask first. With no
        // bytes allowed, the host only says whether the file is there.
        cx.spawn_in(window, async move |this, cx| {
            let found = cx
                .background_executor()
                .spawn(async move { integrations::read_remote_text(&loc, &path, 0) })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                if found == Ok(None) {
                    this.linked_file_trouble(missing, cx);
                } else {
                    this.show_linked_file(pane, pid, file, line, window, cx);
                }
            });
        })
        .detach();
    }

    fn linked_file_trouble(&mut self, why: String, cx: &mut Context<Self>) {
        self.add_event(NotifKind::Error, t("Couldn't open file"), why);
        cx.notify();
    }

    fn show_linked_file(
        &mut self,
        pane: Uuid,
        pid: Uuid,
        file: PathBuf,
        line: Option<u32>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let origin = ResourceOrigin::Pane(pane);
        let opened = self.open_editor_at(pid, Some(file), origin, OpenFocus::Focus, window, cx);
        // The click can have come from a popped-out pane.
        window.activate_window();
        // Rendered Markdown has no lines to go to.
        if let Some(line) = line
            && let Some(iid) = opened
            && let Some(editor) = self.open_editor_view(iid)
            && !editor.read(cx).show_rendered()
        {
            let owner = self.editor_secondary_window(iid).or(self.main_window);
            in_window(owner, window, cx, |window, cx| {
                editor.update(cx, |editor, cx| {
                    editor.goto_line(line.saturating_sub(1), window, cx)
                });
            });
        }
    }
}
