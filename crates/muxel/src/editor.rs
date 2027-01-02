//! A code-editor pane backed by gpui-component's code editor
//! (syntax highlighting, line numbers, indent guides, folding, Ctrl+F find,
//! tab indent, undo — all provided by the widget). This module adds file
//! load/save plumbing, language detection, and a dirty flag on top.

use crate::app::markdown_links::markdown;
use crate::i18n::{t, tf};
use gpui::*;
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::input::{
    Editor, EditorState, InputEvent, Position, Rope, RopeExt as _, TabSize,
};
use gpui_component::{ActiveTheme, Sizable};
use std::hash::{DefaultHasher, Hash as _, Hasher as _};
use std::io::{ErrorKind, Read as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, TryLockError};
use std::time::SystemTime;

/// Files larger than this, local or remote, aren't opened as text.
pub const MAX_EDITOR_BYTES: u64 = 8 * 1024 * 1024;

/// How much is read of a file that held `known` when its editor last read or wrote it:
/// to see whether it changed, to show it again, and to save over it. An earlier save
/// may have taken it past what opens.
pub(crate) fn max_bytes(known: Option<&str>) -> u64 {
    MAX_EDITOR_BYTES.max(known.map_or(0, |known| known.len() as u64))
}

/// What a file is known to hold (see `EditorView::known_text`), for the UI thread, which
/// never waits for it. `None` while a save on another thread has it. That says nothing
/// about the file: whoever asked does nothing for now.
pub(crate) fn try_known(known: &Mutex<Option<String>>) -> Option<MutexGuard<'_, Option<String>>> {
    match known.try_lock() {
        Ok(known) => Some(known),
        Err(TryLockError::Poisoned(known)) => Some(known.into_inner()),
        Err(TryLockError::WouldBlock) => None,
    }
}

/// Why a file can't be shown as text. Its pane says so in place of the text: an
/// empty buffer there would look like an empty file, and saving would make it one.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Unreadable {
    /// Over [`MAX_EDITOR_BYTES`].
    TooLarge,
    /// Not UTF-8: a picture, a program, text in another encoding. The checksum tells
    /// one version of the file from the next.
    NotText(u64),
    /// Reading it failed, with this error.
    Failed(String),
}

impl Unreadable {
    pub(crate) fn not_text(bytes: &[u8]) -> Self {
        let mut checksum = DefaultHasher::new();
        bytes.hash(&mut checksum);
        Self::NotText(checksum.finish())
    }

    /// The reason, said of the file called `name`.
    pub(crate) fn message(&self, name: &str) -> String {
        match self {
            Self::TooLarge => tf(
                "{name} is larger than {max} MB, so muxel can't edit or save it.",
                &[
                    ("name", name),
                    ("max", &(MAX_EDITOR_BYTES / (1024 * 1024)).to_string()),
                ],
            ),
            Self::NotText(_) => tf(
                "{name} isn't UTF-8 text, so muxel can't edit or save it.",
                &[("name", name)],
            ),
            Self::Failed(error) => tf(
                "{name} couldn't be read: {error}",
                &[("name", name), ("error", error)],
            ),
        }
    }
}

/// User-configurable editor appearance/behavior (from `Settings`).
#[derive(Clone)]
pub struct EditorConfig {
    /// Empty = the theme's monospace font.
    pub font_family: String,
    pub font_size: f32,
    pub tab_size: usize,
    pub soft_wrap: bool,
    pub line_numbers: bool,
    pub indent_guides: bool,
}

impl Default for EditorConfig {
    fn default() -> Self {
        Self {
            font_family: String::new(),
            font_size: 13.0,
            tab_size: 4,
            soft_wrap: false,
            line_numbers: true,
            indent_guides: true,
        }
    }
}

/// One editor pane: an open file (or an unsaved "Untitled" buffer), or — when
/// `diff_dir` is set — a read-only git-diff view of that directory.
pub struct EditorView {
    input: Entity<EditorState>,
    path: Option<PathBuf>,
    dirty: bool,
    /// Last clean buffer, for detecting edits accepted without InputEvent::Change.
    clean_text: Rope,
    /// How often the text field has said that its text changed.
    edits: u64,
    config: EditorConfig,
    /// Set for read-only diff panes: the directory whose `git diff` is shown.
    diff_dir: Option<PathBuf>,
    /// The file is an image — offer a rendered (`img`) view.
    is_image: bool,
    /// Loaded image bytes for a remote image (`on_host && is_image`), so GPUI
    /// renders from memory and never probes the local disk for a remote path.
    remote_image: Option<RemoteImage>,
    /// The file is markdown (`.md`/`.markdown`) — offer a rendered view.
    is_markdown: bool,
    /// Show the rendered view (image / markdown) vs the raw text editor.
    show_rendered: bool,
    /// The editor frame's focus. The text input isn't drawn while the
    /// rendered view shows, and GPUI sends the keys of a focused handle that
    /// isn't drawn to the window root, past every binding in the pane.
    view_focus: FocusHandle,
    /// "Copy as rich text" just succeeded: the header shows a check briefly.
    rich_copied: bool,
    /// Counts copies, so an earlier copy's timer can't clear a later one's check.
    rich_copy_count: u64,
    /// A rich-text copy is converting in the background.
    rich_copy_converting: bool,
    /// Latest external change that could not be applied without discarding edits.
    external_change: Option<ExternalChange>,
    /// Last observed on-disk revision; polled off the UI thread.
    disk_stamp: Option<DiskStamp>,
    /// A remote file whose contents haven't arrived over SSH; saving would
    /// overwrite the file with this placeholder buffer.
    remote_pending: bool,
    /// Saves go to the project's SSH host, so what `path` holds on this computer is
    /// another file.
    on_host: bool,
    /// The file has no text to show, so the buffer isn't what it holds.
    unreadable: Option<Unreadable>,
    /// Scroll to the cursor once the text is laid out: it was put on a line before the
    /// first draw, when the text field can't tell where that is.
    reveal_cursor: bool,
    /// What the file held when this editor last read or wrote it, or was told to
    /// write over it. `None` where that isn't known, which is not an empty file. A save
    /// compares it with what the file holds by then, and has the lock while it runs
    /// (see `integrations::save_remote_text`). That takes a while over SSH or on a slow
    /// drive, so the UI thread replaces this or uses [`try_known`].
    known_text: Arc<Mutex<Option<String>>>,
    #[cfg(all(test, windows))]
    last_input_window: std::cell::Cell<Option<WindowId>>,
}

/// State of a remote image fetched over SSH for [`EditorView`].
#[derive(Clone)]
pub(crate) enum RemoteImage {
    /// Waiting for image bytes from the remote host.
    Pending,
    /// Image bytes ready for GPUI `img(Arc<gpui::Image>)`.
    Ready(Arc<gpui::Image>),
    /// Fetch failed or bytes aren't a recognized image format.
    Failed,
}

#[derive(Clone)]
pub(crate) enum ExternalChange {
    Modified(String),
    Deleted,
    Unavailable(Unreadable),
    /// The user answered `Unavailable` with **Keep open**: a save may replace the
    /// file, unless something else has become of it by then.
    KeptOver(Unreadable),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct DiskStamp {
    modified: Option<SystemTime>,
    len: u64,
}

pub(crate) enum DiskChange {
    Content {
        stamp: DiskStamp,
        content: String,
    },
    Deleted,
    Unavailable {
        stamp: DiskStamp,
        reason: Unreadable,
    },
}

pub(crate) fn disk_stamp(path: &Path) -> Option<DiskStamp> {
    let metadata = std::fs::metadata(path).ok()?;
    Some(DiskStamp {
        modified: metadata.modified().ok(),
        len: metadata.len(),
    })
}

/// Poll one text file. Metadata is cheap; content is read only after its stamp changes,
/// and up to `max_bytes` of it.
pub(crate) fn read_disk_change(
    path: &Path,
    known: Option<DiskStamp>,
    max_bytes: u64,
) -> Option<DiskChange> {
    let Some(stamp) = disk_stamp(path) else {
        return known.is_some().then_some(DiskChange::Deleted);
    };
    if known == Some(stamp) {
        return None;
    }
    Some(match read_text_file(path, max_bytes) {
        Ok(Some(content)) => DiskChange::Content { stamp, content },
        Ok(None) => DiskChange::Deleted,
        Err(reason) => DiskChange::Unavailable { stamp, reason },
    })
}

/// Whether `path` is a markdown file by extension.
fn is_markdown_path(p: &Path) -> bool {
    p.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("md") || e.eq_ignore_ascii_case("markdown"))
}

/// Whether `path` is an HTML file by extension.
pub(crate) fn is_html_path(p: &Path) -> bool {
    p.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("html") || e.eq_ignore_ascii_case("htm"))
}

/// Whether `path` is an SVG image by extension (both editable text and renderable).
pub(crate) fn is_svg_path(p: &Path) -> bool {
    p.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("svg"))
}

/// Whether `path` is a PDF by extension: shown as a page, never as text.
pub(crate) fn is_pdf_path(p: &Path) -> bool {
    p.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("pdf"))
}

