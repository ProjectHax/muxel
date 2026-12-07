use muxel_core::Instance;
use std::collections::{HashMap, HashSet, hash_map::Entry};
use std::fs::{self, OpenOptions};
use std::io;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use uuid::Uuid;
use windows::Wdk::Storage::FileSystem::{
    FileProcessIdsUsingFileInformation, NtQueryInformationFile,
};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::IO::IO_STATUS_BLOCK;

mod presence_prefilter;

pub(super) fn saved_conversation_available(instance: &Instance) -> Option<bool> {
    let home = super::home_dir()?;
    let id = Uuid::parse_str(instance.session_id.as_deref()?).ok()?;
    let path = conversation_path(&home, id);
    if instance.session_path.as_ref() != Some(&path) {
        return None;
    }
    match conversation_exists(&path) {
        Ok(true) => Some(true),
        // A missing store is inconclusive (the profile may be unavailable).
        Ok(false) if path.parent()?.is_dir() => Some(false),
        _ => None,
    }
}

fn store(home: &Path) -> PathBuf {
    home.join(".gemini/antigravity-cli")
}

pub(super) fn conversation_path(home: &Path, id: Uuid) -> PathBuf {
    store(home).join("conversations").join(format!("{id}.db"))
}

pub(super) fn conversation_exists(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(info) if info.is_file() && info.file_attributes() & REPARSE_POINT == 0 => {
            Ok(info.len() > 0)
        }
        Ok(_) => Err(io::Error::other(
            "conversation database is not a regular file",
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

const REPARSE_POINT: u32 = 0x400;
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
const SHARE_READ_WRITE_DELETE: u32 = 0x7;
#[cfg(test)]
thread_local! {
    static OWNER_QUERIES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// An empty presence file can remain indefinitely after release. Query its
/// current holders. The zero-access handle does not itself count as a holder.
/// Recorded on Windows 11 x64 build 26300 with Antigravity CLI 1.5.13.
fn presence_owners(path: &Path, response: &mut [usize; 128]) -> io::Result<usize> {
    let file = OpenOptions::new()
        .access_mode(0)
        .share_mode(SHARE_READ_WRITE_DELETE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    #[cfg(test)]
    OWNER_QUERIES.set(OWNER_QUERIES.get() + 1);
    // ULONG count, pointer-aligned ULONG_PTR array. Oversize/unsupported
    // replies fail closed. This operation requires no elevation.
    // SAFETY: The owned file handle and sized, aligned buffers outlive this
    // synchronous query. Nothing from the buffers is used on an error.
    let status = unsafe {
        NtQueryInformationFile(
            HANDLE(file.as_raw_handle() as isize),
            &mut IO_STATUS_BLOCK::default(),
            response.as_mut_ptr().cast(),
            size_of_val(response) as u32,
            FileProcessIdsUsingFileInformation,
        )
    };
    if status.0 != 0 {
        return Err(io::Error::other(format!(
            "presence owner query returned {:#x}",
            status.0
        )));
    }
    let count = response[0] as u32 as usize;
    if count >= response.len() {
        return Err(io::Error::other("invalid presence owner count"));
    }
    Ok(count)
}

pub(super) fn holds_conversation(home: &Path, pid: u32, id: Uuid) -> bool {
    let lock = store(home).join("presence").join(format!("{id}.lock"));
    let mut response = [0; 128];
    fs::symlink_metadata(&lock).is_ok_and(|meta| {
        meta.is_file() && meta.len() == 0 && meta.file_attributes() & REPARSE_POINT == 0
    }) && presence_owners(&lock, &mut response)
        .is_ok_and(|count| count == 1 && response[1] == pid as usize)
}

/// Index one presence scan by the direct PTY children we actually launched.
/// A process holding more than one presence lock has no proven current UUID.
pub(super) fn active_conversations(
    home: &Path,
    children: &HashSet<u32>,
) -> io::Result<HashMap<u32, (Uuid, PathBuf)>> {
    let mut active = HashMap::new();
    if children.is_empty() {
        return Ok(active);
    }
    let presence = store(home).join("presence");
    let entries = match fs::read_dir(&presence) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(active),
        Err(error) => return Err(error),
    };
    let local = presence_prefilter::open_directory(&presence);
    let mut found = HashMap::new();
    let mut response = [0; 128];
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        let Some(stem) = name.to_str().and_then(|name| name.strip_suffix(".lock")) else {
            continue;
        };
        let Ok(id) = Uuid::parse_str(stem) else {
            continue;
        };
        if id.to_string() != stem {
            continue;
        }
        let metadata = match entry.metadata() {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        if !metadata.is_file()
            || metadata.len() != 0
            || metadata.file_attributes() & REPARSE_POINT != 0
        {
            continue;
        }
        if local
            .as_ref()
            .is_some_and(|dir| presence_prefilter::unopened(dir, &name))
        {
            continue;
        }
        let count = match presence_owners(&entry.path(), &mut response) {
            Ok(count) => count,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        for owner in response[1..count + 1]
            .iter()
            .filter_map(|owner| u32::try_from(*owner).ok())
        {
            if !children.contains(&owner) {
                continue;
            }
            match found.entry(owner) {
                Entry::Vacant(slot) => {
                    slot.insert((count == 1).then_some(id));
                }
                Entry::Occupied(mut slot) => {
                    slot.insert(None);
                }
            }
        }
    }
    for (pid, id) in found.into_iter().filter_map(|(pid, id)| Some((pid, id?))) {
        let path = conversation_path(home, id);
        if conversation_exists(&path)? && holds_conversation(home, pid, id) {
            active.insert(pid, (id, path));
        }
    }
    Ok(active)
}

#[cfg(test)]
mod tests {
    use super::{
        OWNER_QUERIES, active_conversations, conversation_path, holds_conversation,
        presence_prefilter, store,
    };
    use std::collections::{HashMap, HashSet};
    use std::io::{Read, Write};
    use std::os::windows::io::AsRawHandle;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Stdio};
    use std::time::{Duration, Instant};
    use std::{fs, io, thread};
    use uuid::Uuid;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::LockFile;

    struct TempHome(PathBuf);

    impl Drop for TempHome {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    struct LockChild(Child);

    impl LockChild {
        fn wait_until_ready(&mut self, marker: &Path) {
            let deadline = Instant::now() + Duration::from_secs(30);
            while !marker.try_exists().unwrap() {
                assert_eq!(self.0.try_wait().unwrap(), None, "lock child exited early");
                assert!(
                    Instant::now() < deadline,
                    "lock child did not create {marker:?}"
                );
                thread::sleep(Duration::from_millis(10));
            }
        }
    }

    impl Drop for LockChild {
        fn drop(&mut self) {
            if self.0.try_wait().ok().flatten().is_none() {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
    }

    #[test]
    fn antigravity_presence_tracks_only_the_current_owned_lock() {
        const CHILD_HOME: &str = "MUXEL_TEST_ANTIGRAVITY_PRESENCE_HOME";
        let first = Uuid::from_u128(1);
        let second = Uuid::from_u128(2);
        let lock_path =
            |home: &Path, id: Uuid| store(home).join("presence").join(format!("{id}.lock"));
        if let Some(home) = std::env::var_os(CHILD_HOME).map(PathBuf::from) {
            let open_lock_file = |id| {
                fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(lock_path(&home, id))
                    .unwrap()
            };
            let locked = open_lock_file(first);
            // SAFETY: The synchronous file handle stays open until the child exits.
            unsafe { LockFile(HANDLE(locked.as_raw_handle() as isize), 0, 0, 1, 0) }.unwrap();
            fs::write(home.join("locked"), []).unwrap();
            let mut input = io::stdin().lock();
            let mut command = [0];
            input.read_exact(&mut command).unwrap();
            let _open_only = open_lock_file(second);
            fs::write(home.join("opened"), []).unwrap();
            assert_eq!(input.read(&mut command).unwrap(), 0);
            return;
        }

        let path = std::env::temp_dir().join(format!("muxel-antigravity-{}", Uuid::new_v4()));
        fs::create_dir(&path).unwrap();
        let root = TempHome(path);
        let home = &root.0;
        let presence = store(home).join("presence");
        fs::create_dir_all(&presence).unwrap();
        fs::create_dir_all(store(home).join("conversations")).unwrap();
        for id in [first, second] {
            fs::write(lock_path(home, id), []).unwrap();
        }
        let database = conversation_path(home, first);
        fs::write(&database, b"fixture").unwrap();
        let prefilter_enabled = presence_prefilter::open_directory(&presence).is_some();
        if !prefilter_enabled {
            assert!(
                std::env::var_os("CI").is_none(),
                "Windows CI must exercise the Antigravity presence prefilter on local NTFS"
            );
            let _ = writeln!(
                io::stderr().lock(),
                "Skipping owner-query counts: the fixture directory does not support the NTFS prefilter"
            );
        }

        let mut child = LockChild(
            Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "app::antigravity::tests::antigravity_presence_tracks_only_the_current_owned_lock",
                    "--nocapture",
                ])
                .env(CHILD_HOME, home)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .spawn()
                .unwrap(),
        );
        child.wait_until_ready(&home.join("locked"));
        let pid = child.0.id();
        let children = HashSet::from([pid]);
        let scan = |expected_queries| {
            OWNER_QUERIES.set(0);
            let observed = active_conversations(home, &children).unwrap();
            if prefilter_enabled {
                assert_eq!(OWNER_QUERIES.get(), expected_queries);
            }
            observed
        };
        assert_eq!(scan(2), HashMap::from([(pid, (first, database))]));
        assert!(holds_conversation(home, pid, first));
        assert!(
            active_conversations(home, &HashSet::from([std::process::id()]))
                .unwrap()
                .is_empty()
        );

        child.0.stdin.as_mut().unwrap().write_all(&[1]).unwrap();
        child.wait_until_ready(&home.join("opened"));
        assert!(scan(2).is_empty());

        assert!(child.0.wait().unwrap().success());
        assert!(lock_path(home, first).exists());
        assert!(lock_path(home, second).exists());
        assert!(scan(0).is_empty());
        assert!(!holds_conversation(home, pid, first));
    }
}
