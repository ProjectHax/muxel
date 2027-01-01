//! The built-in browser pane.
//!
//! macOS/Windows: an embedded system webview (WKWebView / WebView2) hosted as a
//! native child of the gpui window via `gpui-webview`, with a small address-bar
//! toolbar rendered above it. **The native webview always draws on top of gpui
//! content inside its bounds** — the app is responsible for calling
//! [`BrowserView::set_native_visible`] so it hides whenever an overlay/modal
//! covers it or its tab isn't the active one (see `MuxelApp::sync_browser_visibility`).
//!
//! Linux: gpui can't host a WebKitGTK child (no GTK loop; XEmbed is X11-only),
//! so there is no embedded pane — links open in a separate muxel-managed
//! WebKitGTK window instead (`browser_helper.rs`). The `BrowserView` here is a
//! placeholder shown only if a workspace synced from another OS contains
//! browser panes.

use crate::i18n::t;
use gpui::*;
use gpui_component::{ActiveTheme as _, v_flex};

#[cfg(any(test, target_os = "linux"))]
pub(crate) enum LinuxBrowserRequest<'a> {
    Preset(&'a str),
    Restored(&'a str),
    Link(&'a str),
    BackgroundLink(&'a str),
}

#[cfg(any(test, target_os = "linux"))]
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum LinuxBrowserDispatch {
    Helper,
    SystemBrowser,
    Refused,
}

/// The system browser cannot promise to leave a background request in the background.
#[cfg(any(test, target_os = "linux"))]
pub(crate) fn dispatch_linux_browser(
    request: LinuxBrowserRequest<'_>,
    isolated: bool,
    spawn: impl FnOnce(&str) -> bool,
    open_system: impl FnOnce(&str),
) -> LinuxBrowserDispatch {
    let url = match request {
        LinuxBrowserRequest::Preset(url) => {
            let url = muxel_core::normalize_url(url);
            std::borrow::Cow::Owned(if url.is_empty() {
                "https://duckduckgo.com".into()
            } else {
                url
            })
        }
        LinuxBrowserRequest::Restored(url)
        | LinuxBrowserRequest::Link(url)
        | LinuxBrowserRequest::BackgroundLink(url) => std::borrow::Cow::Borrowed(url),
    };
    if spawn(&url) {
        LinuxBrowserDispatch::Helper
    } else if isolated || matches!(request, LinuxBrowserRequest::BackgroundLink(_)) {
        LinuxBrowserDispatch::Refused
    } else {
        open_system(&url);
        LinuxBrowserDispatch::SystemBrowser
    }
}

/// Spawn the separate Linux browser window (`muxel --browser <url>`), returning
/// whether the helper was launched.
#[cfg(target_os = "linux")]
fn spawn_browser_window(url: &str, background: bool) -> bool {
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let mut helper = muxel_core::child_env::command(exe);
    helper.arg("--browser").arg(url);
    if background {
        helper.arg("--background");
    }
    helper.spawn().is_ok()
}

#[cfg(target_os = "linux")]
pub(crate) fn launch_linux_browser(
    request: LinuxBrowserRequest<'_>,
    cx: &mut App,
) -> LinuxBrowserDispatch {
    let background = matches!(request, LinuxBrowserRequest::BackgroundLink(_));
    dispatch_linux_browser(
        request,
        crate::user_data_dir::is_isolated(),
        |url| spawn_browser_window(url, background),
        |url| cx.open_url(url),
    )
}

/// A short label for a browser tab: the URL's host (falls back to the URL).
pub(crate) fn tab_label(url: &str) -> String {
    let url_without_fragment = url.split('#').next().unwrap_or(url);
    if let Some(name) = muxel_terminal::path_from_file_uri(url_without_fragment)
        .and_then(|path| {
            path.file_name()
                .map(|name| name.to_string_lossy().into_owned())
        })
        .filter(|name| !name.is_empty())
    {
        return name;
    }

    let trimmed = url
        .trim_start_matches("https://")
        .trim_start_matches("http://");
    let host = trimmed.split(['/', '?']).next().unwrap_or(trimmed);
    if host.is_empty() {
        t("Browser").to_string()
    } else {
        host.to_string()
    }
}

/// The queues a page's new-window requests arrive on: those of the pages it
/// replaced in moves between windows, then its own. Each queue's sender lives
/// with the native handler that fills it.
pub type NewWindowQueues = Vec<std::sync::mpsc::Receiver<String>>;

#[cfg(any(test, target_os = "macos", target_os = "windows"))]
fn should_publish_url(changed: bool, navigation_committed: bool) -> bool {
    changed || navigation_committed
}

#[cfg(any(test, target_os = "windows"))]
fn should_sample_native_visibility(
    visibility_changed: bool,
    reason: crate::ui_profile::BrowserVisibilityReason,
) -> bool {
    visibility_changed
        || matches!(
            reason,
            crate::ui_profile::BrowserVisibilityReason::Project
                | crate::ui_profile::BrowserVisibilityReason::Overlay
        )
}

#[cfg(test)]
mod tests {
    use super::{is_local_pdf_url, should_publish_url, should_sample_native_visibility, tab_label};

    /// A Linux placeholder hands a local PDF to the system viewer, and only that.
    #[test]
    fn only_a_local_pdf_url_goes_to_the_pdf_viewer() {
        assert!(is_local_pdf_url("file:///home/me/copies/1/Report.PDF"));
        assert!(!is_local_pdf_url(
            "file:///home/me/copies/1/report.pdf.html"
        ));
        assert!(!is_local_pdf_url("https://example.com/report.pdf"));
    }

    #[test]
    fn linux_browser_preset_failure_refuses_isolated_and_preserves_normal_fallback() {
        use super::{LinuxBrowserDispatch, LinuxBrowserRequest, dispatch_linux_browser};
        for isolated in [true, false] {
            let mut opened = Vec::new();
            let result = dispatch_linux_browser(
                LinuxBrowserRequest::Preset("example.test"),
                isolated,
                |url| {
                    assert_eq!(url, "https://example.test");
                    false
                },
                |url| opened.push(url.to_string()),
            );
            assert_eq!(
                result,
                if isolated {
                    LinuxBrowserDispatch::Refused
                } else {
                    LinuxBrowserDispatch::SystemBrowser
                }
            );
            assert_eq!(
                opened,
                if isolated {
                    vec![]
                } else {
                    vec!["https://example.test"]
                }
            );
        }
    }

    #[test]
    fn linux_restored_browser_failure_refuses_isolated_and_preserves_normal_fallback() {
        use super::{LinuxBrowserDispatch, LinuxBrowserRequest, dispatch_linux_browser};
        let restored = "https://example.test/path?restored=1#fragment";
        for isolated in [true, false] {
            let mut opened = Vec::new();
            let result = dispatch_linux_browser(
                LinuxBrowserRequest::Restored(restored),
                isolated,
                |url| {
                    assert_eq!(url, restored);
                    false
                },
                |url| opened.push(url.to_string()),
            );
            assert_eq!(
                result,
                if isolated {
                    LinuxBrowserDispatch::Refused
                } else {
                    LinuxBrowserDispatch::SystemBrowser
                }
            );
            assert_eq!(opened, if isolated { vec![] } else { vec![restored] });
        }
    }

    #[test]
    fn a_background_page_never_falls_back_to_the_system_browser() {
        use super::{LinuxBrowserDispatch, LinuxBrowserRequest, dispatch_linux_browser};
        for isolated in [false, true] {
            assert_eq!(
                dispatch_linux_browser(
                    LinuxBrowserRequest::BackgroundLink("https://example.test"),
                    isolated,
                    |_| false,
                    |_| panic!("a system browser could take the keyboard"),
                ),
                LinuxBrowserDispatch::Refused
            );
        }
    }

    #[test]
    fn linux_browser_success_and_link_failure_use_the_same_dispatch_policy() {
        use super::{LinuxBrowserDispatch, LinuxBrowserRequest, dispatch_linux_browser};
        for request in [
            LinuxBrowserRequest::Preset(""),
            LinuxBrowserRequest::Restored("about:blank"),
            LinuxBrowserRequest::Link("https://example.test"),
            LinuxBrowserRequest::BackgroundLink("https://example.test"),
        ] {
            assert_eq!(
                dispatch_linux_browser(request, true, |_| true, |_| panic!("helper succeeded")),
                LinuxBrowserDispatch::Helper
            );
        }
        assert_eq!(
            dispatch_linux_browser(
                LinuxBrowserRequest::Link("https://example.test"),
                true,
                |_| false,
                |_| panic!("isolated link must refuse")
            ),
            LinuxBrowserDispatch::Refused
        );
    }

    #[test]
    fn local_file_tab_uses_decoded_filename() {
        assert_eq!(
            tab_label("file:///D:/business/report%202026.html#L12"),
            "report 2026.html"
        );
    }

    #[test]
    fn a_committed_requested_navigation_refreshes_workspace_metadata() {
        assert!(should_publish_url(false, true));
        assert!(should_publish_url(true, false));
        assert!(!should_publish_url(false, false));
    }

    #[test]
    fn project_and_overlay_boundaries_probe_even_without_a_native_transition() {
        use crate::ui_profile::BrowserVisibilityReason::{Overlay, Pane, Project};

        assert!(should_sample_native_visibility(false, Project));
        assert!(should_sample_native_visibility(false, Overlay));
        assert!(!should_sample_native_visibility(false, Pane));
        assert!(should_sample_native_visibility(true, Pane));
    }
}

// ---------------------------------------------------------------------------
// macOS / Windows: the real embedded webview pane.
// ---------------------------------------------------------------------------
#[cfg(any(target_os = "macos", target_os = "windows"))]
mod imp {
    use super::*;
    use gpui_component::button::{Button, ButtonVariants as _};
    use gpui_component::input::{Input, InputEvent, InputState, MoveToEnd, SelectToStart};
    use gpui_component::{Icon, IconName, Sizable as _, h_flex};
    #[cfg(target_os = "windows")]
    use webview2_com::FocusChangedEventHandler;
    #[cfg(target_os = "windows")]
    use wry::WebViewExtWindows as _;
    use wry::raw_window_handle::{HasWindowHandle, RawWindowHandle};

    /// A project's window can change while WebView2 pumps messages. Take
    /// the latest host from the view itself. Another window just reading
    /// the pane during a draw doesn't make it the page's parent.
    async fn build_for_host<T: 'static, Page>(
        pane: &WeakEntity<T>,
        hosts: async_channel::Receiver<AnyWindowHandle>,
        cx: &mut AsyncWindowContext,
        mut build: impl AsyncFnMut(Option<&ParentWindow>) -> Page,
        mut attach: impl FnMut(&mut T, Page, &mut Window, &mut Context<T>),
    ) {
        while let Ok(host) = hosts.recv().await {
            if pane.upgrade().is_none() {
                return;
            }
            let Ok(parent) = host.update(cx, |_, window, _| {
                // GPUI test windows don't have a native handle.
                if cfg!(test) {
                    None
                } else {
                    HasWindowHandle::window_handle(&*window)
                        .ok()
                        .map(|h| ParentWindow(h.as_raw()))
                }
            }) else {
                // The window closed. If the pane survived, its next draw
                // in another window supplies the new host.
                continue;
            };
            // Hold neither the pane nor an App borrow across the pump.
            let page = build(parent.as_ref()).await;
            if !hosts.is_empty() {
                continue;
            }
            let Some(pane) = pane.upgrade() else { return };
            if host
                .update(cx, |_, window, cx| {
                    pane.update(cx, |pane, cx| attach(pane, page, window, cx));
                })
                .is_ok()
            {
                return;
            }
        }
    }

    // gpui-webview calls focus_parent / release_keyboard even when dropping a background page.
    // Restore only if that parent took focus and the old target is still visible.
    #[cfg(target_os = "windows")]
    fn preserve_native_focus(webview: &wry::WebView, cx: &mut App) {
        use windows_webview::Win32::Foundation::HWND;
        use windows_webview::Win32::UI::Input::KeyboardAndMouse::{GetFocus, SetFocus};
        use windows_webview::Win32::UI::WindowsAndMessaging::{
            GetParent, IsChild, IsWindowVisible,
        };

        // Windows shares one input queue across our windows. GPUI drops all
        // released wrappers before deferred effects run. Only the first one
        // sees the original keyboard target, even when that target is null.
        struct ReleaseBatch {
            focus: HWND,
            parents: Vec<HWND>,
        }
        impl Global for ReleaseBatch {}

        if !cx.has_global::<ReleaseBatch>() {
            cx.set_global(ReleaseBatch {
                // SAFETY: read the input queue on its UI thread.
                focus: unsafe { GetFocus() },
                parents: Vec::new(),
            });
            cx.defer(|cx| {
                let batch = cx.remove_global::<ReleaseBatch>();
                // SAFETY: still on the UI thread. Restore a surviving target
                // only if one of the wrappers' parents took the keyboard.
                unsafe {
                    let current = GetFocus();
                    if batch.focus != HWND::default()
                        && current != batch.focus
                        && batch.parents.contains(&current)
                        && IsWindowVisible(batch.focus).as_bool()
                    {
                        let _ = SetFocus(Some(batch.focus));
                    }
                }
            });
        }

        let batch = cx.global_mut::<ReleaseBatch>();
        if batch.focus == HWND::default() {
            return;
        }
        // SAFETY: the controller and its container are live until this
        // release callback returns. Never restore focus into a closing page.
        unsafe {
            let mut child = HWND::default();
            if webview.controller().ParentWindow(&mut child).is_err() {
                return;
            }
            if batch.focus == child || IsChild(child, batch.focus).as_bool() {
                batch.focus = HWND::default();
            } else if let Ok(parent) = GetParent(child) {
                batch.parents.push(parent);
            }
        }
    }

    #[cfg(target_os = "macos")]
    fn preserve_native_focus(webview: &wry::WebView, cx: &mut App) {
        use objc2::rc::Retained;
        use wry::WebViewExtMacOS as _;

        let page = webview.webview();
        let Some(window) = page.window() else { return };
        // SAFETY: the child is still attached to this window. Retain its
        // superview, the view that wry will make first responder on hide.
        let Some(parent) = (unsafe { page.superview() }) else {
            return;
        };
        let Some(focus) = window.firstResponder().and_then(|r| r.downcast().ok()) else {
            return;
        };
        if Retained::as_ptr(&parent) == Retained::as_ptr(&focus) || focus.isDescendantOf(&page) {
            return;
        }
        cx.defer(move |_| {
            if window
                .firstResponder()
                .is_some_and(|r| Retained::as_ptr(&r).cast() == Retained::as_ptr(&parent))
                && focus.isDescendantOf(&parent)
                && !focus.isHiddenOrHasHiddenAncestor()
            {
                window.makeFirstResponder(Some(&focus));
            }
        });
    }
    /// The gpui window's native handle, detached from the `&Window` it came from.
    ///
    /// The webview is built from a spawned task (see [`BrowserView::new`]), where
    /// no `&Window` is in scope, so wry is handed this instead.
    struct ParentWindow(RawWindowHandle);

    impl HasWindowHandle for ParentWindow {
        fn window_handle(
            &self,
        ) -> Result<wry::raw_window_handle::WindowHandle<'_>, wry::raw_window_handle::HandleError>
        {
            // SAFETY: the task obtains this handle from the live host immediately
            // before wry reads it, on the UI thread without yielding.
            Ok(unsafe { wry::raw_window_handle::WindowHandle::borrow_raw(self.0) })
        }
    }

    #[cfg(target_os = "macos")]
    fn committed_url(webview: &wry::WebView) -> Option<String> {
        use wry::WebViewExtMacOS as _;
        let url = unsafe { webview.webview().URL() }?;
        url.absoluteString()?;
        webview.url().ok()
    }

    #[cfg(target_os = "windows")]
    fn committed_url(webview: &wry::WebView) -> Option<String> {
        webview.url().ok()
    }

    /// IPC message the page posts when it is clicked. Namespaced so it can't
    /// collide with a site that uses `window.ipc` for its own purposes.
    #[cfg(target_os = "macos")]
    const CLICK_MSG: &str = "muxel:page-click";

    /// Injected into every page (and every frame) before its own scripts run.
    ///
    /// The native webview is a real child window stacked ABOVE gpui, so a click
    /// inside it is consumed by the OS and gpui never dispatches a mouse event for
    /// it — which is why the pane's `on_mouse_down` handler (app.rs) can't see it,
    /// and why the clicked pane never became the active one. The page itself is the
    /// only thing that *can* see the click, so it tells us. Capture phase, so a
    /// page that stops propagation on its own handlers can't hide the click.
    #[cfg(target_os = "macos")]
    const PAGE_CLICK_SCRIPT: &str = r#"
        (function () {
          window.addEventListener('mousedown', function (event) {
            if (event.button === 0 &&
                (window.location.protocol === 'http:' ||
                 window.location.protocol === 'https:')) {
              try { window.ipc.postMessage('muxel:page-click'); } catch (e) {}
            }
          }, true);
        })();
    "#;

    const COPY_SCRIPT: &str = r#"
        (function () {
          // WebView2 hosted as a child window does not always run its built-in
          // copy accelerator. The native context-menu command still works, so
          // invoke that same document copy operation from the standard keys.
          window.addEventListener('keydown', function (event) {
            const key = String(event.key || '').toLowerCase();
            const copy = !event.altKey && !event.shiftKey && (
              ((event.ctrlKey || event.metaKey) && key === 'c') ||
              (event.ctrlKey && (key === 'insert' || event.code === 'Insert'))
            );
            if (copy) {
              try {
                if (document.execCommand('copy')) {
                  event.preventDefault();
                  event.stopPropagation();
                }
              } catch (e) {}
            }
          }, true);
        })();
    "#;

    /// Even wry's child builder pumps Win32 messages for every initialization
    /// script. Yield to gpui until the copy keys are ready for the first page.
    #[cfg(target_os = "windows")]
    async fn register_copy_script(view: wry::WebView) -> anyhow::Result<wry::WebView> {
        use webview2_com::AddScriptToExecuteOnDocumentCreatedCompletedHandler as Registered;
        use windows_webview::core::{Error, HRESULT, HSTRING};

        let (send, ready) = async_channel::bounded(1);
        let registered = Registered::create(Box::new(move |status, _| {
            // Keep any unwind inside the COM boundary. A closed pane needs no reply.
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _ = send.try_send(status);
            }))
            .map_err(|_| Error::from_hresult(HRESULT(0x80004005_u32 as i32)))
        }));
        // SAFETY: the view stays on the creating apartment. WebView2 retains
        // the callback until it completes or drops the request.
        unsafe {
            view.webview()
                .AddScriptToExecuteOnDocumentCreated(&HSTRING::from(COPY_SCRIPT), &registered)?;
        }
        // If WebView2 abandons the request, let the receiver see it close.
        drop(registered);
        ready.recv().await??;
        Ok(view)
    }

    pub struct BrowserView {
        instance_id: uuid::Uuid,
        #[cfg(target_os = "windows")]
        project_id: uuid::Uuid,
        focus_handle: FocusHandle,
        webview: Option<Entity<gpui_webview::WebView>>,
        /// Until the page attaches, only its most recent host matters.
        pending_host: async_channel::Sender<AnyWindowHandle>,
        /// Set once the deferred build finished *and* failed, so `render` can
        /// tell "still starting" apart from "gave up".
        webview_failed: bool,
        /// Enter in the address bar while the native page was still starting.
        focus_when_ready: bool,
        address: Entity<InputState>,
        /// The window `address` was made for. gpui-component stops a box's blink
        /// when that window takes focus from it, and in no other.
        address_window: gpui::WindowId,
        /// The bars this page had in other windows that are still open. Something there
        /// can give the keyboard back to one, so it's used again if the page returns.
        other_addresses: Vec<(gpui::WindowId, Entity<InputState>)>,
        /// The page moved, nobody was typing in the bar, and no draw has shown it yet.
        address_stale: bool,
        /// What the bar holds if nobody has typed there since: the page's address as it was
        /// last put in, or what was sent with Enter.
        address_settled: String,
        /// The window went to the back while the user was in the bar, which stays as
        /// it was for when the window returns, unless by a click into the bar.
        address_kept: bool,
        url: String,
        /// Previous URL while a requested navigation has not committed yet.
        /// WebView2 reports the old page during that gap; do not sync it back.
        pending_navigation_from: Option<String>,
        /// Stands in for the webview's committed URL, which a test has no
        /// webview to report.
        #[cfg(test)]
        committed_for_test: Option<String>,
        /// How often the page was reloaded. A link delivered twice reloads the
        /// page its first delivery opened, which a test has no webview to see.
        #[cfg(all(test, windows))]
        reloads_for_test: usize,
        /// The window supplied to the native child builder in a real run.
        #[cfg(all(test, windows))]
        host_window_for_test: gpui::WindowId,
        /// A test can give the page its own GPUI focus target, as on macOS.
        #[cfg(all(test, windows))]
        page_focus_for_test: Option<FocusHandle>,
        #[cfg(all(test, windows))]
        pub(crate) native_focus_calls: std::cell::Cell<usize>,
        /// What the app last asked of the native child (dedupes plaform calls).
        native_visible: bool,
        #[cfg(target_os = "windows")]
        profile_project_active: bool,
        #[cfg(target_os = "windows")]
        profile_pane_active: bool,
        #[cfg(target_os = "windows")]
        profile_overlay: bool,
        #[cfg(target_os = "windows")]
        last_profile_bounds: Option<Bounds<Pixels>>,
        /// Native page-focus events. WebView2 reports these from its controller;
        /// macOS uses guarded page IPC until WKWebView exposes the same seam.
        focus_events: std::sync::mpsc::Receiver<bool>,
        /// URLs requested through target=_blank, window.open, Ctrl+click, or
        /// middle-click. The app turns these into normal Muxel browser tabs.
        /// The last queue is this page's own. Any before it belonged to a page
        /// this one replaced in a move between windows: wry hands a request over
        /// from a thread of its own, so one still on its way at the move lands in
        /// the old page's queue after it.
        new_window_events: crate::browser::NewWindowQueues,
        /// The native handlers' ends of those two queues, which a test has no
        /// webview to fill.
        #[cfg(all(test, windows))]
        native_for_test: (
            std::sync::mpsc::Sender<bool>,
            std::sync::mpsc::Sender<String>,
        ),
    }

    impl BrowserView {
        /// An address bar for `window`, showing the start of `url`.
        fn address_bar(
            url: String,
            window: &mut Window,
            cx: &mut Context<Self>,
        ) -> Entity<InputState> {
            let address = cx.new(|cx| InputState::new(window, cx).default_value(url));
            cx.subscribe_in(
                &address,
                window,
                |this: &mut Self, input, event: &InputEvent, window, cx| match event {
                    InputEvent::Focus => {
                        // A click can beat the first draw after the page moves.
                        let stale = std::mem::take(&mut this.address_stale);
                        // The window is back in front, and the user was in the bar.
                        if std::mem::take(&mut this.address_kept) && !stale {
                            return;
                        }
                        if stale {
                            this.address_settled = this.url.clone();
                            input.update(cx, |s, cx| s.set_value(this.url.clone(), window, cx));
                        }
                        let handle = input.read(cx).focus_handle(cx);
                        // Select end-to-start so the whole URL is selected while
                        // the scheme and host remain at the visible edge.
                        handle.dispatch_action(&MoveToEnd, window, cx);
                        handle.dispatch_action(&SelectToStart, window, cx);
                        // The next paint would still scroll to the end.
                        Self::scroll_to_start(input, cx);
                    }
                    InputEvent::PressEnter { .. } => {
                        let typed = input.read(cx).value().trim().to_string();
                        if !typed.is_empty() {
                            this.address_settled = input.read(cx).value().to_string();
                            this.navigate(&muxel_core::normalize_url(&typed), cx);
                            this.focus_when_ready = this.webview.is_none();
                            this.focus_page(window, cx);
                        }
                    }
                    InputEvent::Blur => {
                        // An unfocused address bar should show its scheme/host,
                        // not remain scrolled to the tail where editing ended.
                        // Scroll it and leave the caret alone: gpui-component
                        // starts a blink on any caret move, and in a bar that has
                        // lost focus nothing stops it.
                        let handle = input.read(cx).focus_handle(cx);
                        this.address_kept = !window.is_window_active() && handle.is_focused(window);
                        if !this.address_kept {
                            Self::scroll_to_start(input, cx);
                        }
                    }
                    _ => {}
                },
            )
            .detach();
            address
        }

        fn scroll_to_start(bar: &Entity<InputState>, cx: &mut App) {
            bar.update(cx, |s, cx| {
                s.set_scroll_offset(point(px(0.), px(0.)), cx);
            });
        }

        /// Bring the bar up to date for `window`, which is drawing the page. A project
        /// can change windows, and its pages load on while no window shows it.
        fn update_address(&mut self, window: &mut Window, cx: &mut Context<Self>) {
            // Something else took the keyboard while the window was in the back, which
            // gpui reports to nobody. The next click into the bar is a new one.
            if self.address_kept && !self.address_focused(window, cx) {
                self.address_kept = false;
                Self::scroll_to_start(&self.address, cx);
            }
            let here = Window::window_handle(window).window_id();
            let elsewhere = self.address_window != here;
            if !elsewhere && (!self.address_stale || self.address_focused(window, cx)) {
                return;
            }
            let text = if std::mem::take(&mut self.address_stale) {
                self.address_settled = self.url.clone();
                self.url.clone()
            } else {
                self.address.read(cx).value().to_string()
            };
            if elsewhere {
                let known = self
                    .other_addresses
                    .iter()
                    .position(|(window, _)| *window == here);
                let address = match known {
                    Some(ix) => self.other_addresses.swap_remove(ix).1,
                    None => Self::address_bar(text.clone(), window, cx),
                };
                let left = std::mem::replace(&mut self.address, address);
                let there = std::mem::replace(&mut self.address_window, here);
                self.other_addresses.push((there, left));
                let open = cx.windows();
                self.other_addresses
                    .retain(|(id, _)| open.iter().any(|window| window.window_id() == *id));
            }
            self.address
                .update(cx, |s, cx| s.set_value(text, window, cx));
        }

        pub fn new(
            instance_id: uuid::Uuid,
            project_id: uuid::Uuid,
            url: String,
            window: &mut Window,
            cx: &mut Context<Self>,
        ) -> Self {
            #[cfg(not(target_os = "windows"))]
            let _ = project_id;
            crate::ui_profile::register_focus_pane(instance_id, window);
            let address = Self::address_bar(url.clone(), window, cx);

            // Build the native webview from a spawned task, never inline here.
            //
            // On Windows WebView2 runs a nested message pump to create the
            // controller. Building inside an App update lets a paint or a
            // terminal's PTY reader re-enter that borrow and panic. Our copy
            // script registers asynchronously afterwards so gpui can keep
            // running, and navigation waits until attach for a live pane.
            //
            // Failure (e.g. the WebView2 runtime is missing) degrades to a
            // visible error row instead of crashing the pane.
            #[cfg(target_os = "macos")]
            let requested = url.clone();
            let (focus_tx, focus_events) = std::sync::mpsc::channel();
            let (new_window_tx, new_window_events) = std::sync::mpsc::channel();
            #[cfg(all(test, windows))]
            let native_for_test = (focus_tx.clone(), new_window_tx.clone());
            let (pending_host, hosts) = async_channel::bounded(1);
            let _ = pending_host.try_send(Window::window_handle(window));

            cx.spawn_in(window, async move |this, cx| {
                #[cfg(target_os = "windows")]
                let mut web_context = if cfg!(test) {
                    None
                } else {
                    cx.background_executor()
                        .spawn(async {
                            crate::browser_storage::windows_context_dir(muxel_store::data_dir())
                        })
                        .await
                        .map(|dir| wry::WebContext::new(Some(dir)))
                        .map_err(|error| log::warn!("could not prepare browser storage: {error}"))
                        .ok()
                };

                build_for_host(
                    &this,
                    hosts,
                    cx,
                    async |parent| {
                        let parent = parent?;
                        let new_window_tx = new_window_tx.clone();
                        #[cfg(target_os = "windows")]
                        let built = {
                            let view =
                                crate::browser_storage::windows_builder(web_context.as_mut()?)
                                    .with_new_window_req_handler(move |url, _features| {
                                        // Deny the native popup even if the pane has gone away.
                                        let _ = new_window_tx.send(url);
                                        wry::NewWindowResponse::Deny
                                    })
                                    .build_as_child(parent);
                            match view {
                                Ok(view) => register_copy_script(view)
                                    .await
                                    .map_err(|error| {
                                        log::warn!("failed to register WebView2 script: {error}")
                                    })
                                    .ok(),
                                Err(error) => {
                                    log::warn!("failed to start WebView2: {error}");
                                    None
                                }
                            }
                        };
                        #[cfg(target_os = "macos")]
                        let built = {
                            let focus_tx = focus_tx.clone();
                            crate::browser_storage::unix_builder()
                                .with_focused(false)
                                .with_visible(false)
                                .with_url(&requested)
                                .with_initialization_script(COPY_SCRIPT)
                                .with_initialization_script(PAGE_CLICK_SCRIPT)
                                .with_new_window_req_handler(move |url, _features| {
                                    // Deny the native popup even if the pane has gone away.
                                    let _ = new_window_tx.send(url);
                                    wry::NewWindowResponse::Deny
                                })
                                .with_ipc_handler(move |req| {
                                    if req.body().as_str() == CLICK_MSG {
                                        let _ = focus_tx.send(true);
                                    }
                                })
                                .build_as_child(parent)
                                .ok()
                        };

                        #[cfg(target_os = "windows")]
                        if let Some(webview) = built.as_ref() {
                            let got_tx = focus_tx.clone();
                            let got_focus =
                                FocusChangedEventHandler::create(Box::new(move |_, _| {
                                    crate::ui_profile::native_focus_edge_for_pane(
                                        crate::ui_profile::FocusActionReason::NativeBrowserGain,
                                        instance_id,
                                        true,
                                    );
                                    let _ = got_tx.send(true);
                                    Ok(())
                                }));
                            let lost_tx = focus_tx.clone();
                            let lost_focus =
                                FocusChangedEventHandler::create(Box::new(move |_, _| {
                                    crate::ui_profile::native_focus_edge_for_pane(
                                        crate::ui_profile::FocusActionReason::NativeBrowserLoss,
                                        instance_id,
                                        false,
                                    );
                                    let _ = lost_tx.send(false);
                                    Ok(())
                                }));
                            let mut got_token = 0;
                            if let Err(error) = unsafe {
                                webview
                                    .controller()
                                    .add_GotFocus(&got_focus, &mut got_token)
                            } {
                                log::warn!("failed to observe WebView2 focus: {error}");
                            }
                            let mut lost_token = 0;
                            if let Err(error) = unsafe {
                                webview
                                    .controller()
                                    .add_LostFocus(&lost_focus, &mut lost_token)
                            } {
                                log::warn!("failed to observe WebView2 blur: {error}");
                            }
                        }

                        built
                    },
                    |this, built, window, cx| {
                        #[cfg(all(test, windows))]
                        {
                            this.host_window_for_test = Window::window_handle(window).window_id();
                        }
                        let Some(wv) = built else {
                            this.webview_failed = true;
                            cx.notify();
                            return;
                        };
                        // Only a live pane navigates, to the address it wants now.
                        // Keep the view for corrections if the first address fails.
                        #[cfg(target_os = "windows")]
                        if let Err(error) = wv.load_url(&this.url) {
                            log::warn!("WebView2 refused the first navigation: {error}");
                        }
                        let wv = cx.new(|cx2| gpui_webview::WebView::new(wv, window, cx2));
                        #[cfg(target_os = "macos")]
                        Self::observe_page_focus(&wv.read(cx).focus_handle(cx), window, cx);
                        // Re-apply whatever the pane changed while the build ran.
                        // The native view started hidden and unfocused so attaching a
                        // hidden page doesn't focus its parent window.
                        let visible = this.native_visible;
                        if visible {
                            wv.update(cx, |wv, _| wv.show());
                        }
                        #[cfg(target_os = "windows")]
                        if crate::ui_profile::is_enabled() {
                            let bounds = wv.read(cx).bounds();
                            let bounds_changed = this
                                .last_profile_bounds
                                .replace(bounds)
                                .is_some_and(|previous| previous != bounds);
                            let project_active = this.profile_project_active;
                            let pane_active = this.profile_pane_active;
                            crate::ui_profile::profile_browser_native_visibility(
                                crate::ui_profile::BrowserVisibilityContext {
                                    project: project_id,
                                    pane: instance_id,
                                    reason: crate::ui_profile::BrowserVisibilityReason::Initial,
                                    requested: visible,
                                    project_active,
                                    pane_active,
                                    bounds_changed,
                                },
                                wv.read(cx).raw(),
                            );
                        }
                        #[cfg(target_os = "macos")]
                        if this.url != requested {
                            let current = this.url.clone();
                            wv.update(cx, |wv, _| wv.load_url(&current));
                        }
                        this.webview = Some(wv);
                        if std::mem::take(&mut this.focus_when_ready)
                            && this.focus_handle.is_focused(window)
                            && window.is_window_active()
                        {
                            this.focus_page(window, cx);
                        }
                        cx.notify();
                    },
                )
                .await;
            })
            .detach();

            Self {
                instance_id,
                #[cfg(target_os = "windows")]
                project_id,
                focus_handle: cx.focus_handle(),
                webview: None,
                pending_host,
                webview_failed: false,
                focus_when_ready: false,
                address,
                address_window: Window::window_handle(window).window_id(),
                other_addresses: Vec::new(),
                address_stale: false,
                address_settled: url.clone(),
                address_kept: false,
                url,
                pending_navigation_from: None,
                #[cfg(test)]
                committed_for_test: None,
                native_visible: true,
                #[cfg(target_os = "windows")]
                profile_project_active: true,
                #[cfg(target_os = "windows")]
                profile_pane_active: true,
                #[cfg(target_os = "windows")]
                profile_overlay: false,
                #[cfg(target_os = "windows")]
                last_profile_bounds: None,
                focus_events,
                new_window_events: vec![new_window_events],
                #[cfg(all(test, windows))]
                native_for_test,
                #[cfg(all(test, windows))]
                reloads_for_test: 0,
                #[cfg(all(test, windows))]
                host_window_for_test: Window::window_handle(window).window_id(),
                #[cfg(all(test, windows))]
                page_focus_for_test: None,
                #[cfg(all(test, windows))]
                native_focus_calls: Default::default(),
            }
        }

        /// Drain page requests for a separate browsing context. Keeping this at
        /// the app boundary gives all browser entry points the same dedupe and
        /// tab-placement policy. A queue nothing can send to any more, its page
        /// gone, is dropped once it's empty.
        pub fn take_new_window_requests(&mut self) -> Vec<String> {
            let mut urls = Vec::new();
            self.new_window_events.retain(|queue| {
                loop {
                    match queue.try_recv() {
                        Ok(url) => urls.push(url),
                        Err(std::sync::mpsc::TryRecvError::Empty) => break true,
                        Err(std::sync::mpsc::TryRecvError::Disconnected) => break false,
                    }
                }
            });
            urls
        }

        /// Give this page's request queues to the page rebuilt to replace it in
        /// another window. The queues go, not what's in them now, since a request
        /// still on its way lands in them after the move.
        pub fn hand_over_new_window_requests(&mut self) -> crate::browser::NewWindowQueues {
            std::mem::take(&mut self.new_window_events)
        }

        /// Take over the request queues of the page this one replaces, ahead of
        /// its own, so the links that page was asked for open from here.
        pub fn carry_new_window_requests(&mut self, mut queues: crate::browser::NewWindowQueues) {
            queues.append(&mut self.new_window_events);
            self.new_window_events = queues;
        }

        /// Whether the page was clicked since the last check (drains the queue).
        ///
        /// The app polls this each tick and makes this pane the active one — the
        /// click never reaches gpui on its own, so without this the pane keeps its
        /// old highlight and keyboard actions (paste, restart, close) go to
        /// whichever pane was focused before.
        pub fn take_native_focus(&mut self) -> Option<bool> {
            let mut focused = None;
            while let Ok(next) = self.focus_events.try_recv() {
                focused = Some(next);
            }
            focused
        }

        /// On macOS the webview releases the keyboard when its GPUI handle
        /// loses focus, even if the new target is the enclosing browser pane.
        pub fn page_focus_handle(&self, cx: &App) -> FocusHandle {
            #[cfg(all(test, windows))]
            if let Some(handle) = &self.page_focus_for_test {
                return handle.clone();
            }
            #[cfg(target_os = "macos")]
            if let Some(page) = &self.webview {
                return page.read(cx).focus_handle(cx);
            }
            self.focus_handle(cx)
        }

        /// The Mac webview releases the keyboard on focus out, including when
        /// switching apps. Give it back on focus in, only for the page itself.
        #[cfg(any(target_os = "macos", all(test, windows)))]
        fn observe_page_focus(page: &FocusHandle, window: &mut Window, cx: &mut Context<Self>) {
            cx.on_focus_in(page, window, |this, _, cx| this.focus_native(cx))
                .detach();
        }

        #[cfg(all(test, windows))]
        pub(crate) fn install_page_for_test(
            &mut self,
            window: &mut Window,
            cx: &mut Context<Self>,
        ) -> FocusHandle {
            let page = cx.focus_handle();
            Self::observe_page_focus(&page, window, cx);
            self.page_focus_for_test = Some(page.clone());
            cx.notify();
            page
        }

        pub fn focus_page(&self, window: &mut Window, cx: &mut App) {
            window.focus(&self.page_focus_handle(cx), cx);
            // WebView2 has no separate GPUI focus target.
            #[cfg(target_os = "windows")]
            self.focus_native(cx);
        }

        /// GPUI may keep the wrapper alive past removal from the layout.
        /// Observe its actual release. Deferred effects run after the drop,
        /// before the UI thread returns to the event loop.
        pub(crate) fn keep_other_page_focused(&self, cx: &App) {
            if let Some(child) = &self.webview {
                cx.observe_release(child, |view, cx| preserve_native_focus(view.raw(), cx))
                    .detach();
            }
        }

        /// Hand the OS keyboard focus to the native webview, so typing (and paste)
        /// goes to the page rather than to the pane muxel last focused.
        fn focus_native(&self, cx: &App) {
            // Focusing a hidden child would pull focus out of whatever is actually
            // on screen (a modal, another tab).
            if !self.native_visible {
                return;
            }
            #[cfg(all(test, windows))]
            self.native_focus_calls
                .set(self.native_focus_calls.get() + 1);
            crate::ui_profile::focus_action_for_pane(
                crate::ui_profile::FocusActionReason::NativeBrowserAccepted,
                self.instance_id,
            );
            if let Some(wv) = &self.webview {
                let _ = wv.read(cx).raw().focus();
            }
        }

        pub fn address_focused(&self, window: &Window, cx: &App) -> bool {
            self.address.read(cx).focus_handle(cx).is_focused(window)
        }

        /// As the user does: focuses the address bar in `window`, the one
        /// showing the page, and types `text` into it.
        #[cfg(all(test, windows))]
        pub(crate) fn type_address_for_test(
            &mut self,
            text: &str,
            window: &mut Window,
            cx: &mut Context<Self>,
        ) {
            let handle = self.address.read(cx).focus_handle(cx);
            window.focus(&handle, cx);
            self.address
                .update(cx, |s, cx| s.set_value(text.to_string(), window, cx));
        }

        /// What the address bar holds.
        #[cfg(all(test, windows))]
        pub(crate) fn address_for_test(&self, cx: &App) -> String {
            self.address.read(cx).value().to_string()
        }

        #[cfg(all(test, windows))]
        pub(crate) fn address_input_for_test(&self) -> Entity<InputState> {
            self.address.clone()
        }

        /// The windows this page has a bar for, the one it's in first.
        #[cfg(all(test, windows))]
        pub(crate) fn address_windows_for_test(&self) -> Vec<gpui::WindowId> {
            let others = self.other_addresses.iter().map(|(window, _)| *window);
            std::iter::once(self.address_window).chain(others).collect()
        }

        /// Reload the page the webview is *currently* on.
        ///
        /// This is wry's native reload, not a re-navigation to `self.url` and not a
        /// rebuild of the pane: the user may be several links deep, and refresh must
        /// reload where they actually are.
        pub fn reload(&mut self, cx: &mut Context<Self>) {
            #[cfg(all(test, windows))]
            {
                self.reloads_for_test += 1;
            }
            if let Some(wv) = &self.webview {
                let _ = wv.read(cx).raw().reload();
            }
        }

        /// Step back / forward through the page's session history.
        ///
        /// Reload is the only navigation wry exposes natively, so history has to go
        /// through the page itself. That is a genuine limitation, not a shortcut:
        /// it means back/forward do nothing on a document where scripts can't run
        /// (a webview that failed to load, `about:blank`), where a native
        /// `canGoBack` would at least have told us the button was pointless. The
        /// buttons therefore stay enabled and simply no-op at the ends of history,
        /// which is also what they did before.
        fn history_go(&self, delta: i32, cx: &App) {
            if let Some(wv) = &self.webview {
                let _ = wv
                    .read(cx)
                    .raw()
                    .evaluate_script(&format!("history.go({delta});"));
            }
        }

        pub fn back(&mut self, cx: &mut Context<Self>) {
            self.history_go(-1, cx);
        }

        pub fn forward(&mut self, cx: &mut Context<Self>) {
            self.history_go(1, cx);
        }

        pub fn open_external(&self, cx: &mut Context<Self>) {
            cx.open_url(&self.url);
        }

        pub fn tab_title(&self) -> String {
            super::tab_label(&self.url)
        }

        /// The URL the pane is showing. A native webview child belongs to the
        /// window that created it, so moving a browser pane between windows
        /// (pop-out / re-dock) rebuilds it from this rather than reparenting.
        pub fn url(&self) -> &str {
            &self.url
        }

        /// Navigate the webview and remember the URL.
        pub fn navigate(&mut self, url: &str, cx: &mut Context<Self>) {
            if let Some(wv) = &self.webview {
                wv.update(cx, |wv, _| wv.load_url(url));
            }
            if self.url != url {
                self.pending_navigation_from =
                    Some(std::mem::replace(&mut self.url, url.to_string()));
            }
            cx.notify();
        }

        /// The URL the webview has committed, read from the native view now.
        fn committed(&self, cx: &App) -> Option<String> {
            #[cfg(test)]
            if let Some(url) = &self.committed_for_test {
                return Some(url.clone());
            }
            committed_url(self.webview.as_ref()?.read(cx).raw())
        }

        /// Whether the webview's committed URL `current` says where the pane
        /// is. It doesn't while it's the bootstrap document a new WebView2
        /// reports before the requested navigation commits: persisting that
        /// loses the resource identity and lets a fast second click create a
        /// duplicate pane. Nor while a requested navigation hasn't committed
        /// and the webview still reports the page it's leaving.
        fn says_where(&self, current: &str) -> bool {
            let bootstrap = current == "about:blank" && self.url != "about:blank";
            let leaving = self.pending_navigation_from.as_deref() == Some(current);
            !bootstrap && !leaving
        }

        /// The page the pane is on now: the webview's committed page, read
        /// directly rather than as of the last [`Self::sync`], or the page it
        /// was asked for while that navigation hasn't committed.
        pub fn current_url(&self, cx: &App) -> String {
            match self.committed(cx) {
                Some(current) if !current.is_empty() && self.says_where(&current) => current,
                _ => self.url.clone(),
            }
        }

        /// As a link clicked inside the page does: the webview commits `url`,
        /// and the app's tick hasn't synced it yet.
        #[cfg(all(test, windows))]
        pub(crate) fn commit_for_test(&mut self, url: &str) {
            self.committed_for_test = Some(url.to_string());
        }

        /// As a click into the page does: the webview takes the keyboard.
        #[cfg(all(test, windows))]
        pub(crate) fn click_page_for_test(&self) {
            let _ = self.native_for_test.0.send(true);
        }

        /// As a link asking for a new window does: the webview denies the
        /// native window and hands its URL to the app.
        #[cfg(all(test, windows))]
        pub(crate) fn request_window_for_test(&self, url: &str) {
            let _ = self.native_for_test.1.send(url.to_string());
        }

        /// As a click into the address bar does.
        #[cfg(all(test, windows))]
        pub(crate) fn focus_address_for_test(&self, window: &mut Window, cx: &mut App) {
            let address = self.address.read(cx).focus_handle(cx);
            address.focus(window, cx);
        }

        #[cfg(all(test, windows))]
        pub(crate) fn reloads_for_test(&self) -> usize {
            self.reloads_for_test
        }

        #[cfg(all(test, windows))]
        pub(crate) fn host_window_for_test(&self) -> gpui::WindowId {
            self.host_window_for_test
        }

        /// Pull the webview's current URL (the user may have clicked links);
        /// returns it when it changed since the last sync. Called from the app's
        /// tick so `Instance.browser_url` and the address bar stay fresh. `back_to` gets the
        /// keyboard back once it's shown again.
        pub fn sync(
            &mut self,
            back_to: Option<&FocusHandle>,
            window: &mut Window,
            cx: &mut Context<Self>,
        ) -> Option<String> {
            let current = self.committed(cx)?;
            if !self.says_where(&current) {
                return None;
            }
            let navigation_committed = self.pending_navigation_from.is_some();
            self.pending_navigation_from = None;
            // Deliberately no `current == self.url` early return: an unchanged URL
            // can still leave the address bar stale (a reused pane re-shown at the
            // same URL), and the address resync below is what fixes that.
            if current.is_empty() {
                return None;
            }
            let changed = current != self.url;
            if changed {
                self.url = current.clone();
            }
            // Don't stomp the address bar while the user is editing it, nor what they typed
            // there if the bar gets the keyboard back. The new address waits for a draw:
            // `window` is the main one when no window shows the page.
            let was_stale = self.address_stale;
            if !self.address_focused(window, cx) {
                let bar = self.address.read(cx);
                // Typed and left, and the page got there another way.
                if bar.value() == current {
                    self.address_settled = current.clone();
                }
                let typed = bar.value() != self.address_settled;
                let kept = typed && back_to == Some(&bar.focus_handle(cx));
                self.address_stale = bar.value() != current && !kept;
            }
            if changed || (self.address_stale && !was_stale) {
                cx.notify();
            }
            should_publish_url(changed, navigation_committed).then_some(current)
        }

        /// Whether the app has asked the native page to be visible.
        pub(crate) fn native_visible(&self) -> bool {
            self.native_visible
        }

        /// Show/hide the NATIVE child window. The page is
        /// hidden whenever an overlay covers the pane area or this tab isn't
        /// the active one (the native view otherwise floats above everything).
        pub fn set_native_visible(
            &mut self,
            visible: bool,
            project_active: bool,
            pane_active: bool,
            overlay: bool,
            cx: &mut Context<Self>,
        ) {
            let visibility_changed = self.native_visible != visible;
            if visibility_changed {
                self.native_visible = visible;
                if let Some(wv) = &self.webview {
                    wv.update(cx, |wv, _| if visible { wv.show() } else { wv.hide() });
                    cx.notify();
                }
            }
            #[cfg(not(target_os = "windows"))]
            let _ = (project_active, pane_active, overlay);
            #[cfg(target_os = "windows")]
            self.profile_native_visibility(
                visibility_changed,
                project_active,
                pane_active,
                overlay,
                cx,
            );
        }

        #[cfg(target_os = "windows")]
        fn profile_native_visibility(
            &mut self,
            visibility_changed: bool,
            project_active: bool,
            pane_active: bool,
            overlay: bool,
            cx: &Context<Self>,
        ) {
            if !crate::ui_profile::is_enabled() {
                return;
            }
            let reason = if self.profile_overlay != overlay {
                crate::ui_profile::BrowserVisibilityReason::Overlay
            } else if self.profile_project_active != project_active {
                crate::ui_profile::BrowserVisibilityReason::Project
            } else {
                crate::ui_profile::BrowserVisibilityReason::Pane
            };
            self.profile_project_active = project_active;
            self.profile_pane_active = pane_active;
            self.profile_overlay = overlay;
            if !should_sample_native_visibility(visibility_changed, reason) {
                return;
            }
            if let Some(wv) = &self.webview {
                let bounds = wv.read(cx).bounds();
                let bounds_changed = self
                    .last_profile_bounds
                    .replace(bounds)
                    .is_some_and(|previous| previous != bounds);
                crate::ui_profile::profile_browser_native_visibility(
                    crate::ui_profile::BrowserVisibilityContext {
                        project: self.project_id,
                        pane: self.instance_id,
                        reason,
                        requested: self.native_visible,
                        project_active,
                        pane_active,
                        bounds_changed,
                    },
                    wv.read(cx).raw(),
                );
            }
        }
    }

    impl Focusable for BrowserView {
        fn focus_handle(&self, _cx: &App) -> FocusHandle {
            self.focus_handle.clone()
        }
    }

    impl Render for BrowserView {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let here = Window::window_handle(window);
            if self.address_window != here.window_id() && !self.pending_host.is_closed() {
                let _ = self.pending_host.force_send(here);
            }
            self.update_address(window, cx);
            let toolbar = h_flex()
                .gap_1()
                .px_2()
                .py_1()
                .bg(cx.theme().secondary)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _event, window, cx| {
                        crate::ui_profile::focus_action_for_pane(
                            crate::ui_profile::FocusActionReason::PanePointer,
                            this.instance_id,
                        );
                        this.focus_handle.focus(window, cx);
                    }),
                )
                .child(
                    Button::new("browser-back")
                        .ghost()
                        .xsmall()
                        .icon(IconName::ArrowLeft)
                        .tooltip(t("Back"))
                        .on_click(cx.listener(|this, _e, _w, cx| this.back(cx))),
                )
                .child(
                    Button::new("browser-forward")
                        .ghost()
                        .xsmall()
                        .icon(IconName::ArrowRight)
                        .tooltip(t("Forward"))
                        .on_click(cx.listener(|this, _e, _w, cx| this.forward(cx))),
                )
                .child(
                    Button::new("browser-reload")
                        .ghost()
                        .xsmall()
                        .icon(Icon::empty().path("icons/refresh.svg"))
                        .tooltip(t("Reload this page"))
                        .on_click(cx.listener(|this, _e, _w, cx| this.reload(cx))),
                )
                .child(
                    Button::new("browser-open-external")
                        .ghost()
                        .xsmall()
                        .icon(IconName::ExternalLink)
                        .tooltip(t("Open in system browser"))
                        .on_click(cx.listener(|this, _e, _w, cx| this.open_external(cx))),
                )
                .child(
                    // gpui-webview handles clicks outside its bounds at window level.
                    // Let the address field handle this press and keep focus.
                    div()
                        .flex_1()
                        .debug_selector(|| "address-bar".into())
                        // A press into the bar is a click, also when it brings the window
                        // back to the front. Windows reports the press first.
                        .capture_any_mouse_down(cx.listener(|this, _, _, _| {
                            this.address_kept = false;
                        }))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(Input::new(&self.address)),
                );

            let content: AnyElement = match &self.webview {
                Some(wv) if self.native_visible => div()
                    .flex_1()
                    .min_h_0()
                    .child(wv.clone())
                    .into_any_element(),
                Some(_) => div().flex_1().into_any_element(),
                // The native child is still being built; stay blank rather than
                // flash a failure the pane hasn't actually hit.
                None if !self.webview_failed => div().flex_1().into_any_element(),
                None => div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(cx.theme().muted_foreground)
                    .child(t("The system webview failed to start."))
                    .into_any_element(),
            };

            #[cfg(all(test, windows))]
            let content = match &self.page_focus_for_test {
                Some(handle) => div().flex_1().track_focus(handle).into_any_element(),
                None => content,
            };
            v_flex()
                .size_full()
                .track_focus(&self.focus_handle)
                .child(toolbar)
                .child(content)
        }
    }

    #[cfg(test)]
    mod page_tests {
        use super::build_for_host;
        use gpui::{AppContext, TestAppContext};
        use std::{cell::Cell, rc::Rc};

        #[test]
        fn a_page_can_dispatch_a_close_while_it_is_being_built() {
            let mut cx = TestAppContext::single();
            let app = cx.to_async();
            let closed = Rc::new(Cell::new(false));
            let seen = closed.clone();
            cx.add_window(|window, cx| {
                let pane = cx.new(|_| ());
                let weak = pane.downgrade();
                let mut pane = Some(pane);
                let (send, hosts) = async_channel::bounded(1);
                send.try_send(window.window_handle()).unwrap();
                window
                    .spawn(cx, async move |cx| {
                        build_for_host(
                            &weak,
                            hosts,
                            cx,
                            async |_| {
                                // Simulate the nested message pump calling back into GPUI.
                                app.update(|_| drop(pane.take()));
                                seen.set(true);
                            },
                            |_, _, _, _| panic!("attached a page to a closed pane"),
                        )
                        .await;
                    })
                    .detach();
                gpui::Empty
            });
            cx.run_until_parked();
            assert!(closed.get());
        }

        #[test]
        fn a_page_moved_while_building_attaches_only_to_its_new_host() {
            let mut cx = TestAppContext::single();
            let other = cx.add_window(|_, _| gpui::Empty);
            let installed = Rc::new(Cell::new(None));
            let seen = installed.clone();
            let mut keep = None;
            cx.add_window(|window, cx| {
                let pane = cx.new(|_| ());
                let weak = pane.downgrade();
                keep = Some(pane);
                let (send, hosts) = async_channel::bounded(1);
                send.try_send(window.window_handle()).unwrap();
                window
                    .spawn(cx, async move |cx| {
                        let mut attempt = 0;
                        build_for_host(
                            &weak,
                            hosts,
                            cx,
                            async |_| {
                                attempt += 1;
                                if attempt == 1 {
                                    send.force_send(other.into()).unwrap();
                                }
                                attempt
                            },
                            |_, page, window, _| {
                                seen.set(Some((page, window.window_handle())));
                            },
                        )
                        .await;
                    })
                    .detach();
                gpui::Empty
            });
            cx.run_until_parked();
            assert_eq!(installed.get(), Some((2, other.into())));
        }
    }
}