/// Whether `path` is a renderable image by extension (`img()` decodes these,
/// incl. SVG via rasterization).
pub(crate) fn is_image_path(p: &Path) -> bool {
    p.extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .is_some_and(|e| {
            matches!(
                e.as_str(),
                "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "ico" | "svg"
            )
        })
}

/// Build an in-memory GPUI [`Image`] from raw file bytes fetched over SSH.
pub(crate) fn image_from_bytes(path: &Path, bytes: Vec<u8>) -> Option<Arc<gpui::Image>> {
    if bytes.is_empty() {
        return None;
    }
    let format = match image::guess_format(&bytes) {
        Ok(image::ImageFormat::Png) => gpui::ImageFormat::Png,
        Ok(image::ImageFormat::Jpeg) => gpui::ImageFormat::Jpeg,
        Ok(image::ImageFormat::Gif) => gpui::ImageFormat::Gif,
        Ok(image::ImageFormat::WebP) => gpui::ImageFormat::Webp,
        Ok(image::ImageFormat::Bmp) => gpui::ImageFormat::Bmp,
        Ok(image::ImageFormat::Ico) => gpui::ImageFormat::Ico,
        Ok(image::ImageFormat::Tiff) => gpui::ImageFormat::Tiff,
        Ok(image::ImageFormat::Pnm) => gpui::ImageFormat::Pnm,
        _ if is_svg_path(path) => gpui::ImageFormat::Svg,
        _ => return None,
    };
    Some(Arc::new(gpui::Image::from_bytes(format, bytes)))
}

impl EditorView {
    /// Open `path` (or a blank Untitled buffer when `None`).
    pub fn open(
        path: Option<PathBuf>,
        config: EditorConfig,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        // No file there yet is a new, empty one.
        let read = |path| read_text_file(path, MAX_EDITOR_BYTES).map(Option::unwrap_or_default);
        let (known, unreadable) = match path.as_deref().map(read) {
            Some(Err(reason)) => (None, Some(reason)),
            Some(Ok(text)) => (Some(text), None),
            None => (None, None),
        };
        let language = path
            .as_deref()
            .map(language_for_path)
            .unwrap_or("text")
            .to_string();
        let content = known.clone().unwrap_or_default();
        let mut editor = Self::build(path, content, language, None, false, config, window, cx);
        editor.disk_stamp = editor.path.as_deref().and_then(disk_stamp);
        editor.known_text = Arc::new(Mutex::new(known));
        editor.unreadable = unreadable;
        editor
    }

    /// Open a remote `path` as an empty placeholder until SSH supplies its text
    /// (or a blank Untitled buffer when `None`). Unlike [`Self::open`], this
    /// never reads a same-named local file and blocks saving until content
    /// arrives.
    pub fn open_remote(
        path: Option<PathBuf>,
        config: EditorConfig,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let language = path
            .as_deref()
            .map(language_for_path)
            .unwrap_or("text")
            .to_string();
        let pending = path.is_some();
        let mut editor = Self::build(
            path,
            String::new(),
            language,
            None,
            false,
            config,
            window,
            cx,
        );
        editor.remote_pending = pending;
        editor.on_host = true;
        editor.remote_image = editor.is_image.then_some(RemoteImage::Pending);
        editor
    }

