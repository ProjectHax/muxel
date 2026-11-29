//! The replacement starts before its predecessor quits. Wait for the old
//! workspace lock before publishing a control endpoint or opening a window.

use std::ffi::OsString;
use uuid::Uuid;

const FLAG: &str = "--after-restart";

pub(crate) fn args_for(workspace: Option<Uuid>, root: Option<OsString>) -> Vec<OsString> {
    let mut args = Vec::new();
    if let Some(id) = workspace {
        args.extend([FLAG.into(), id.to_string().into()]);
    }
    // macOS starts the bundle through Launch Services. Pass the profile as
    // an argument so both processes look for the same lock.
    if let Some(root) = root.filter(|root| !root.is_empty()) {
        args.extend(["--user-data-dir".into(), root]);
    }
    args
}

/// Only a leading flag belongs to the updater. In particular, a ctl send
/// may contain the same words as literal pane input.
pub(crate) fn take(args: &mut Vec<OsString>) -> Option<Uuid> {
    if args.first().is_none_or(|arg| arg != FLAG) {
        return None;
    }
    let workspace = args
        .get(1)
        .and_then(|arg| arg.to_str())
        .and_then(|arg| arg.parse().ok());
    let count = if workspace.is_some() { 2 } else { 1 };
    args.drain(..count);
    workspace
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_leading_handoff_supplies_a_workspace() {
        let id = Uuid::new_v4();
        let root = OsString::from("test profile");
        let mut args = args_for(Some(id), Some(root.clone()));
        assert_eq!(take(&mut args), Some(id));
        assert_eq!(args, [OsString::from("--user-data-dir"), root]);
        assert!(args_for(None, None).is_empty());

        let ctl = ["ctl", "send", "pane", FLAG, &id.to_string()].map(OsString::from);
        let mut args = ctl.to_vec();
        assert_eq!(take(&mut args), None);
        assert_eq!(args, ctl);
        let mut help = [FLAG, "--help"].map(OsString::from).to_vec();
        assert_eq!(take(&mut help), None);
        assert_eq!(help, [OsString::from("--help")]);
        let mut bad = [FLAG, "bad-id", "--help"].map(OsString::from).to_vec();
        assert_eq!(take(&mut bad), None);
        assert_eq!(bad, ["bad-id", "--help"].map(OsString::from));
    }
}