// ---------------------------------------------------------------------------
// Linux: placeholder pane (the real browser is a separate window).
// ---------------------------------------------------------------------------
#[cfg(target_os = "linux")]
mod imp {
    use super::*;
    use gpui_component::button::{Button, ButtonVariants as _};

    pub struct BrowserView {
        focus_handle: FocusHandle,
        url: String,
        launch_failed: bool,
    }

    impl BrowserView {
        pub fn new(
            _instance_id: uuid::Uuid,
            _project_id: uuid::Uuid,
            url: String,
            _window: &mut Window,
            cx: &mut Context<Self>,
        ) -> Self {
            Self {
                focus_handle: cx.focus_handle(),
                url,
                launch_failed: false,
            }
        }

        pub fn tab_title(&self) -> String {
            super::tab_label(&self.url)
        }

        /// The URL the pane is showing (see the macOS/Windows impl).
        pub fn url(&self) -> &str {
            &self.url
        }

        /// Point the pane at `url`, as a project file's fetched copy does.
        pub fn navigate(&mut self, url: &str, cx: &mut Context<Self>) {
            self.url = url.to_string();
            cx.notify();
        }

        pub fn sync(
            &mut self,
            _back_to: Option<&FocusHandle>,
            _window: &mut Window,
            _cx: &mut Context<Self>,
        ) -> Option<String> {
            None
        }