    /// Re-create an editor from captured state (used when popping a pane out to
    /// its own window — gpui-component binds text-input focus to the creating
    /// window, so the view must be rebuilt rather than moved). Undo history is
    /// not preserved.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn from_state(
        text: String,
        path: Option<PathBuf>,
        language: String,
        cursor: Option<Position>,
        dirty: bool,
        clean_text: Rope,
        external_change: Option<ExternalChange>,
        disk_stamp: Option<DiskStamp>,
        show_rendered: bool,
        remote_pending: bool,
        on_host: bool,
        remote_image: Option<RemoteImage>,
        unreadable: Option<Unreadable>,
        known_text: Arc<Mutex<Option<String>>>,
        config: EditorConfig,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut editor = Self::build(path, text, language, cursor, dirty, config, window, cx);
        editor.clean_text = clean_text;
        editor.external_change = external_change;
        editor.disk_stamp = disk_stamp;
        editor.remote_pending = remote_pending;
        editor.on_host = on_host;
        editor.remote_image = remote_image;
        editor.known_text = known_text;
        if editor.is_renderable() {
            editor.show_rendered = show_rendered;
        }
        // After the view, which is the one its text comes back in.
        editor.unreadable = unreadable;
        editor
    }

    #[allow(clippy::too_many_arguments)]
    fn build(
        path: Option<PathBuf>,
        content: String,
        language: String,
        cursor: Option<Position>,
        dirty: bool,
        config: EditorConfig,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let cfg = config.clone();
        let input = cx.new(|cx| {
            EditorState::new(window, cx)
                .language(language)
                .auto_close(false)
                .smart_indent(false)
                .line_number(cfg.line_numbers)
                .indent_guides(cfg.indent_guides)
                .soft_wrap(cfg.soft_wrap)
                .tab_size(TabSize {
                    tab_size: cfg.tab_size,
                    hard_tabs: false,
                })
                .default_value(content)
        });
        // IME cancellation can emit Change after restoring the clean text.
        // Mark actual edits dirty; refresh the pane title's dirty dot once.
        cx.subscribe_in(
            &input,
            window,
            |this: &mut Self, input, ev: &InputEvent, _window, cx| {
                if !matches!(ev, InputEvent::Change) {
                    return;
                }
                this.edits += 1;
                if !this.dirty && input.read(cx).text() != &this.clean_text {
                    this.dirty = true;
                    cx.notify();
                }
            },
        )
        .detach();
        if let Some(pos) = cursor {
            // Not `set_cursor_position`, which takes the keyboard too.
            input.update(cx, |s, cx| {
                let at = s.text().position_to_offset(&pos);
                s.set_selected_range(at..at, cx);
            });
        }
        // Its caller says what is known of the file on this machine's disk: a
        // file on a host has a path that names something else here, or nothing.
        let stamp = None;
        let is_markdown = path.as_deref().is_some_and(is_markdown_path);
        let is_image = path.as_deref().is_some_and(is_image_path);
        let clean_text = input.read(cx).text().clone();
        Self {
            input,
            path,
            dirty,
            clean_text,
            edits: 0,
            config,
            diff_dir: None,
            is_image,
            remote_image: None,
            is_markdown,
            show_rendered: is_markdown || is_image,
            view_focus: cx.focus_handle(),
            rich_copied: false,
            rich_copy_count: 0,
            rich_copy_converting: false,
            external_change: None,
            disk_stamp: stamp,
            remote_pending: false,
            on_host: false,
            unreadable: None,
            reveal_cursor: false,
            known_text: Default::default(),
            #[cfg(all(test, windows))]
            last_input_window: Default::default(),
        }
    }

    /// Create a read-only git-diff view of `dir` showing `content`,
    /// syntax-highlighted via the "diff" grammar (green additions / red
    /// deletions / `@@` hunks). The buffer is never saved. `git diff` runs off
    /// the UI thread and arrives through `set_diff_content`.
    pub fn diff(
        dir: PathBuf,
        content: String,
        config: EditorConfig,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("diff")
                .line_number(false)
                .indent_guides(false)
                .soft_wrap(config.soft_wrap)
                .default_value(content)
        });
        Self {
            input,
            path: None,
            dirty: false,
            // Read-only diffs never reload from a file or need a clean snapshot.
            clean_text: Rope::new(),
            edits: 0,
            config,
            diff_dir: Some(dir),
            is_image: false,
            remote_image: None,
            is_markdown: false,
            show_rendered: false,
            view_focus: cx.focus_handle(),
            rich_copied: false,
            rich_copy_count: 0,
            rich_copy_converting: false,
            external_change: None,
            disk_stamp: None,
            remote_pending: false,
            on_host: false,
            unreadable: None,
            reveal_cursor: false,
            known_text: Default::default(),
            #[cfg(all(test, windows))]
            last_input_window: Default::default(),
        }
    }

    /// Whether this is a read-only diff pane.
    pub fn is_diff(&self) -> bool {
        self.diff_dir.is_some()
    }

    /// Whether this file has a rendered view (image or markdown) and raw text to
    /// switch to. A photo has only its picture.
    pub fn is_renderable(&self) -> bool {
        (self.is_markdown || self.is_image) && self.unreadable.is_none()
    }

    pub(crate) fn is_image(&self) -> bool {
        self.is_image
    }

    /// Whether this pane shows a binary raster image (no UTF-8 source editor).
    pub(crate) fn is_raster_image(&self) -> bool {
        self.is_image && !self.path.as_deref().is_some_and(is_svg_path)
    }

    pub(crate) fn remote_image(&self) -> Option<RemoteImage> {
        self.remote_image.clone()
    }

    /// Store raw image bytes fetched over SSH. Raster images are marked
    /// view-only (`Unreadable::NotText`) so they can never be saved over and
    /// offer no Raw/Rendered toggle, matching local photos.
    pub(crate) fn set_remote_image(&mut self, bytes: Vec<u8>, cx: &mut Context<Self>) {
        if let Some(RemoteImage::Ready(old)) = self.remote_image.take()
            && Arc::strong_count(&old) == 1
        {
            old.remove_asset(cx);
        }
        let parsed = self
            .path
            .as_deref()
            .and_then(|path| image_from_bytes(path, bytes.clone()));
        self.remote_image = Some(match parsed {
            Some(img) => RemoteImage::Ready(img),
            None => RemoteImage::Failed,
        });
        if self.is_raster_image() {
            self.remote_pending = false;
            self.unreadable = Some(Unreadable::not_text(&bytes));
        }
        cx.notify();
    }

    /// Record that fetching a remote image over SSH failed.
    pub(crate) fn set_remote_image_failed(
        &mut self,
        reason: Unreadable,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.remote_image = Some(RemoteImage::Failed);
        self.set_unreadable(reason, window, cx);
    }

    pub(crate) fn is_pollable_text(&self) -> bool {
        self.path.is_some() && self.diff_dir.is_none() && !self.is_image
    }
    pub fn is_html(&self) -> bool {
        self.path.as_deref().is_some_and(is_html_path)
    }

    /// Whether the rendered view (vs raw editor) is currently shown.
    pub fn show_rendered(&self) -> bool {
        self.show_rendered
    }

    /// Toggle between the rendered view (image/markdown) and the raw text
    /// editor. Focus held in the view going away moves to the one shown.
    pub fn toggle_rendered(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_renderable() {
            let focused = self.has_keyboard(window, cx);
            self.show_rendered = !self.show_rendered;
            // Refresh a remote SVG preview from the current buffer when
            // toggling back to Rendered.
            if self.show_rendered && self.on_host && self.is_image {
                let bytes = self.text(cx).into_bytes();
                self.set_remote_image(bytes, cx);
            }
            if focused {
                window.focus(&self.focus_handle(cx), cx);
            }
            cx.notify();
        }
    }

    /// Whether "Copy as rich text" is offered: rendered Markdown only.
    pub fn can_copy_rich_text(&self) -> bool {
        self.is_markdown && self.show_rendered && self.unreadable.is_none()
    }

    /// Whether a rich-text copy just succeeded (the header shows a check).
    pub fn rich_text_copied(&self) -> bool {
        self.rich_copied
    }

    /// Start a rich-text copy: the document to convert, or `None` while an
    /// earlier copy is still converting, so a repeated click is ignored. An
    /// earlier copy's check goes, so it can't sit beside this one's error.
    pub fn begin_rich_copy(&mut self, cx: &mut Context<Self>) -> Option<String> {
        if self.rich_copy_converting {
            return None;
        }
        self.rich_copy_converting = true;
        if self.rich_copied {
            self.rich_copied = false;
            cx.notify();
        }
        Some(self.text(cx))
    }

    /// The conversion `begin_rich_copy` started has finished.
    pub fn end_rich_copy(&mut self) {
        self.rich_copy_converting = false;
    }

    /// Show the copied check for a moment.
    pub fn flash_rich_text_copied(&mut self, cx: &mut Context<Self>) {
        self.rich_copy_count += 1;
        let count = self.rich_copy_count;
        self.rich_copied = true;
        cx.notify();
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(1500))
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.rich_copy_count == count {
                    this.rich_copied = false;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// The directory a diff pane is showing (for dedup), if any.
    pub fn diff_dir(&self) -> Option<&Path> {
        self.diff_dir.as_deref()
    }

    /// Replace a diff pane's text with background-computed `content`, keeping
    /// the user's scroll position. Does nothing when the text is unchanged (so an
    /// idle diff never jumps) or when this isn't a diff pane.
    pub fn set_diff_content(&self, content: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.diff_dir.is_none() {
            return;
        }
        self.input.update(cx, |s, cx| {
            if &*s.value() == content.as_str() {
                return;
            }
            // `set_value` snaps scroll to the top; re-apply the saved offset
            // (clamped after the next layout) so reading isn't interrupted.
            let offset = s.scroll_offset();
            s.set_value(content, window, cx);
            s.set_scroll_offset(offset, cx);
        });
    }

    /// Apply updated editor settings live (font/wrap/line-numbers/indent guides;
    /// tab width applies to newly-opened editors).
    pub fn set_config(
        &mut self,
        config: EditorConfig,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Diff panes keep their fixed layout (no line numbers / indent guides);
        // only the font (read in `render`) follows the new config.
        if self.diff_dir.is_none() {
            self.input.update(cx, |s, cx| {
                s.set_line_number(config.line_numbers, window, cx);
                s.set_soft_wrap(config.soft_wrap, window, cx);
                s.set_indent_guides(config.indent_guides, window, cx);
            });
        }
        self.config = config;
        cx.notify();
    }

    /// Move the cursor to a 0-based line (used by find-in-project navigation).
    pub fn goto_line(&mut self, line: u32, window: &mut Window, cx: &mut Context<Self>) {
        self.goto_position(line, 0, window, cx);
    }

    /// Move the cursor to a zero-based source position.
    pub fn goto_position(
        &mut self,
        line: u32,
        character: u32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Moving the cursor focuses the input, which isn't drawn without text.
        if self.unreadable.is_some() {
            return;
        }
        #[cfg(all(test, windows))]
        self.last_input_window
            .set(Some(window.window_handle().window_id()));
        self.input.update(cx, |s, cx| {
            s.set_cursor_position(Position { line, character }, window, cx);
        });
        self.reveal_cursor = self.input.read(cx).visible_row_range().is_none();
    }

    fn is_composing(&self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.input.update(cx, |input, cx| {
            input.marked_text_range(window, cx).is_some()
        })
    }

    /// Unmarking IME text can commit it without emitting InputEvent::Change.
    /// Compare only when deciding whether a disk reload may discard the buffer.
    fn check_unreported_edits(&mut self, cx: &mut Context<Self>) {
        if !self.dirty && self.is_dirty(cx) {
            self.dirty = true;
            cx.notify();
        }
    }

    /// Reload an unchanged local buffer from disk. Dirty source always wins,
    /// and in-progress IME text stays in place until composition ends.
    pub fn reload_if_clean(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.on_host || self.dirty || self.is_composing(window, cx) {
            return;
        }
        let Some(path) = self.path.clone() else {
            return;
        };
        self.check_unreported_edits(cx);
        if self.dirty {
            return;
        }
        let Some(max_bytes) = self.max_bytes() else {
            return;
        };
        let Ok(Some(content)) = read_text_file(&path, max_bytes) else {
            return;
        };
        #[cfg(all(test, windows))]
        self.last_input_window
            .set(Some(window.window_handle().window_id()));
        self.disk_stamp = disk_stamp(&path);
        // It can be read, so a notice that it couldn't be is out of date.
        self.external_change = None;
        self.replace_disk_content(content, window, cx);
    }

    /// Apply a poll result, or retain the disk version beside dirty local edits.
    /// A file that was only touched, or holds what this buffer does, changed nothing.
    /// Keeping this state on the editor makes the same conflict UI work in main,
    /// secondary, and popped-out windows without app-level pane bookkeeping.
    pub(crate) fn apply_disk_change(
        &mut self,
        change: DiskChange,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A save is on its way, and this may be half of what it writes. Leave the old
        // stamp, so the next poll looks again.
        let known = self.known_text.clone();
        let Some(known) = try_known(&known) else {
            return;
        };
        match change {
            DiskChange::Content { stamp, content } => {
                if self.is_composing(window, cx) {
                    // Leave the old stamp so the next poll retries after the
                    // composition commits or cancels, using current disk text.
                    return;
                }
                self.check_unreported_edits(cx);
                self.disk_stamp = Some(stamp);
                if self.dirty && content != *self.input.read(cx).value() {
                    let touched = known.as_deref() == Some(content.as_str());
                    self.external_change = (!touched).then_some(ExternalChange::Modified(content));
                } else {
                    self.external_change = None;
                    self.replace_disk_content(content, window, cx);
                }
            }
            DiskChange::Deleted => {
                self.disk_stamp = None;
                self.external_change = Some(ExternalChange::Deleted);
            }
            DiskChange::Unavailable { stamp, reason } => {
                self.disk_stamp = Some(stamp);
                self.set_unreadable(reason, window, cx);
            }
        }
        cx.notify();
    }

    /// The file can't be read as text. A pane without its text says why in the
    /// text's place; one that has it keeps it, under a notice.
    pub(crate) fn set_unreadable(
        &mut self,
        reason: Unreadable,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.on_host && self.is_image && matches!(self.remote_image, Some(RemoteImage::Pending))
        {
            self.remote_image = Some(RemoteImage::Failed);
        }
        if self.lacks_text() {
            self.remote_pending = false;
            self.show_unreadable(Some(reason), window, cx);
        } else if !self.keeps_over(&reason) {
            self.external_change = Some(ExternalChange::Unavailable(reason));
            cx.notify();
        }
    }

    /// Whether **Keep open** has answered for this very version of the file. Without a
    /// checksum there's no telling whether it still is that one.
    fn keeps_over(&self, reason: &Unreadable) -> bool {
        matches!(reason, Unreadable::NotText(_)) && self.kept_over().as_ref() == Some(reason)
    }

    /// Show `unreadable` in place of the text, or the text again. Focus held in
    /// the view going away moves to the one shown.
    fn show_unreadable(
        &mut self,
        unreadable: Option<Unreadable>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let focused = self.has_keyboard(window, cx);
        self.unreadable = unreadable;
        if focused {
            window.focus(&self.focus_handle(cx), cx);
        }
        cx.notify();
    }

    /// Swap in the file's contents from disk, keeping the cursor and scroll
    /// position, and without moving focus. The cursor goes back with
    /// `set_selected_range`, which only moves it. gpui-component's
    /// `set_cursor_position` also focuses the input, and then a file an agent
    /// rewrites while it's open in a clean editor would take the keys from
    /// whatever had them, the agent's own terminal included.
    fn replace_disk_content(
        &mut self,
        content: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.unreadable.is_some() {
            self.show_unreadable(None, window, cx);
        }
        self.known_text = Arc::new(Mutex::new(Some(content.clone())));
        if &*self.input.read(cx).value() == content.as_str() {
            self.clean_text = self.input.read(cx).text().clone();
            self.dirty = false;
            return;
        }
        self.input.update(cx, |s, cx| {
            let offset = s.scroll_offset();
            let cursor = s.cursor_position();
            s.set_value(content, window, cx);
            let at = s.text().position_to_offset(&cursor);
            s.set_selected_range(at..at, cx);
            // Restoring the cursor scrolls it into view once layout exists.
            s.set_scroll_offset(offset, cx);
        });
        self.clean_text = self.input.read(cx).text().clone();
        self.dirty = false;
        cx.notify();
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }
    pub fn is_dirty(&self, cx: &App) -> bool {
        self.dirty || (self.diff_dir.is_none() && self.input.read(cx).text() != &self.clean_text)
    }
    /// What goes with this editor if it is dropped now.
    pub(crate) fn unsaved_text(&self, cx: &App) -> Option<Rope> {
        self.is_dirty(cx)
            .then(|| self.input.read(cx).text().clone())
    }
    #[cfg(test)]
    pub(crate) fn input_for_test(&self) -> Entity<EditorState> {
        self.input.clone()
    }
    #[cfg(all(test, windows))]
    pub(crate) fn last_input_window_for_test(&self) -> Option<WindowId> {
        self.last_input_window.get()
    }
    pub(crate) fn external_change(&self) -> Option<ExternalChange> {
        self.external_change.clone()
    }
    pub(crate) fn disk_stamp(&self) -> Option<DiskStamp> {
        self.disk_stamp
    }
    pub fn text(&self, cx: &App) -> String {
        self.input.read(cx).value().to_string()
    }
    pub fn cursor(&self, cx: &App) -> Position {
        self.input.read(cx).cursor_position()
    }
    /// Differs once something was typed. One letter in another's place leaves the cursor
    /// where it was, and text that an input method still composes isn't an edit yet.
    pub(crate) fn typed_so_far(&self, cx: &App) -> (u64, Position) {
        (self.edits, self.cursor(cx))
    }
    /// Language name for the current path (for pop-out re-creation).
    pub fn language(&self) -> String {
        self.path
            .as_deref()
            .map(language_for_path)
            .unwrap_or("text")
            .to_string()
    }

    /// The pane header title: "Diff · <dir>" for diff panes, else the file name
    /// (with a "●" dirty marker) or "Untitled".
    pub fn title(&self) -> String {
        if let Some(dir) = &self.diff_dir {
            let name = dir
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "diff".to_string());
            return tf("Diff · {name}", &[("name", &name)]);
        }
        let name = self.file_name();
        if self.dirty {
            format!("● {name}")
        } else {
            name
        }
    }

    fn file_name(&self) -> String {
        self.path
            .as_ref()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| t("Untitled").to_string())
    }

    /// The file now holds `saved`. What was typed since that text was taken,
    /// while it uploaded say, stays unsaved.
    pub fn mark_saved(&mut self, saved: &str, cx: &mut Context<Self>) {
        let was_dirty = self.dirty;
        let changed = self.external_change.take().is_some();
        self.clean_text = Rope::from(saved);
        self.disk_stamp = self.path.as_deref().and_then(disk_stamp);
        self.dirty = self.input.read(cx).text() != &self.clean_text;
        if was_dirty != self.dirty || changed {
            cx.notify();
        }
    }

    /// Save As put `text` at `path`, which is this editor's file from now on. That was
    /// on this computer, also for a pane that saves to a host. Nothing is known of
    /// what the host has at `path`.
    pub(crate) fn saved_as(&mut self, path: PathBuf, text: String, cx: &mut Context<Self>) {
        self.known_text = Arc::new(Mutex::new((!self.on_host).then_some(text)));
        self.set_path(path, cx);
    }

    /// Replace the buffer contents (used after an async remote read), keeping the
    /// path/language, and clear the dirty flag.
    pub fn set_content(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.unreadable.is_some() {
            self.show_unreadable(None, window, cx);
        }
        if self.on_host && self.is_image {
            self.set_remote_image(text.as_bytes().to_vec(), cx);
        }
        self.known_text = Arc::new(Mutex::new(Some(text.clone())));
        self.input.update(cx, |s, cx| s.set_value(text, window, cx));
        self.clean_text = self.input.read(cx).text().clone();
        self.dirty = false;
        self.remote_pending = false;
        self.external_change = None;
        self.disk_stamp = self.path.as_deref().and_then(disk_stamp);
        cx.notify();
    }

    pub(crate) fn remote_pending(&self) -> bool {
        self.remote_pending
    }

    pub(crate) fn on_host(&self) -> bool {
        self.on_host
    }

    /// The last clean text, for the editor in another window.
    pub(crate) fn clean_text(&self) -> Rope {
        self.clean_text.clone()
    }

    pub(crate) fn known_text(&self) -> Arc<Mutex<Option<String>>> {
        self.known_text.clone()
    }

    /// How much of its file on this computer this editor reads (see [`max_bytes`]), or
    /// `None` while a save has it (see [`try_known`]).
    pub(crate) fn max_bytes(&self) -> Option<u64> {
        try_known(&self.known_text).map(|known| max_bytes(known.as_deref()))
    }

    /// Whether the page is empty and its file is known to have been too, so that nothing
    /// was deleted here. While a save has it (see [`try_known`]) it's no.
    fn was_always_empty(&self, cx: &App) -> bool {
        self.input.read(cx).text().len() == 0
            && self.clean_text.len() == 0
            && try_known(&self.known_text).is_some_and(|known| known.as_deref() == Some(""))
    }

    pub(crate) fn unreadable(&self) -> Option<&Unreadable> {
        self.unreadable.as_ref()
    }

    /// Whether the buffer isn't the file's text: that hasn't arrived, or can't
    /// be read.
    pub(crate) fn lacks_text(&self) -> bool {
        self.remote_pending || self.unreadable.is_some()
    }

    /// Why saving would put something other than an edit of the file in its
    /// place, if it would. Once the file on disk turns unreadable, that is until
    /// the notice's **Keep open**.
    pub(crate) fn save_block(&self) -> Option<&Unreadable> {
        self.unreadable.as_ref().or(match &self.external_change {
            Some(ExternalChange::Unavailable(reason)) => Some(reason),
            _ => None,
        })
    }

    /// Why the file has no text, where the user chose to keep this one instead.
    pub(crate) fn kept_over(&self) -> Option<Unreadable> {
        match &self.external_change {
            Some(ExternalChange::KeptOver(reason)) => Some(reason.clone()),
            _ => None,
        }
    }

    /// The remote file's text, or `None` with no file there, for a buffer that
    /// already has some: typed before the file arrived, or loaded from it
    /// earlier. The buffer stays, and the notice says what became of the file.
    pub(crate) fn keep_over_remote(&mut self, now: Option<String>, cx: &mut Context<Self>) {
        self.external_change = match now {
            Some(text) if !text.is_empty() => Some(ExternalChange::Modified(text)),
            None if !self.remote_pending => Some(ExternalChange::Deleted),
            // A new file, or an empty one: nothing there to lose.
            _ => {
                self.known_text = Arc::new(Mutex::new(Some(String::new())));
                None
            }
        };
        self.remote_pending = false;
        cx.notify();
    }

    /// Whether a save would do anything: a diff, or a file that can't be saved
    /// over, has no Save button.
    pub(crate) fn can_save(&self) -> bool {
        !self.is_diff() && self.save_block().is_none()
    }

    /// `reason`, said of this editor's file.
    pub(crate) fn unreadable_message(&self, reason: &Unreadable) -> String {
        reason.message(&self.file_name())
    }

    /// A save wrote nothing because the file had changed: show that as the poll
    /// does for a local file.
    pub(crate) fn set_external_change(&mut self, change: ExternalChange, cx: &mut Context<Self>) {
        self.external_change = Some(change);
        cx.notify();
    }

    /// The file is called `path` now. What's unsaved, and what is known of the
    /// file on disk, stays as it was.
    pub(crate) fn file_renamed(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let lang = language_for_path(&path).to_string();
        self.input.update(cx, |s, cx| s.set_highlighter(lang, cx));
        self.path = Some(path);
        cx.notify();
    }

    /// Point the editor at a new on-disk path that has just been given its text
    /// (after Save As), re-detecting the syntax language, and clear the dirty flag.
    pub fn set_path(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let stamp = if self.on_host {
            None
        } else {
            disk_stamp(&path)
        };
        self.file_renamed(path, cx);
        self.clean_text = self.input.read(cx).text().clone();
        self.dirty = false;
        self.remote_pending = false;
        self.external_change = None;
        self.disk_stamp = stamp;
        cx.notify();
    }

    /// Explicit Reload discards all local text, including an active composition.
    pub(crate) fn reload_external_change(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.external_change, Some(ExternalChange::Modified(_))) {
            return;
        }
        // The file may have changed again since the question came. Nothing polls an
        // SVG, so that wouldn't show later either.
        let mut now = None;
        if let Some(path) = self.path.as_deref().filter(|_| !self.on_host) {
            // A save is on its way. It settles the question, or asks it again.
            let Some(max_bytes) = self.max_bytes() else {
                return;
            };
            match read_disk_change(path, None, max_bytes) {
                Some(DiskChange::Content { stamp, content }) => {
                    self.disk_stamp = Some(stamp);
                    now = Some(content);
                }
                // There's no text to take in place of the edits, so they stay.
                change => {
                    let change = change.unwrap_or(DiskChange::Deleted);
                    return self.apply_disk_change(change, window, cx);
                }
            }
        }
        let Some(ExternalChange::Modified(offered)) = self.external_change.take() else {
            return;
        };
        let content = now.unwrap_or(offered);
        // End composition even if the chosen disk text already equals the input.
        self.input
            .update(cx, |input, cx| input.unmark_text(window, cx));
        self.replace_disk_content(content, window, cx);
        self.dirty = false;
        cx.notify();
    }

    /// Dismiss the notice. The version it offered is then one this buffer may
    /// replace, so the next save goes through.
    pub(crate) fn keep_mine(&mut self, cx: &mut Context<Self>) {
        match self.external_change.take() {
            Some(ExternalChange::Modified(content)) => {
                self.known_text = Arc::new(Mutex::new(Some(content)));
                self.dirty = true;
            }
            // Such a page is no text to keep: saving it would only empty the file. It
            // says why the file can't be shown instead.
            Some(ExternalChange::Unavailable(reason)) if self.was_always_empty(cx) => {
                self.unreadable = Some(reason);
                self.dirty = false;
            }
            Some(ExternalChange::Unavailable(reason)) => {
                self.external_change = Some(ExternalChange::KeptOver(reason));
            }
            _ => {}
        }
        cx.notify();
    }

    fn render_external_change(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let no_disk_version = matches!(
            self.external_change,
            Some(ExternalChange::Deleted | ExternalChange::Unavailable(_))
        );
        let label = match self.external_change {
            Some(ExternalChange::Deleted) => t("Moved, deleted, or inaccessible on disk"),
            Some(ExternalChange::Unavailable(_)) => t("Couldn't read file from disk"),
            _ => t("File changed on disk"),
        };
        let mut actions = div().flex().items_center().gap_1();
        if !no_disk_version {
            actions = actions.child(
                Button::new("editor-external-reload")
                    .xsmall()
                    .label(t("Reload"))
                    .on_click(cx.listener(|this, _event, window, cx| {
                        this.reload_external_change(window, cx);
                    })),
            );
        }
        actions = actions.child(
            Button::new("editor-external-keep")
                .ghost()
                .xsmall()
                .label(if no_disk_version {
                    t("Keep open")
                } else {
                    t("Keep mine")
                })
                .on_click(cx.listener(|this, _event, window, cx| {
                    let focused = this.has_keyboard(window, cx);
                    this.keep_mine(cx);
                    // The text field may have given way to a message.
                    if focused {
                        window.focus(&this.focus_handle(cx), cx);
                    }
                })),
        );

        Some(
            div()
                .flex_none()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .px_2()
                .py_1()
                .bg(cx.theme().warning.opacity(0.14))
                .text_color(cx.theme().warning)
                .text_xs()
                .child(label)
                .child(actions)
                .into_any_element(),
        )
    }
}

