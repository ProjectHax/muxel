//! Storage construction shared by the embedded browser and Linux helper.

#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(crate) fn unix_builder() -> wry::WebViewBuilder<'static> {
    // Each isolated view gets WebKit's nonpersistent store. A named data
    // store can silently fall back to the default on older macOS versions.
    wry::WebViewBuilder::new().with_incognito(crate::user_data_dir::is_isolated())
}

#[cfg(target_os = "windows")]
pub(crate) fn windows_builder(context: &mut wry::WebContext) -> wry::WebViewBuilder<'_> {
    // WebView2 would focus the page on creation. Hiding it afterwards
    // would move focus again, this time to the parent window.
    wry::WebViewBuilder::new_with_web_context(context)
        .with_focused(false)
        .with_visible(false)
}

#[cfg(target_os = "windows")]
pub(crate) fn windows_context_dir(
    data_dir: Option<std::path::PathBuf>,
) -> std::io::Result<std::path::PathBuf> {
    let dir = data_dir
        .ok_or_else(|| std::io::Error::other("browser data directory unavailable"))?
        .join("webview2");
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

#[cfg(all(test, target_os = "windows"))]
mod tests {
    #[test]
    fn windows_browser_directory_errors_refuse_default_storage() {
        assert!(super::windows_context_dir(None).is_err());
        let root =
            std::env::temp_dir().join(format!("muxel-browser-storage-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("webview2"), "blocked").unwrap();
        assert!(super::windows_context_dir(Some(root.clone())).is_err());
        std::fs::remove_file(root.join("webview2")).unwrap();
        assert_eq!(
            super::windows_context_dir(Some(root.clone())).unwrap(),
            root.join("webview2")
        );
        std::fs::remove_dir_all(root).unwrap();
    }
}
