use std::ffi::OsStr;
use std::fs::{File, OpenOptions};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::path::Path;
use windows::Wdk::Foundation::OBJECT_ATTRIBUTES;
use windows::Wdk::Storage::FileSystem::{
    FILE_OPEN_REPARSE_POINT, FILE_RESERVE_OPFILTER, FileIsRemoteDeviceInformation, NtOpenFile,
    NtQueryInformationFile,
};
use windows::Win32::Foundation::{HANDLE, UNICODE_STRING};
use windows::Win32::Storage::FileSystem::{
    FILE_FLAG_BACKUP_SEMANTICS, FILE_READ_ATTRIBUTES, GetVolumeInformationByHandleW,
};
use windows::Win32::System::IO::IO_STATUS_BLOCK;
use windows::core::PWSTR;

pub(super) fn open_directory(path: &Path) -> Option<File> {
    let dir = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES.0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0)
        .open(path)
        .ok()?;
    local_ntfs(&dir).then_some(dir)
}

fn local_ntfs(file: &File) -> bool {
    const FILE_SUPPORTS_OPEN_BY_FILE_ID: u32 = 0x0100_0000;
    const FILE_SUPPORTS_USN_JOURNAL: u32 = 0x0200_0000;
    const REQUIRED_FLAGS: u32 = FILE_SUPPORTS_OPEN_BY_FILE_ID | FILE_SUPPORTS_USN_JOURNAL;
    let handle = HANDLE(file.as_raw_handle() as isize);
    let mut remote = 1u8;
    let mut name = [0u16; 32];
    let mut flags = 0;
    // SAFETY: The handle and output buffers remain valid for both synchronous queries.
    unsafe {
        NtQueryInformationFile(
            handle,
            &mut IO_STATUS_BLOCK::default(),
            (&raw mut remote).cast(),
            size_of_val(&remote) as u32,
            FileIsRemoteDeviceInformation,
        )
        .0 == 0
            && remote == 0
            && GetVolumeInformationByHandleW(
                handle,
                None,
                None,
                None,
                Some(&mut flags),
                Some(&mut name),
            )
            .is_ok()
            && flags & REQUIRED_FLAGS == REQUIRED_FLAGS
            && name.starts_with(&[b'N' as u16, b'T' as u16, b'F' as u16, b'S' as u16, 0])
    }
}

/// NTFS refuses the filter-oplock reservation when the file is already open.
/// Close a successful attributes-only open immediately. Never take an oplock.
pub(super) fn unopened(directory: &File, name: &OsStr) -> bool {
    // The caller supplies a canonical UUID.lock from the directory listing.
    let mut wide: Vec<u16> = name.encode_wide().collect();
    let Ok(bytes) = u16::try_from(size_of_val(wide.as_slice())) else {
        return false;
    };
    let name = UNICODE_STRING {
        Length: bytes,
        MaximumLength: bytes,
        Buffer: PWSTR(wide.as_mut_ptr()),
    };
    let attributes = OBJECT_ATTRIBUTES {
        Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: HANDLE(directory.as_raw_handle() as isize),
        ObjectName: &name,
        ..Default::default()
    };
    let mut file = HANDLE::default();
    // SAFETY: The name, directory, and output pointers are valid for the open.
    // A successful call returns a new handle which we own and close exactly once.
    unsafe {
        let status = NtOpenFile(
            &mut file,
            FILE_READ_ATTRIBUTES.0,
            &attributes,
            &mut IO_STATUS_BLOCK::default(),
            super::SHARE_READ_WRITE_DELETE,
            (FILE_RESERVE_OPFILTER | FILE_OPEN_REPARSE_POINT).0,
        );
        if status.0 != 0 {
            return false;
        }
        drop(File::from_raw_handle(file.0 as _));
    }
    true
}