impl EditorView {
    /// The typing target counts even before the first draw. In raw mode
    /// Find is its sibling, and the frame itself takes no typing.
    pub fn holds(&self, focus: &FocusHandle, window: &Window, cx: &App) -> bool {
        let target = self.focus_handle(cx);
        target.contains(focus, window)
            || (target != self.view_focus
                && *focus != self.view_focus
                && self.input.read(cx).search_session().open
                && self.view_focus.contains(focus, window))
    }

    pub fn has_keyboard(&self, window: &Window, cx: &App) -> bool {
        window
            .focused(cx)
            .is_some_and(|f| self.holds(&f, window, cx))
    }

    /// Whether the keyboard is in the bar that finds and replaces in the text.
    pub fn find_bar_focused(&self, window: &Window, cx: &App) -> bool {
        !self.focus_handle(cx).contains_focused(window, cx) && self.has_keyboard(window, cx)
    }
}

impl Focusable for EditorView {
    /// The handle of the view that's drawn: the rendered view's while it (or
    /// why there's no text) shows, otherwise the text input's.
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        if self.unreadable.is_some() || (self.show_rendered && self.is_renderable()) {
            self.view_focus.clone()
        } else {
            self.input.read(cx).focus_handle(cx)
        }
    }
}

#[cfg(test)]
thread_local! {
    /// How many times each editor view has rendered, for tests that need a
    /// pane to have been drawn or not.
    pub(crate) static TEST_RENDERS: std::cell::RefCell<std::collections::HashMap<gpui::EntityId, usize>> =
        Default::default();
}

