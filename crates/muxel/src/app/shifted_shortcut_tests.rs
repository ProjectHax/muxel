//! The default shortcuts that are typed with Shift and a symbol. gpui reports the
//! character and no Shift, on every platform: Ctrl+Shift+/ on a US keyboard arrives
//! as `ctrl-?`.

use super::default_preset_tests::with_app;
use super::install_keybindings;
use gpui::{App, KeyContext, Keystroke};
use muxel_core::{KeyBindingCfg, Settings};

/// The action that runs when gpui reports `typed` in `context`.
fn runs(typed: &str, context: &str, cx: &App) -> Option<String> {
    let typed = [Keystroke::parse_with_os(typed, cx.platform_info().os).unwrap()];
    let context = [KeyContext::parse(context).unwrap()];
    let keymap = cx.key_bindings();
    let (bindings, _) = keymap.borrow().bindings_for_input(&typed, &context);
    let action = bindings.first()?.action().name();
    Some(action.trim_start_matches("muxel::").to_string())
}

/// Settings with `recorded`, each an action and its keys.
fn with_keys(recorded: &[(&str, &str)]) -> Settings {
    let recorded = recorded.iter().map(|(action, keystroke)| KeyBindingCfg {
        action: action.to_string(),
        keystroke: keystroke.to_string(),
    });
    Settings {
        keybindings: recorded.collect(),
        ..Settings::default()
    }
}

#[test]
fn defaults_with_shift_and_a_symbol_run_on_what_is_typed() {
    with_app(&Settings::default(), |_, _, cx| {
        install_keybindings(&Settings::default(), cx);
        for context in ["Workspace", "Terminal"] {
            // Each default, and what a US keyboard types for it.
            for (keys, typed, action) in [
                ("Ctrl+Shift+]", "ctrl-}", "FocusNext"),
                ("Ctrl+Shift+[", "ctrl-{", "FocusPrev"),
                ("Ctrl+Shift+,", "ctrl-<", "ToggleSettings"),
                ("Ctrl+Shift+/", "ctrl-?", "ShowKeys"),
            ] {
                let ran = runs(typed, context, cx);
                assert_eq!(ran.as_deref(), Some(action), "{keys} in {context}");
            }
        }
    });
}

/// The keys were free to record while their default did nothing. With the default
/// recorded there too, the later of the two in the table runs, as it always has.
#[test]
fn what_was_recorded_on_the_same_keys_runs_as_before() {
    with_app(&Settings::default(), |_, _, cx| {
        for (action, beside_show_keys) in [
            ("NewPane", "ShowKeys"),
            ("ToggleBroadcast", "ToggleBroadcast"),
        ] {
            let own = (action, "ctrl-?");
            for (recorded, runs_now) in [
                (with_keys(&[own]), action),
                (with_keys(&[("ShowKeys", "ctrl-?"), own]), beside_show_keys),
            ] {
                cx.clear_key_bindings();
                install_keybindings(&recorded, cx);
                assert_eq!(runs("ctrl-?", "Terminal", cx).as_deref(), Some(runs_now));
            }
        }
    });
}

/// Only those four make way. Find in the terminal still beats what is recorded on
/// its keys for everywhere.
#[test]
fn other_defaults_keep_their_place() {
    with_app(&Settings::default(), |_, _, cx| {
        cx.clear_key_bindings();
        install_keybindings(&with_keys(&[("ClosePane", "ctrl-shift-f")]), cx);
        let ran = runs("ctrl-shift-f", "Terminal", cx);
        assert_eq!(ran.as_deref(), Some("SearchTerminal"));
    });
}

#[test]
fn passthrough_leaves_a_symbol_to_the_terminal() {
    with_app(&Settings::default(), |_, _, cx| {
        cx.clear_key_bindings();
        let settings = Settings {
            terminal_passthrough_keys: vec!["ctrl-?".into()],
            ..Settings::default()
        };
        install_keybindings(&settings, cx);
        assert_eq!(runs("ctrl-?", "Terminal", cx), None);
        assert_eq!(runs("ctrl-?", "Workspace", cx).as_deref(), Some("ShowKeys"));
    });
}