        /// Linux has no embedded webview, so it cannot emit native popup requests.
        pub fn take_new_window_requests(&mut self) -> Vec<String> {
            Vec::new()
        }

        /// Nothing to hand over or carry: a page here has no request queues.
        pub fn hand_over_new_window_requests(&mut self) -> crate::browser::NewWindowQueues {
            Vec::new()
        }

        pub fn carry_new_window_requests(&mut self, _queues: crate::browser::NewWindowQueues) {}

        pub fn set_native_visible(
            &mut self,
            _visible: bool,
            _project_active: bool,
            _pane_active: bool,
            _overlay: bool,
            _cx: &mut Context<Self>,
        ) {
        }

        /// No embedded webview here, so clicks land on ordinary gpui elements and
        /// the pane's own `on_mouse_down` already focuses it (see the macOS/Windows
        /// impl for why that isn't true there).
        pub fn take_native_focus(&mut self) -> Option<bool> {
            None
        }

        /// No native child to focus.
        pub fn focus_page(&self, _window: &mut Window, _cx: &mut App) {}

        pub fn page_focus_handle(&self, cx: &App) -> FocusHandle {
            self.focus_handle(cx)
        }

        pub fn address_focused(&self, _window: &Window, _cx: &App) -> bool {
            false
        }

        // No `reload` here: the placeholder has no toolbar and no page. Reload is
        // called only from the macOS/Windows toolbar, inside that impl.
    }