impl Render for EditorView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        TEST_RENDERS.with(|renders| *renders.borrow_mut().entry(cx.entity_id()).or_default() += 1);
        if self.reveal_cursor {
            // After this draw. Rendered Markdown still has no text laid out then.
            cx.defer_in(window, |this, _, cx| {
                if this.input.read(cx).visible_row_range().is_some() {
                    this.reveal_cursor = false;
                    this.input.update(cx, |input, cx| {
                        input.set_selected_range(input.selected_range(), cx);
                    });
                }
            });
        }
        let notice = self
            .external_change
            .as_ref()
            .filter(|change| !matches!(change, ExternalChange::KeptOver(_)))
            .and_then(|_| self.render_external_change(cx));
        // Rendered image view (incl. SVG, which `img` rasterizes).
        let content = if self.is_image
            && self.show_rendered
            && let Some(path) = self.path.clone()
        {
            let body = if self.on_host {
                match &self.remote_image {
                    Some(RemoteImage::Ready(image)) => img(image.clone())
                        .max_w_full()
                        .with_fallback(|| {
                            div()
                                .child(t("Couldn't show this image"))
                                .into_any_element()
                        })
                        .into_any_element(),
                    Some(RemoteImage::Pending) => {
                        let name = self.file_name();
                        div()
                            .child(tf(
                                "Fetching {name} from the remote host…",
                                &[("name", &name)],
                            ))
                            .into_any_element()
                    }
                    Some(RemoteImage::Failed) | None => div()
                        .child(t("Couldn't show this image"))
                        .into_any_element(),
                }
            } else {
                img(path)
                    .max_w_full()
                    .with_fallback(|| {
                        div()
                            .child(t("Couldn't show this image"))
                            .into_any_element()
                    })
                    .into_any_element()
            };
            div()
                .id("img-view")
                .size_full()
                .overflow_scroll()
                .flex()
                .justify_center()
                .bg(cx.theme().background)
                .p_4()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(body)
                .into_any_element()
        } else if let Some(reason) = &self.unreadable {
            div()
                .id("unreadable-view")
                .debug_selector(|| "unreadable-view".into())
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .p_4()
                .bg(cx.theme().background)
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(self.unreadable_message(reason))
                .into_any_element()
        // Rendered markdown view: a fixed-size scrollable container holding the
        // formatted markdown (the editor text stays the source of truth, so
        // edits made in raw mode show here when toggled back).
        } else if self.is_markdown && self.show_rendered {
            let src = self.input.read(cx).value().to_string();
            div()
                .id("md-view")
                .debug_selector(|| "md-view".into())
                .size_full()
                .bg(cx.theme().background)
                .child(markdown(src, Some(cx.entity_id())).scrollable(true).p_4())
                .into_any_element()
        } else {
            let family: SharedString = if self.config.font_family.trim().is_empty() {
                cx.theme().mono_font_family.clone()
            } else {
                self.config.font_family.clone().into()
            };
            Editor::new(&self.input)
                .h(relative(1.))
                .bordered(false)
                .font_family(family)
                .text_size(px(self.config.font_size))
                .into_any_element()
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .children(notice)
            .child(
                div()
                    .track_focus(&self.view_focus)
                    .debug_selector(|| "editor-frame".into())
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, window, cx| {
                            if !window.default_prevented() {
                                window.focus(&this.focus_handle(cx), cx);
                                window.prevent_default();
                            }
                        }),
                    )
                    .key_context("Multiline")
                    .flex_1()
                    .min_h_0()
                    .child(content),
            )
            .into_any_element()
    }
}

