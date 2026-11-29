//! A Unix shell is quiet only when no child process shares its session,
//! including jobs running behind its prompt. A child that started a session of
//! its own runs on another terminal (zsh's zpty worker, used by zsh-async
//! prompts), so it doesn't count. Failure to inspect children never proves idle.

use std::path::{Path, PathBuf};

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ProcessIdentity {
    executable: PathBuf,
    #[cfg(target_os = "linux")]
    started_at: u64,
    #[cfg(target_os = "macos")]
    started_at: (u64, u64),
}

impl ProcessIdentity {
    pub(crate) fn capture(pid: u32, expected: &Path) -> Option<Self> {
        let pid = libc::pid_t::try_from(pid).ok().filter(|pid| *pid > 0)?;
        // The PTY's pre-exec cleanup can release the spawn handshake before
        // the target image is ready. Record the known launch path, not the
        // image observed during that transition. is_shell reads the live image.
        #[cfg(target_os = "linux")]
        let started_at = linux::birth_time(Path::new("/proc"), pid).ok()?;
        #[cfg(target_os = "macos")]
        let started_at = mac_birth_time(pid)?;
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        let _ = pid;
        Some(Self {
            executable: expected.to_owned(),
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            started_at,
        })
    }

    /// `None` for a missing or recycled PID. The original process may exec
    /// another shell, or replace itself with a foreground command.
    pub(crate) fn is_shell(&self, pid: u32) -> Option<bool> {
        let live = Self::read(pid)?;
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if live.started_at != self.started_at {
            return None;
        }
        Some(
            live.executable == self.executable
            || is_interactive_shell(&live.executable)
            // proc_pidpath can report a path that differs only by links or
            // firmlinks. Touch the filesystem only when the cheap match fails.
            || (cfg!(target_os = "macos")
                && std::fs::canonicalize(&live.executable)
                    .is_ok_and(|executable| executable == self.executable)),
        )
    }

    fn read(pid: u32) -> Option<Self> {
        let pid = libc::pid_t::try_from(pid).ok().filter(|pid| *pid > 0)?;
        #[cfg(target_os = "linux")]
        {
            linux::identity(Path::new("/proc"), pid).ok()
        }
        #[cfg(target_os = "macos")]
        {
            use std::os::unix::ffi::OsStrExt;
            let started_at = mac_birth_time(pid)?;
            let mut path = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
            // SAFETY: path is a writable buffer of exactly the supplied size.
            if unsafe { libc::proc_pidpath(pid, path.as_mut_ptr().cast(), path.len() as u32) } <= 0
            {
                return None;
            }
            let path = std::ffi::CStr::from_bytes_until_nul(&path).ok()?;
            let executable = PathBuf::from(std::ffi::OsStr::from_bytes(path.to_bytes()));
            (mac_birth_time(pid) == Some(started_at)).then_some(Self {
                executable,
                started_at,
            })
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            let _ = pid;
            None
        }
    }
}

#[cfg(target_os = "macos")]
fn mac_birth_time(pid: libc::pid_t) -> Option<(u64, u64)> {
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::uninit();
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    // SAFETY: the buffer is aligned and sized for PROC_PIDTBSDINFO.
    let read = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        )
    };
    if read != size {
        return None;
    }
    // SAFETY: libproc returned the complete structure.
    let info = unsafe { info.assume_init() };
    Some((info.pbi_start_tvsec, info.pbi_start_tvusec))
}

/// Shells that wait at a prompt the way the launched one did, by file name.
const INTERACTIVE_SHELLS: &[&str] = &[
    "bash", "zsh", "fish", "sh", "dash", "ksh", "mksh", "oksh", "loksh", "yash", "tcsh", "csh",
    "nu", "elvish", "xonsh", "pwsh",
];

fn is_interactive_shell(executable: &Path) -> bool {
    executable
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| INTERACTIVE_SHELLS.contains(&name))
}