    impl Focusable for BrowserView {
        fn focus_handle(&self, _cx: &App) -> FocusHandle {
            self.focus_handle.clone()
        }
    }

    impl Render for BrowserView {
        fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let url = self.url.clone();
            // A PDF, such as a copy of a project file a peer opened as a page,
            // goes to the system's viewer, as opening one on Linux does.
            if super::is_local_pdf_url(&url) {
                return v_flex()
                    .size_full()
                    .track_focus(&self.focus_handle)
                    .items_center()
                    .justify_center()
                    .gap_3()
                    .text_color(cx.theme().muted_foreground)
                    .child(t("On Linux, PDFs open in the system's PDF viewer."))
                    .child(
                        Button::new("browser-open-pdf")
                            .primary()
                            .label(t("Open PDF"))
                            .on_click(move |_e, _w, cx| cx.open_url(&url)),
                    );
            }
            v_flex()
                .size_full()
                .track_focus(&self.focus_handle)
                .items_center()
                .justify_center()
                .gap_3()
                .text_color(cx.theme().muted_foreground)
                .child(t("On Linux the built-in browser opens as its own window."))
                .child(
                    Button::new("browser-open-window")
                        .primary()
                        .label(t("Open in browser window"))
                        .on_click(cx.listener(move |this, _e, _w, cx| {
                            this.launch_failed = super::launch_linux_browser(
                                super::LinuxBrowserRequest::Restored(&url),
                                cx,
                            ) == super::LinuxBrowserDispatch::Refused;
                            cx.notify();
                        })),
                )
                .children(
                    self.launch_failed
                        .then(|| div().child(t("Couldn't start the isolated browser window."))),
                )
        }
    }
}

pub use imp::BrowserView;

/// Whether `url` names a local PDF (a `file:` URL to a `.pdf`).
#[cfg(any(target_os = "linux", test))]
fn is_local_pdf_url(url: &str) -> bool {
    muxel_terminal::file_target_from_uri(url)
        .is_some_and(|target| crate::editor::is_pdf_path(&target.path))
}