/// Read a file of up to `max_bytes` as UTF-8 text. `Ok(None)`: there is no such file.
pub(crate) fn read_text_file(path: &Path, max_bytes: u64) -> Result<Option<String>, Unreadable> {
    if std::fs::metadata(path).is_ok_and(|meta| meta.len() > max_bytes) {
        return Err(Unreadable::TooLarge);
    }
    // The size above isn't all there is to read: a file can grow, and those in Linux's
    // `/proc` say 0, where `/proc/self/pagemap` goes on for 256 GB.
    let mut bytes = Vec::new();
    let read =
        std::fs::File::open(path).and_then(|file| file.take(max_bytes + 1).read_to_end(&mut bytes));
    match read {
        Ok(_) if bytes.len() as u64 > max_bytes => Err(Unreadable::TooLarge),
        Ok(_) => match String::from_utf8(bytes) {
            Ok(content) => Ok(Some(content)),
            Err(error) => Err(Unreadable::not_text(error.as_bytes())),
        },
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(Unreadable::Failed(e.to_string())),
    }
}

/// Map a file's extension to a gpui-component highlighter language name.
/// Unknown extensions return `"text"` (the highlighter falls back gracefully).
pub fn language_for_path(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "rs" => "rust",
        "py" | "pyi" | "pyw" => "python",
        "js" | "mjs" | "cjs" | "jsx" => "javascript",
        "ts" | "mts" | "cts" => "typescript",
        "tsx" => "tsx",
        "json" | "jsonc" => "json",
        "toml" => "toml",
        "yaml" | "yml" => "yaml",
        "md" | "markdown" => "markdown",
        "go" => "go",
        "c" | "h" => "c",
        "cpp" | "cc" | "cxx" | "hpp" | "hh" | "hxx" => "cpp",
        "cs" => "csharp",
        "html" | "htm" => "html",
        "css" | "scss" => "css",
        "sh" | "bash" | "zsh" => "bash",
        "rb" => "ruby",
        "java" => "java",
        "kt" | "kts" => "kotlin",
        "lua" => "lua",
        "scala" | "sc" => "scala",
        "sql" => "sql",
        "swift" => "swift",
        "ex" | "exs" => "elixir",
        "php" => "php",
        "svelte" => "svelte",
        "zig" => "zig",
        "graphql" | "gql" => "graphql",
        "proto" => "proto",
        "diff" | "patch" => "diff",
        "astro" => "astro",
        "cmake" => "cmake",
        "mk" | "mak" => "make",
        _ => "text",
    }
}

#[cfg(test)]
mod tests {
    use super::{
        DiskChange, EditorConfig, EditorView, MAX_EDITOR_BYTES, Position, Unreadable, disk_stamp,
        language_for_path, read_disk_change,
    };
    use gpui::{
        AppContext, Context, Entity, FocusHandle, Focusable, IntoElement, Render, TestAppContext,
        Window, WindowHandle,
    };
    use std::path::{Path, PathBuf};

    #[test]
    fn detects_languages_by_extension() {
        assert_eq!(language_for_path(Path::new("a/b/main.rs")), "rust");
        assert_eq!(language_for_path(Path::new("x.PY")), "python"); // case-insensitive
        assert_eq!(language_for_path(Path::new("comp.tsx")), "tsx");
        assert_eq!(language_for_path(Path::new("s.unknownext")), "text");
        assert_eq!(language_for_path(Path::new("Makefile")), "text"); // no extension
        assert_eq!(language_for_path(Path::new("notes.md")), "markdown");
    }

