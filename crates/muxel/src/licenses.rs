//! The licenses of the software in muxel. Most of them ask for their notice to come
//! with every copy, so they are part of the program.

use gpui::App;
use std::path::PathBuf;

/// Of the Rust packages and the icons, from `scripts/licenses.py`.
const PROGRAM: &str = include_str!("../assets/licenses.txt");

/// All of them, those of the web panel's page last.
pub fn text() -> String {
    let line = "=".repeat(80);
    format!("{PROGRAM}\n{line}\n\n{}", muxel_web::page_licenses())
}

/// Shows them in the system's own viewer for text.
pub fn open(cx: &App) {
    match file() {
        Ok(path) => cx.open_with_system(&path),
        Err(error) => log::warn!("Couldn't write the licenses to a file: {error}"),
    }
}

/// Written anew each time: an older muxel had other ones.
fn file() -> std::io::Result<PathBuf> {
    let folder = muxel_store::data_dir().ok_or(std::io::ErrorKind::NotFound)?;
    std::fs::create_dir_all(&folder)?;
    let path = folder.join("licenses.txt");
    std::fs::write(&path, text())?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::{file, text};

    #[test]
    fn everything_in_muxel_is_listed() {
        let text = text();
        let line = |start: &str| text.lines().any(|line| line.starts_with(start));
        // A package, the UI framework and its components, the icons and the web page.
        for name in [
            "serde 1.",
            "gpui 0.",
            "gpui-component 1.",
            "gpui-webview 1.",
            "wry 0.",
            "Lucide icons",
            "preact ",
        ] {
            assert!(line(name), "{name} is missing");
        }
        // What only some systems need, and C code inside a package.
        for name in ["objc2 0.", "webview2-com 0.", "gtk 0.", "whisper-rs-sys 0."] {
            assert!(line(name), "{name} is missing");
        }
        assert!(text.contains("The ggml authors"));
        // Keep the older GPL-only packages out of the program.
        assert!(!line("ztracing") && !line("zlog"));
    }

    #[test]
    fn the_file_to_open_has_all_of_it() {
        let root = std::env::temp_dir().join(format!("muxel-licenses-{}", uuid::Uuid::new_v4()));
        let _storage = muxel_store::test_support::set_root(root.clone());
        assert_eq!(std::fs::read_to_string(file().unwrap()).unwrap(), text());
        std::fs::remove_dir_all(root).unwrap();
    }
}