/// Whether a child of `pid` shares the shell's session. An incomplete
/// process read can prove neither a child nor a childless shell.
pub(crate) fn shell_has_session_children(pid: u32) -> Option<bool> {
    let pid = libc::pid_t::try_from(pid).ok().filter(|pid| *pid > 0)?;

    #[cfg(target_os = "linux")]
    {
        linux::has_no_session_children(std::path::Path::new("/proc"), pid)
            .ok()
            .map(|childless| !childless)
    }
    #[cfg(target_os = "macos")]
    {
        // SAFETY: getsid only reads a process's session id.
        let session = unsafe { libc::getsid(pid) };
        if session < 0 {
            return None;
        }
        // A full buffer can miss some children.
        let mut children: [libc::pid_t; 64] = [0; 64];
        // libproc maps some errors to a zero count, so clear and read errno
        // on this thread around the call to distinguish failure from no child.
        // SAFETY: __error points to this thread's errno; children is a
        // writable, aligned pid_t array and the size passed is exactly its own.
        let (count, error) = unsafe {
            *libc::__error() = 0;
            let count = libc::proc_listchildpids(
                pid,
                children.as_mut_ptr().cast(),
                std::mem::size_of_val(&children) as libc::c_int,
            );
            (count, *libc::__error())
        };
        let count = usize::try_from(count).ok()?;
        if error != 0 || count > children.len() {
            return None;
        }
        let mut complete = count < children.len();
        for &child in &children[..count] {
            // SAFETY: getsid only reads a process's session id.
            let child_session = unsafe { libc::getsid(child) };
            if child_session == session {
                return Some(true);
            }
            complete &= child_session >= 0;
        }
        complete.then_some(false)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = pid;
        None
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use super::ProcessIdentity;
    use std::fs;
    use std::io::{self, ErrorKind};
    use std::path::{Path, PathBuf};

    pub(super) fn identity(proc: &Path, pid: libc::pid_t) -> io::Result<ProcessIdentity> {
        let process = proc.join(pid.to_string());
        let started_at = birth_time(proc, pid)?;
        // The kernel already reports the resolved path, so no filesystem
        // walk is needed (a hung network mount must not block a close). A
        // package upgrade that replaced the binary leaves it marked deleted;
        // the start time below still pins the process.
        let executable = without_deleted_marker(fs::read_link(process.join("exe"))?);
        // A reused pid must not combine the previous process's start time
        // with the new process's executable.
        if birth_time(proc, pid)? != started_at {
            return Err(invalid_process());
        }
        Ok(ProcessIdentity {
            executable,
            started_at,
        })
    }

    fn without_deleted_marker(path: PathBuf) -> PathBuf {
        use std::os::unix::ffi::{OsStrExt, OsStringExt};
        let bytes = path.as_os_str().as_bytes();
        match bytes.strip_suffix(b" (deleted)") {
            Some(kept) => PathBuf::from(std::ffi::OsString::from_vec(kept.to_vec())),
            None => path,
        }
    }

    pub(super) fn birth_time(proc: &Path, pid: libc::pid_t) -> io::Result<u64> {
        start_time(&fs::read(proc.join(pid.to_string()).join("stat"))?)
    }

    fn children_interface_missing(proc: &Path) -> io::Result<bool> {
        let task = proc.join(format!("self/task/{}", std::process::id()));
        match fs::read(task.join("children")) {
            Ok(_) => Ok(false),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(fs::metadata(task)?.is_dir()),
            Err(error) => Err(error),
        }
    }

    fn complete_visibility(proc: &Path) -> io::Result<bool> {
        let mounts = fs::read(proc.join("self/mountinfo"))?;
        let mut found = false;
        for line in mounts
            .split(|byte| *byte == b'\n')
            .filter(|line| !line.is_empty())
        {
            let separator = line
                .windows(3)
                .position(|part| part == b" - ")
                .ok_or_else(invalid_process)?;
            let mut mount = fields(&line[..separator]);
            let root = mount.nth(3).ok_or_else(invalid_process)?;
            if mount.next().ok_or_else(invalid_process)? != b"/proc" {
                continue;
            }
            let options = mount.next().ok_or_else(invalid_process)?;
            let mut filesystem = fields(&line[separator + 3..]);
            let kind = filesystem.next().ok_or_else(invalid_process)?;
            filesystem.next().ok_or_else(invalid_process)?;
            let super_options = filesystem.next().ok_or_else(invalid_process)?;
            if root != b"/"
                || kind != b"proc"
                || !unrestricted(options)
                || !unrestricted(super_options)
            {
                return Ok(false);
            }
            found = true;
        }
        Ok(found)
    }

    fn unrestricted(options: &[u8]) -> bool {
        options.split(|byte| *byte == b',').all(|option| {
            !option.starts_with(b"pidns=")
                && (!option.starts_with(b"hidepid")
                    || matches!(option, b"hidepid=0" | b"hidepid=off"))
        })
    }

    pub(super) fn has_no_session_children(proc: &Path, pid: libc::pid_t) -> io::Result<bool> {
        let session = session_id(&fs::read(proc.join(pid.to_string()).join("stat"))?)?;
        let mut saw_task = false;
        for task in fs::read_dir(proc.join(pid.to_string()).join("task"))? {
            let children = match fs::read(task?.path().join("children")) {
                // Fall back only for a missing kernel interface. A child
                // vanishing while its session is inspected is an incomplete read.
                Err(error)
                    if error.kind() == ErrorKind::NotFound
                        && children_interface_missing(proc)?
                        && complete_visibility(proc)? =>
                {
                    return no_children_by_parent(proc, pid, session);
                }
                result => result?,
            };
            for child in fields(&children) {
                let child = std::str::from_utf8(child)
                    .ok()
                    .and_then(|child| child.parse::<libc::pid_t>().ok())
                    .ok_or_else(invalid_process)?;
                let stat = fs::read(proc.join(child.to_string()).join("stat"))?;
                if session_id(&stat)? == session {
                    return Ok(false);
                }
            }
            saw_task = true;
        }
        // An empty task directory does not establish a living shell.
        if !saw_task {
            return Err(invalid_process());
        }
        Ok(true)
    }

    pub(super) fn no_children_by_parent(
        proc: &Path,
        pid: libc::pid_t,
        session: libc::pid_t,
    ) -> io::Result<bool> {
        let mut saw_shell = false;
        for process in fs::read_dir(proc)? {
            let process = process?;
            let Some(process_pid) = process
                .file_name()
                .to_str()
                .and_then(|name| name.parse::<libc::pid_t>().ok())
            else {
                continue;
            };
            let stat = fs::read(process.path().join("stat"))?;
            if parent_pid(&stat)? == pid && session_id(&stat)? == session {
                return Ok(false);
            }
            saw_shell |= process_pid == pid;
        }
        if !saw_shell {
            return Err(invalid_process());
        }
        Ok(true)
    }

    fn parent_pid(stat: &[u8]) -> io::Result<libc::pid_t> {
        // comm is parenthesized and can contain spaces, ')' and non-UTF8.
        // The fields after its final ')' start with state, then parent pid.
        std::str::from_utf8(stat_field(stat, 1)?)
            .ok()
            .and_then(|parent| parent.parse().ok())
            .ok_or_else(invalid_process)
    }

    fn session_id(stat: &[u8]) -> io::Result<libc::pid_t> {
        // Field 6: state, parent pid, process group, then session.
        std::str::from_utf8(stat_field(stat, 3)?)
            .ok()
            .and_then(|session| session.parse().ok())
            .ok_or_else(invalid_process)
    }

    fn start_time(stat: &[u8]) -> io::Result<u64> {
        // Field 22; state is the first field after comm (field 3).
        std::str::from_utf8(stat_field(stat, 19)?)
            .ok()
            .and_then(|started| started.parse().ok())
            .ok_or_else(invalid_process)
    }

    fn stat_field(stat: &[u8], index: usize) -> io::Result<&[u8]> {
        let end = stat
            .iter()
            .rposition(|&byte| byte == b')')
            .ok_or_else(invalid_process)?;
        fields(&stat[end + 1..])
            .nth(index)
            .ok_or_else(invalid_process)
    }

    fn fields(bytes: &[u8]) -> impl Iterator<Item = &[u8]> {
        bytes
            .split(|byte| byte.is_ascii_whitespace())
            .filter(|field| !field.is_empty())
    }

    fn invalid_process() -> io::Error {
        io::Error::new(ErrorKind::InvalidData, "incomplete process information")
    }

    #[cfg(test)]
    mod tests {
        use super::{
            has_no_session_children, parent_pid, session_id, start_time, without_deleted_marker,
        };
        use std::fs;
        use std::path::PathBuf;

        struct Proc(PathBuf);

        impl Proc {
            fn new() -> Self {
                let root =
                    std::env::temp_dir().join(format!("muxel-proc-{}", uuid::Uuid::new_v4()));
                fs::create_dir_all(root.join("40/task/40")).unwrap();
                fs::create_dir_all(root.join(format!("self/task/{}", std::process::id()))).unwrap();
                fs::write(root.join("40/stat"), b"40 (bash) S 1 40 40").unwrap();
                let proc = Self(root);
                proc.mount_options("rw");
                proc
            }

            fn write(&self, path: &str, content: &[u8]) {
                let path = self.0.join(path);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, content).unwrap();
            }

            fn mount_options(&self, options: &str) {
                self.write(
                    "self/mountinfo",
                    format!("1 0 0:1 / /proc rw - proc proc {options}\n").as_bytes(),
                );
            }
        }

        impl Drop for Proc {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }

        #[test]
        fn an_upgraded_binary_keeps_its_path() {
            assert_eq!(
                without_deleted_marker(PathBuf::from("/usr/bin/zsh (deleted)")),
                PathBuf::from("/usr/bin/zsh")
            );
            assert_eq!(
                without_deleted_marker(PathBuf::from("/usr/bin/zsh")),
                PathBuf::from("/usr/bin/zsh")
            );
        }

        #[test]
        fn children_of_every_shell_thread_count() {
            let proc = Proc::new();
            proc.write("40/task/40/children", b"");
            proc.write("40/task/41/children", b"51 ");
            proc.write("51/stat", b"51 (sleep) S 40 51 40");
            assert!(!has_no_session_children(&proc.0, 40).unwrap());
        }

        #[test]
        fn only_children_in_the_shells_session_count() {
            let proc = Proc::new();
            // zsh's zpty worker: the shell's child, in a session of its own.
            proc.write("40/task/40/children", b"51");
            proc.write("51/stat", b"51 (zsh) S 40 51 51");
            assert!(has_no_session_children(&proc.0, 40).unwrap());
            // A background job stays in the shell's session.
            proc.write("40/task/40/children", b"51 52");
            proc.write("52/stat", b"52 (sleep) S 40 52 40");
            assert!(!has_no_session_children(&proc.0, 40).unwrap());
            // An unreadable child's session doesn't prove work or idleness.
            proc.write("40/task/40/children", b"51 53");
            assert!(has_no_session_children(&proc.0, 40).is_err());
        }

        #[test]
        fn missing_children_files_fall_back_to_parent_pids() {
            for options in ["rw", "rw,hidepid=0", "rw,hidepid=off"] {
                let proc = Proc::new();
                proc.mount_options(options);
                proc.write("7/stat", b"7 (unrelated) S 1 7 7");
                assert!(has_no_session_children(&proc.0, 40).unwrap());
                proc.write("52/stat", b"52 (zsh) S 40 52 52");
                assert!(has_no_session_children(&proc.0, 40).unwrap());
                proc.write("51/stat", b"51 (sleep) S 40 51 40");
                assert!(!has_no_session_children(&proc.0, 40).unwrap());
                fs::remove_dir_all(proc.0.join("51")).unwrap();
                assert!(has_no_session_children(&proc.0, 40).unwrap());
            }
        }

        #[test]
        fn failed_reads_cannot_prove_idle() {
            let proc = Proc::new();
            // A directory in place of a file causes a read error even as root.
            fs::create_dir(proc.0.join("40/task/40/children")).unwrap();
            assert!(has_no_session_children(&proc.0, 40).is_err());
            fs::remove_dir(proc.0.join("40/task/40/children")).unwrap();
            proc.write("7/stat", b"unreadable parent fields");
            assert!(has_no_session_children(&proc.0, 40).is_err());
            fs::remove_dir_all(proc.0.join("7")).unwrap();
            assert!(!has_no_session_children(&proc.0, 99).unwrap_or(false));
        }

        #[test]
        fn stat_names_do_not_shift_parent_fields() {
            assert_eq!(parent_pid(b"51 (a name ) with \xff) S 40 51").unwrap(), 40);
            assert!(parent_pid(b"51 (no parent) S").is_err());
            assert_eq!(
                start_time(
                    b"40 (a name) S 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 987654321 23"
                )
                .unwrap(),
                987654321
            );
            assert!(start_time(b"40 (no start time) S 1").is_err());
            assert_eq!(session_id(b"51 (a ) name) S 40 51 52").unwrap(), 52);
            assert!(session_id(b"51 (no session) S 40 51").is_err());
        }

        #[test]
        fn hidden_processes_cannot_be_treated_as_absent_children() {
            for options in [
                "rw,hidepid=1",
                "rw,hidepid=2",
                "rw,hidepid=4",
                "rw,hidepid=invisible",
                "rw,pidns=123",
            ] {
                let proc = Proc::new();
                // Only the shell is visible. A restricted proc mount can omit
                // a live child without producing a read error for that child.
                proc.mount_options(options);
                assert!(
                    !has_no_session_children(&proc.0, 40).unwrap_or(false),
                    "{options}"
                );
            }
        }

        #[test]
        fn fallback_needs_readable_mount_information() {
            let proc = Proc::new();
            for mountinfo in [
                b"".as_slice(),
                b"unreadable mount fields",
                b"1 0 0:1 /40 /proc rw - proc proc rw\n",
                b"1 0 0:1 / /somewhere-else rw - proc proc rw\n",
            ] {
                proc.write("self/mountinfo", mountinfo);
                assert!(!has_no_session_children(&proc.0, 40).unwrap_or(false));
            }
            fs::remove_file(proc.0.join("self/mountinfo")).unwrap();
            assert!(!has_no_session_children(&proc.0, 40).unwrap_or(false));
        }

        #[test]
        fn a_disappearing_task_does_not_select_the_fallback() {
            let proc = Proc::new();
            proc.write("40/task/40/children", b"");
            fs::create_dir_all(proc.0.join("40/task/41")).unwrap();
            proc.write(&format!("self/task/{}/children", std::process::id()), b"");
            assert!(!has_no_session_children(&proc.0, 40).unwrap_or(false));
        }

        #[test]
        fn a_disappearing_proc_entry_cannot_prove_idle() {
            let proc = Proc::new();
            fs::create_dir_all(proc.0.join("51")).unwrap();
            assert!(!has_no_session_children(&proc.0, 40).unwrap_or(false));
        }
    }
}