    #[test]
    fn disk_poll_reads_only_changed_text_and_reports_deletion() {
        let root = std::env::temp_dir().join(format!(
            "muxel-editor-poll-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("notes.md");
        std::fs::write(&path, "one").unwrap();
        let initial = disk_stamp(&path).unwrap();
        assert!(read_disk_change(&path, Some(initial), MAX_EDITOR_BYTES).is_none());

        std::fs::write(&path, "two lines").unwrap();
        let changed = read_disk_change(&path, Some(initial), MAX_EDITOR_BYTES).unwrap();
        let stamp = match changed {
            DiskChange::Content { stamp, content } => {
                assert_eq!(content, "two lines");
                stamp
            }
            _ => panic!("changed UTF-8 text was not read"),
        };

        std::fs::remove_file(&path).unwrap();
        assert!(matches!(
            read_disk_change(&path, Some(stamp), MAX_EDITOR_BYTES),
            Some(DiskChange::Deleted)
        ));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn disk_poll_reports_changed_non_utf8_content_as_unavailable() {
        let root = std::env::temp_dir().join(format!(
            "muxel-editor-poll-binary-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("notes.md");
        std::fs::write(&path, "text").unwrap();
        let initial = disk_stamp(&path).unwrap();
        std::fs::write(&path, [0xff, 0xfe, 0xfd]).unwrap();

        assert!(matches!(
            read_disk_change(&path, Some(initial), MAX_EDITOR_BYTES),
            Some(DiskChange::Unavailable { .. })
        ));
        let _ = std::fs::remove_dir_all(root);
    }

    /// A test window's root. The editor under test isn't drawn.
    struct Blank;

    impl Render for Blank {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            gpui::div()
        }
    }

    /// A clean editor on `notes.txt`, in a test window with nothing focused.
    /// Fields drop in order, and `cx` checks for leaked entities when it
    /// drops, so it comes last.
    struct Reload {
        editor: Entity<EditorView>,
        window: WindowHandle<Blank>,
        root: PathBuf,
        path: PathBuf,
        cx: TestAppContext,
    }

    impl Reload {
        fn new(name: &str) -> Self {
            let root = std::env::temp_dir().join(format!(
                "muxel-editor-reload-{name}-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            std::fs::create_dir_all(&root).unwrap();
            let path = root.join("notes.txt");
            std::fs::write(&path, "one\n").unwrap();
            let mut cx = TestAppContext::single();
            cx.skip_drawing();
            cx.update(gpui_component::init);
            let window = cx.add_window(|_, _| Blank);
            let open = Some(path.clone());
            let editor = window
                .update(&mut cx, |_, window, cx| {
                    cx.new(|cx| EditorView::open(open, EditorConfig::default(), window, cx))
                })
                .unwrap();
            Self {
                editor,
                window,
                root,
                path,
                cx,
            }
        }

        fn focused(&mut self) -> Option<FocusHandle> {
            self.window
                .update(&mut self.cx, |_, window, cx| window.focused(cx))
                .unwrap()
        }

        fn focus(&mut self, handle: &FocusHandle) {
            self.window
                .update(&mut self.cx, |_, window, cx| window.focus(handle, cx))
                .unwrap();
        }

        fn cursor(&self) -> Position {
            self.editor
                .read_with(&self.cx, |editor, cx| editor.cursor(cx))
        }

        fn goto(&mut self, line: u32, character: u32) {
            let editor = self.editor.clone();
            self.window
                .update(&mut self.cx, |_, window, cx| {
                    editor.update(cx, |editor, cx| {
                        editor.goto_position(line, character, window, cx)
                    })
                })
                .unwrap();
        }

        /// The disk poll finding the file rewritten as `text`, by an agent say.
        /// The poll compares modified time and length, and a quick rewrite can
        /// keep the time, so `text` is a different length from what's there.
        fn poll(&mut self, text: &str) {
            let editor = self.editor.clone();
            let stamp = editor.read_with(&self.cx, |editor, _| editor.disk_stamp());
            std::fs::write(&self.path, text).unwrap();
            let change = read_disk_change(&self.path, stamp, MAX_EDITOR_BYTES)
                .expect("the poll saw no change");
            self.window
                .update(&mut self.cx, |_, window, cx| {
                    editor.update(cx, |editor, cx| {
                        editor.apply_disk_change(change, window, cx)
                    })
                })
                .unwrap();
            assert_eq!(
                editor.read_with(&self.cx, |editor, cx| editor.text(cx)),
                text
            );
        }

        /// Reopening the file after it was rewritten as `text`.
        fn reopen(&mut self, text: &str) {
            let editor = self.editor.clone();
            std::fs::write(&self.path, text).unwrap();
            self.window
                .update(&mut self.cx, |_, window, cx| {
                    editor.update(cx, |editor, cx| editor.reload_if_clean(window, cx))
                })
                .unwrap();
            assert_eq!(
                editor.read_with(&self.cx, |editor, cx| editor.text(cx)),
                text
            );
        }
    }

    impl Drop for Reload {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn remote_content_arriving_clears_the_pending_save_guard() {
        let mut reload = Reload::new("remote-pending");
        let path = reload.path.clone();
        // A same-named local file exists at `path`; `open_remote` must ignore it
        // and block saving until SSH delivers the remote copy.
        let editor = reload
            .window
            .update(&mut reload.cx, |_, window, cx| {
                cx.new(|cx| {
                    EditorView::open_remote(Some(path), EditorConfig::default(), window, cx)
                })
            })
            .unwrap();
        editor.read_with(&reload.cx, |e, cx| {
            assert!(e.remote_pending(), "unloaded remote editor allows saving");
            assert_eq!(e.text(cx), "", "open_remote read the local file");
            assert!(e.disk_stamp().is_none());
        });
        reload
            .window
            .update(&mut reload.cx, |_, window, cx| {
                editor.update(cx, |e, cx| e.set_content("remote\n".into(), window, cx))
            })
            .unwrap();
        editor.read_with(&reload.cx, |e, cx| {
            assert!(!e.remote_pending(), "loaded content still blocks saving");
            assert!(!e.is_dirty(cx));
            assert_eq!(e.text(cx), "remote\n");
        });
    }

    #[test]
    fn a_file_that_isnt_text_says_so_until_it_is() {
        let mut reload = Reload::new("unreadable");
        let too_large = vec![b'a'; MAX_EDITOR_BYTES as usize + 1];
        let picture = b"\x89PNG\r\n\x1a\n";
        // "Chinese" in Big5: text, but not in the encoding a save writes.
        let big5 = b"\xa4\xa4\xa4\xe5\n";
        for (bytes, reason) in [
            (&picture[..], Unreadable::not_text(picture)),
            (&big5[..], Unreadable::not_text(big5)),
            (&too_large[..], Unreadable::TooLarge),
        ] {
            std::fs::write(&reload.path, bytes).unwrap();
            let path = reload.path.clone();
            let editor = reload
                .window
                .update(&mut reload.cx, |_, window, cx| {
                    cx.new(|cx| EditorView::open(Some(path), EditorConfig::default(), window, cx))
                })
                .unwrap();
            editor.read_with(&reload.cx, |e, cx| {
                assert_eq!(e.unreadable(), Some(&reason));
                assert_eq!(e.save_block(), Some(&reason), "saving would empty the file");
                assert!(!e.is_dirty(cx));
            });

            // Once the poll finds text there, it shows, and takes the focus the
            // message had.
            let message = editor.read_with(&reload.cx, |e, cx| e.focus_handle(cx));
            reload.focus(&message);
            reload.editor = editor.clone();
            reload.poll("text again\n");
            let input = editor.read_with(&reload.cx, |e, cx| e.focus_handle(cx));
            assert_ne!(message, input);
            assert_eq!(reload.focused(), Some(input));
            assert_eq!(
                editor.read_with(&reload.cx, |e, _| e.save_block().cloned()),
                None
            );
        }
    }

    /// Draws real frames. A pane without a text input needs no gpui-component
    /// `Root`, which gpui's test window can't hold on macOS.
    #[test]
    fn a_pane_without_text_draws_the_reason_or_the_picture() {
        for (name, says_why) in [("big5.md", true), ("shot.png", false)] {
            let path = std::env::temp_dir().join(format!("muxel-{}-{name}", uuid::Uuid::new_v4()));
            std::fs::write(&path, b"\xa4\xa4\xa4\xe5\n").unwrap();
            let mut cx = TestAppContext::single();
            cx.update(gpui_component::init);
            let window = cx.add_window(|window, cx| {
                EditorView::open(Some(path.clone()), EditorConfig::default(), window, cx)
            });
            let mut visual = gpui::VisualTestContext::from_window(window.into(), &cx);
            visual.run_until_parked();
            let drawn = visual.debug_bounds("unreadable-view").is_some();
            assert_eq!(drawn, says_why, "{name}");
            let _ = std::fs::remove_file(&path);
        }
    }

    /// It says that it's empty, and never ends.
    #[cfg(unix)]
    #[test]
    fn a_file_longer_than_it_says_is_read_only_up_to_the_limit() {
        let endless = Path::new("/dev/zero");
        assert_eq!(std::fs::metadata(endless).unwrap().len(), 0);
        let read = super::read_text_file(endless, MAX_EDITOR_BYTES);
        assert_eq!(read, Err(Unreadable::TooLarge));
    }

    #[test]
    fn a_file_turned_unreadable_under_its_text_blocks_saving_until_kept() {
        for text in ["one\n", ""] {
            let mut reload = Reload::new("turned-unreadable");
            if text.is_empty() {
                reload.poll(text);
            }
            let editor = reload.editor.clone();
            let stamp = editor.read_with(&reload.cx, |e, _| e.disk_stamp());
            // Windows PowerShell's `>` writes UTF-16.
            let utf16 = b"\xff\xfeh\0i\0";
            let reason = Unreadable::not_text(utf16);
            std::fs::write(&reload.path, utf16).unwrap();
            let change = read_disk_change(&reload.path, stamp, MAX_EDITOR_BYTES).unwrap();
            reload
                .window
                .update(&mut reload.cx, |_, window, cx| {
                    editor.update(cx, |e, cx| {
                        e.apply_disk_change(change, window, cx);
                        assert_eq!(e.text(cx), text, "the text it had is gone");
                        assert_eq!(e.save_block(), Some(&reason));
                        e.keep_mine(cx);
                        let blocked = text.is_empty().then_some(&reason);
                        assert_eq!(e.save_block(), blocked, "after Keep open, over {text:?}");
                    })
                })
                .unwrap();
        }
    }

    #[test]
    fn a_reload_from_disk_leaves_focus_with_the_pane_that_has_it() {
        let mut reload = Reload::new("elsewhere");
        // Another pane has focus: the terminal of the agent rewriting the file, say.
        let elsewhere = reload.cx.update(|cx| cx.focus_handle());
        reload.focus(&elsewhere);
        reload.poll("two lines\n");
        assert_eq!(
            reload.focused(),
            Some(elsewhere.clone()),
            "the poll's reload took focus"
        );
        reload.reopen("three lines now\n");
        assert_eq!(
            reload.focused(),
            Some(elsewhere),
            "reopening the file took focus"
        );
    }

    #[test]
    fn a_reload_from_disk_with_nothing_focused_focuses_nothing() {
        let mut reload = Reload::new("unfocused");
        assert_eq!(reload.focused(), None);
        reload.poll("two lines\n");
        assert_eq!(reload.focused(), None, "the poll's reload took focus");
    }

    #[test]
    fn a_reload_from_disk_keeps_the_cursor_on_its_line() {
        let mut reload = Reload::new("cursor");
        reload.poll("one\nsecond line\n");
        reload.goto(1, 5);
        // The line above the cursor grows.
        reload.poll("one more\nsecond line\n");
        assert_eq!(reload.cursor(), Position::new(1, 5));
        // The cursor's own line shrinks past it, leaving it at the line's end.
        reload.poll("one more\nsec\n");
        assert_eq!(reload.cursor(), Position::new(1, 3));
    }

    // On macOS, gpui-component's Root installs native accessibility hooks;
    // GPUI test windows have no native window handle for that constructor.
    #[cfg(not(target_os = "macos"))]
    #[test]
    fn a_drawn_editor_keeps_its_scroll_and_cursor_after_disk_reload() {
        let mut cx = TestAppContext::single();
        cx.update(gpui_component::init);
        let original = (0..200).map(|i| format!("line {i}\n")).collect::<String>();
        let mut editor = None;
        let window = cx.add_window(|window, cx| {
            let view = cx.new(|cx| {
                EditorView::build(
                    None,
                    original.clone(),
                    "text".into(),
                    Some(Position::new(2, 3)),
                    false,
                    EditorConfig::default(),
                    window,
                    cx,
                )
            });
            editor = Some(view.clone());
            gpui_component::Root::new(view, window, cx)
        });
        let editor = editor.unwrap();
        let mut visual = gpui::VisualTestContext::from_window(window.into(), &cx);
        visual.run_until_parked();
        // Scroll away from the cursor, as when reading further down the file.
        visual.update(|_, cx| {
            editor.update(cx, |editor, cx| {
                editor.input.update(cx, |input, cx| {
                    input.set_scroll_offset(gpui::point(gpui::px(0.), gpui::px(-500.)), cx)
                })
            })
        });
        visual.run_until_parked();
        let before = visual.update(|_, cx| {
            let editor = editor.read(cx);
            (editor.input.read(cx).scroll_offset(), editor.cursor(cx))
        });
        assert!(
            before.0.y < gpui::px(0.),
            "the drawn editor must be scrolled"
        );
        assert_eq!(before.1, Position::new(2, 3));

        visual.update(|window, cx| {
            editor.update(cx, |editor, cx| {
                editor.replace_disk_content(format!("{original}extra\n"), window, cx)
            })
        });
        visual.run_until_parked();
        let after = visual.update(|_, cx| {
            let editor = editor.read(cx);
            (editor.input.read(cx).scroll_offset(), editor.cursor(cx))
        });
        assert_eq!(after, before, "disk reload moved the viewport or cursor");
    }
}

#[cfg(test)]
mod ime_tests {
    use super::{EditorConfig, EditorView, ExternalChange, MAX_EDITOR_BYTES, read_disk_change};
    use gpui::{Context, EntityInputHandler, TestAppContext, Window, WindowHandle};
    use std::ops::Range;
    use std::path::PathBuf;

    struct ImeReload {
        window: WindowHandle<EditorView>,
        path: PathBuf,
        cx: TestAppContext,
    }

    impl ImeReload {
        fn new(name: &str) -> Self {
            let root = std::env::temp_dir().join(format!(
                "muxel-editor-ime-{name}-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            std::fs::create_dir_all(&root).unwrap();
            let path = root.join("notes.txt");
            std::fs::write(&path, "one\n").unwrap();
            let mut cx = TestAppContext::single();
            cx.skip_drawing();
            cx.update(gpui_component::init);
            let window = cx.add_window(|window, cx| {
                EditorView::open(Some(path.clone()), EditorConfig::default(), window, cx)
            });
            Self { window, path, cx }
        }

        fn update<R>(
            &mut self,
            run: impl FnOnce(&mut EditorView, &mut Window, &mut Context<EditorView>) -> R,
        ) -> R {
            self.window.update(&mut self.cx, run).unwrap()
        }

        fn compose(&mut self, text: &str) {
            self.update(|editor, window, cx| {
                editor.input.update(cx, |input, cx| {
                    input.replace_and_mark_text_in_range(None, text, None, window, cx)
                })
            });
        }

        fn cancel_by_replacing_marked_text(&mut self, explicit_range: bool) {
            self.update(|editor, window, cx| {
                editor.input.update(cx, |input, cx| {
                    let range = if explicit_range {
                        input.marked_text_range(window, cx)
                    } else {
                        None
                    };
                    input.replace_text_in_range(range, "", window, cx);
                })
            });
        }

        fn text(&mut self) -> String {
            self.update(|editor, _, cx| editor.text(cx))
        }

        fn marked_range(&mut self) -> Option<Range<usize>> {
            self.update(|editor, window, cx| {
                editor
                    .input
                    .update(cx, |input, cx| input.marked_text_range(window, cx))
            })
        }

        fn poll(&mut self) {
            let stamp = self.update(|editor, _, _| editor.disk_stamp());
            if let Some(change) = read_disk_change(&self.path, stamp, MAX_EDITOR_BYTES) {
                self.update(|editor, window, cx| editor.apply_disk_change(change, window, cx));
            }
        }
    }

    impl Drop for ImeReload {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(self.path.parent().unwrap());
        }
    }

    #[test]
    fn automatic_reload_preserves_ime_text_until_composition_is_cancelled() {
        for reopen in [false, true] {
            let mut reload = ImeReload::new(if reopen { "reopen" } else { "poll" });
            reload.compose("あ");
            assert_eq!(reload.text(), "あone\n");
            assert_eq!(reload.marked_range(), Some(0..1));
            // Preedit still emits no Change event; the dirty query also checks text.
            assert!(!reload.update(|editor, _, _| editor.dirty));
            std::fs::write(&reload.path, "remote replacement\n").unwrap();
            if reopen {
                reload.update(|editor, window, cx| editor.reload_if_clean(window, cx));
            } else {
                reload.poll();
                reload.poll();
            }
            assert_eq!(
                reload.text(),
                "あone\n",
                "automatic reload discarded preedit"
            );
            assert_eq!(reload.marked_range(), Some(0..1));

            // Cancellation restores the clean buffer; the next ordinary poll
            // must still see the disk change, without another write to the file.
            reload.compose("");
            assert_eq!(reload.marked_range(), None);
            reload.poll();
            assert_eq!(reload.text(), "remote replacement\n");
        }
    }

    #[test]
    fn committed_ime_text_keeps_local_edits_and_offers_the_disk_version() {
        for unmark in [false, true] {
            let mut reload = ImeReload::new(if unmark { "unmark" } else { "commit" });
            reload.compose("あ");
            std::fs::write(&reload.path, "remote replacement\n").unwrap();
            reload.poll();
            assert_eq!(reload.text(), "あone\n", "disk poll discarded preedit");
            reload.update(|editor, window, cx| {
                editor.input.update(cx, |input, cx| {
                    if unmark {
                        input.unmark_text(window, cx);
                    } else {
                        input.replace_text_in_range(None, "あ", window, cx);
                    }
                })
            });
            reload.poll();
            assert_eq!(reload.marked_range(), None);
            assert_eq!(reload.text(), "あone\n");
            assert!(reload.update(|editor, _, cx| editor.is_dirty(cx)));
            assert!(reload.update(|editor, _, _| matches!(
                editor.external_change(),
                Some(ExternalChange::Modified(content)) if content == "remote replacement\n"
            )));

            // Saving accepts the composed text as the new clean version.
            let saved_text = reload.text();
            std::fs::write(&reload.path, &saved_text).unwrap();
            reload.update(|editor, _, cx| editor.mark_saved(&saved_text, cx));
            std::fs::write(&reload.path, "later disk version\n").unwrap();
            reload.poll();
            assert_eq!(reload.text(), "later disk version\n");
        }
    }

    #[test]
    fn text_typed_while_a_save_uploads_stays_unsaved() {
        let mut reload = ImeReload::new("typed-while-saving");
        let kind = |reload: &mut ImeReload, text: &str| {
            reload.update(|editor, window, cx| {
                editor.input.update(cx, |input, cx| {
                    input.replace_text_in_range(None, text, window, cx)
                })
            });
            reload.text()
        };
        let sent = kind(&mut reload, "sent ");
        kind(&mut reload, "and more ");
        assert!(reload.update(|editor, _, cx| {
            editor.mark_saved(&sent, cx);
            editor.is_dirty(cx)
        }));
        let sent = reload.text();
        assert!(!reload.update(|editor, _, cx| {
            editor.mark_saved(&sent, cx);
            editor.is_dirty(cx)
        }));
    }

    #[test]
    fn explicit_reload_discards_ime_composition_with_other_local_edits() {
        for same_text in [false, true] {
            let mut reload = ImeReload::new(if same_text {
                "explicit-equal"
            } else {
                "explicit"
            });
            reload.update(|editor, window, cx| {
                editor.input.update(cx, |input, cx| {
                    input.replace_text_in_range(None, "local ", window, cx)
                })
            });
            let disk_text = if same_text {
                "local あone\n"
            } else {
                "remote replacement\n"
            };
            std::fs::write(&reload.path, disk_text).unwrap();
            reload.poll();
            reload.compose("あ");
            assert!(reload.marked_range().is_some());
            reload.update(|editor, window, cx| editor.reload_external_change(window, cx));
            assert_eq!(reload.text(), disk_text);
            assert_eq!(reload.marked_range(), None);
            assert!(!reload.update(|editor, _, cx| editor.is_dirty(cx)));
            assert!(reload.update(|editor, _, _| editor.external_change().is_none()));

            std::fs::write(&reload.path, "next disk version\n").unwrap();
            reload.poll();
            assert_eq!(reload.text(), "next disk version\n");
        }
    }

    fn assert_cancel_retries_pending_reload(explicit_range: bool) {
        let mut reload = ImeReload::new(if explicit_range {
            "cancel-explicit-range"
        } else {
            "cancel-implicit-range"
        });
        reload.compose("あ");
        std::fs::write(&reload.path, "remote replacement\n").unwrap();
        reload.poll();
        assert_eq!(reload.text(), "あone\n");
        reload.cancel_by_replacing_marked_text(explicit_range);
        assert_eq!(reload.text(), "one\n");
        assert_eq!(reload.marked_range(), None);
        reload.poll();
        assert_eq!(
            reload.text(),
            "remote replacement\n",
            "cancelling unchanged text blocked the pending disk reload"
        );
        assert!(!reload.update(|editor, _, cx| editor.is_dirty(cx)));
        assert!(reload.update(|editor, _, _| editor.external_change().is_none()));
    }

    #[test]
    fn cancellation_with_implicit_range_retries_pending_reload() {
        // Windows' empty-composition callback replaces the implicit marked range.
        assert_cancel_retries_pending_reload(false);
    }

    #[test]
    fn cancellation_with_explicit_range_retries_pending_reload() {
        // Wayland's delete-preedit callback supplies the marked range explicitly.
        assert_cancel_retries_pending_reload(true);
    }

    #[test]
    fn cancellation_callbacks_preserve_existing_dirty_state() {
        for explicit_range in [false, true] {
            let mut reload = ImeReload::new(if explicit_range {
                "dirty-cancel-explicit"
            } else {
                "dirty-cancel-implicit"
            });
            // An already-dirty editor stays dirty even if earlier edits were
            // returned to their original text, matching ordinary edit behavior.
            reload.update(|editor, window, cx| {
                editor.input.update(cx, |input, cx| {
                    input.replace_text_in_range(None, "local ", window, cx)
                })
            });
            reload.update(|editor, window, cx| {
                editor.input.update(cx, |input, cx| {
                    input.replace_text_in_range(Some(0..6), "", window, cx)
                })
            });
            assert_eq!(reload.text(), "one\n");
            assert!(reload.update(|editor, _, cx| editor.is_dirty(cx)));
            reload.compose("あ");
            std::fs::write(&reload.path, "remote replacement\n").unwrap();
            reload.poll();
            reload.cancel_by_replacing_marked_text(explicit_range);
            reload.poll();
            assert_eq!(reload.text(), "one\n");
            assert!(reload.update(|editor, _, cx| editor.is_dirty(cx)));
            assert!(reload.update(|editor, _, _| matches!(
                editor.external_change(),
                Some(ExternalChange::Modified(content)) if content == "remote replacement\n"
            )));
        }
    }
}
