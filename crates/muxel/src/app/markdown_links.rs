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
        let focus = match event {
            ClickEvent::Mouse(click) => match click.up.button {
                MouseButton::Left => OpenFocus::Focus,
                MouseButton::Middle => OpenFocus::Background,
                _ => return,
            },
            ClickEvent::Touch(click) if click.long_press => return,
            ClickEvent::Keyboard(_) | ClickEvent::Touch(_) => OpenFocus::Focus,
        };
        let href = href.clone();
        // The file can open in this window, which is busy with the click.
        cx.defer(move |cx| follow_link(&href, editor, focus, cx));
    }
}

fn follow_link(href: &str, editor: Option<EntityId>, focus: OpenFocus, cx: &mut App) {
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
        Some((pane, pid, folder.into_owned(), app.project_window(pid)?))
    });
    let folder = source.as_ref().map(|(_, _, folder, _)| folder.as_str());
    match (resolve(href, folder), source) {
        (MarkdownLink::System, _) => cx.open_url(href.trim()),
        (MarkdownLink::Here, _) => {}
        (MarkdownLink::File { path, line }, Some((pane, pid, _, window))) => {
            let link = LinkedFile {
                pane,
                pid,
                path,
                line,
                focus,
            };
            MuxelApp::update_in_window(&app.downgrade(), window, cx, |app, window, cx| {
                app.open_linked_file(link, window, cx);
            });
        }
        _ => app.update(cx, |app, cx| {
            app.add_event(NotifKind::Error, t("Link not opened"), for_notice(href));
            cx.notify();
        }),
    }
}

/// What a notification shows of an address or a path from a link. Anybody can have
/// written it, and a `data:` address can hold a whole picture.
fn for_notice(link: &str) -> String {
    let text = link.chars().filter(|c| !c.is_control());
    text.take(300).collect()
}

/// A file that a link in the Markdown pane `pane` goes to, on the computer that
/// pane's project `pid` is on.
pub(super) struct LinkedFile {
    pub(super) pane: Uuid,
    pub(super) pid: Uuid,
    pub(super) path: String,
    pub(super) line: Option<u32>,
    pub(super) focus: OpenFocus,
}

/// Where you are: the window in front, each window's focus, and what the main
/// window shows.
#[derive(PartialEq)]
pub(super) struct Whereabouts {
    front: Option<AnyWindowHandle>,
    focus: Vec<(AnyWindowHandle, Option<FocusHandle>)>,
    project: Option<Uuid>,
    view: hotbar::MainView,
}

impl MuxelApp {
    pub(super) fn whereabouts(&self, window: &Window, cx: &mut App) -> Whereabouts {
        Whereabouts {
            front: cx.active_window(),
            focus: window_focus(window, cx),
            project: self.workspace.active_project,
            view: self.main_view,
        }
    }

    fn open_linked_file(&mut self, link: LinkedFile, window: &mut Window, cx: &mut Context<Self>) {
        let pid = link.pid;
        let file = Path::new(&link.path);
        let name = for_notice(&link.path);
        let named = [("path", name.as_str())];
        let host = self.files_host(pid);
        // Without the built-in browser a PDF would go to the system's viewer. And a
        // picture is always loaded from this computer.
        let elsewhere = if crate::editor::is_pdf_path(file) {
            !self.embeds_pages()
        } else {
            host.is_some() && crate::editor::is_image_path(file)
        };
        if elsewhere {
            return self.linked_file_trouble(tf("muxel can't show {path}.", &named), cx);
        }
        if host.is_none() {
            return if file.is_file() {
                self.show_linked_file(link, window, cx)
            } else {
                self.linked_file_missing(&link, cx)
            };
        }
        let Some(loc) = self.repo_loc(pid) else {
            return self.linked_file_unread(&link.path, cx);
        };
        // The editor shows a missing file as a new, empty one, so ask first. With no
        // bytes allowed, the host only says whether the file is there.
        let path = link.path.clone();
        let from = self.whereabouts(window, cx);
        cx.spawn(async move |this, cx| {
            let found = cx
                .background_executor()
                .spawn(async move { integrations::read_remote_text(&loc, &path, 0) })
                .await;
            // The window the project is in now. If it was closed, or is on another
            // host, the path is no longer that file.
            let shown = this.read_with(cx, |this, _| {
                let same = this.files_host(pid) == host;
                this.project_window(pid).filter(|_| same)
            });
            if let Ok(Some(window)) = shown {
                Self::update_in_window(&this, window, cx, |this, window, cx| {
                    this.linked_file_answer(link, found, from, window, cx);
                });
            }
        })
        .detach();
    }

    /// What the host said of a linked file, maybe long after the click. `from`: where
    /// you were at the click.
    pub(super) fn linked_file_answer(
        &mut self,
        mut link: LinkedFile,
        found: Result<Option<String>, Unreadable>,
        from: Whereabouts,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match found {
            Ok(None) => return self.linked_file_missing(&link, cx),
            // A folder, one that needs other rights, or a host that's gone.
            Err(Unreadable::Failed(_)) => return self.linked_file_unread(&link.path, cx),
            // Too large: with no bytes allowed, every file that's there is.
            _ => {}
        }
        // You went on meanwhile. Coming forward would take the keys you type there.
        if self.whereabouts(window, cx) != from {
            link.focus = OpenFocus::Background;
        }
        self.show_linked_file(link, window, cx);
    }

    fn linked_file_missing(&mut self, link: &LinkedFile, cx: &mut Context<Self>) {
        let name = for_notice(&link.path);
        let missing = tf("There is no file at {path}.", &[("path", &name)]);
        self.linked_file_trouble(missing, cx);
    }

    fn linked_file_unread(&mut self, path: &str, cx: &mut Context<Self>) {
        let named = [("path", &*for_notice(path))];
        let unread = tf("{path} couldn't be read from the remote host.", &named);
        self.linked_file_trouble(unread, cx);
    }

    fn linked_file_trouble(&mut self, why: String, cx: &mut Context<Self>) {
        self.add_event(NotifKind::Error, t("Couldn't open file"), why);
        cx.notify();
    }

    fn show_linked_file(&mut self, link: LinkedFile, window: &mut Window, cx: &mut Context<Self>) {
        let focus = link.focus;
        self.open_with_focus(focus, window, cx, |this, window, cx| {
            let origin = ResourceOrigin::Pane(link.pane);
            let path = Some(PathBuf::from(link.path));
            let opened = this.open_editor_at(link.pid, path, origin, focus, window, cx);
            // Rendered Markdown has no lines to go to.
            if let Some(line) = link.line
                && let Some(iid) = opened
                && let Some(editor) = this.open_editor_view(iid)
                && !editor.read(cx).show_rendered()
            {
                let owner = this.editor_secondary_window(iid).or(this.main_window);
                in_window(owner, window, cx, |window, cx| {
                    editor.update(cx, |editor, cx| {
                        editor.goto_line(line.saturating_sub(1), window, cx)
                    });
                });
            }
        });
        // The click can have come from a popped-out pane.
        if focus == OpenFocus::Focus {
            window.activate_window();
        }
    }
}
