use super::*;
use std::os::windows::{ffi::OsStrExt, fs::OpenOptionsExt, io::AsRawHandle};
use windows_sys::Win32::Storage::FileSystem::*;

fn unavailable(error: io::Error) -> FsRestriction {
    FsRestriction::Unavailable(error.to_string())
}

pub(super) fn lstat_raw(path: &Path) -> Result<FileStat, FsRestriction> {
    // Metadata only, including directories and the reparse point itself.
    let file = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
        .map_err(unavailable)?;
    fstat_file(&file)
}

pub(super) fn open_no_follow(path: &Path) -> Result<File, FsRestriction> {
    OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .map_err(unavailable)
}

pub(super) fn fstat_file(file: &File) -> Result<FileStat, FsRestriction> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    let mut basic = FILE_BASIC_INFO::default();
    // Both queries use the same live handle so path changes cannot mix identities.
    unsafe {
        if GetFileInformationByHandle(file.as_raw_handle(), &mut info) == 0
            || GetFileInformationByHandleEx(
                file.as_raw_handle(),
                FileBasicInfo,
                (&raw mut basic).cast(),
                size_of::<FILE_BASIC_INFO>() as u32,
            ) == 0
        {
            return Err(unavailable(io::Error::last_os_error()));
        }
    }
    let timestamp = |ticks: i64| {
        (
            ticks.div_euclid(10_000_000) - 11_644_473_600,
            ticks.rem_euclid(10_000_000) * 100,
        )
    };
    let (mtime_sec, mtime_nsec) = timestamp(basic.LastWriteTime);
    let (ctime_sec, ctime_nsec) = timestamp(basic.ChangeTime);
    let flags = info.dwFileAttributes;
    let is_dir = flags & FILE_ATTRIBUTE_DIRECTORY != 0;
    let is_symlink = flags & FILE_ATTRIBUTE_REPARSE_POINT != 0;
    Ok(FileStat {
        identity: FileIdentity {
            dev: info.dwVolumeSerialNumber.into(),
            ino: (info.nFileIndexHigh as u64) << 32 | info.nFileIndexLow as u64,
        },
        size: (info.nFileSizeHigh as u64) << 32 | info.nFileSizeLow as u64,
        mtime_sec,
        mtime_nsec,
        ctime_sec,
        ctime_nsec,
        mode: 0,
        uid: 0,
        gid: 0,
        nlink: info.nNumberOfLinks.into(),
        flags,
        is_dir,
        is_symlink,
        is_regular: !is_dir && !is_symlink && flags & FILE_ATTRIBUTE_DEVICE == 0,
        is_dataless: flags
            & (FILE_ATTRIBUTE_OFFLINE
                | FILE_ATTRIBUTE_RECALL_ON_OPEN
                | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS)
            != 0,
    })
}

pub(super) fn coordinated_replace<P>(
    target: &Path,
    temp_path: &Path,
    snapshot: &FileSnapshot,
    new_tag_bytes: &[u8],
    new_full_sha256: &str,
    post_replace_verify: &P,
) -> Result<(FileSnapshot, crate::tags::ScannedFile), ReplaceError>
where
    P: Fn(&Path, &crate::tags::ScannedFile) -> Result<(), String>,
{
    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    let backup = parent.join(make_backup_item_name(parent));
    let wide = |path: &Path| {
        path.as_os_str()
            .encode_wide()
            .chain([0])
            .collect::<Vec<_>>()
    };
    let dst = wide(target);
    let src = wide(temp_path);
    let bak = wide(&backup);
    let replacement = check_file_allowed(temp_path)
        .map_err(|r| ReplaceError::Unavailable(r.message_ru()))?
        .identity;
    let mut original =
        open_readonly_guarded(target).map_err(|r| ReplaceError::Unavailable(r.message_ru()))?;
    if original.stat.identity != snapshot.identity
        || hash_open_file(&mut original.file)
            .map_err(|r| ReplaceError::Unavailable(r.message_ru()))?
            .1
            != snapshot.full_sha256
        || original.verify_version(target, &original.stat).is_err()
    {
        return Err(ReplaceError::ExternallyModified);
    }
    drop(original);

    // Keep Windows metadata merging enabled. Never fall back to delete + rename.
    if unsafe {
        ReplaceFileW(
            dst.as_ptr(),
            src.as_ptr(),
            bak.as_ptr(),
            0,
            std::ptr::null(),
            std::ptr::null(),
        )
    } == 0
    {
        let error = io::Error::last_os_error();
        if backup.exists() {
            if !target.exists() && std::fs::rename(&backup, target).is_ok() {
                return Err(ReplaceError::Io(error.to_string()));
            }
            return Err(ReplaceError::Io(format!(
                "{error}. Резервная копия: {}",
                backup.display()
            )));
        }
        return Err(ReplaceError::Io(error.to_string()));
    }
    let result = if verify_original_intact(&backup, snapshot.size, &snapshot.full_sha256) {
        verify_and_rescan_live_replaced(
            target,
            replacement,
            new_tag_bytes.len() as u64,
            snapshot.preserved_len,
            &snapshot.preserved_sha256,
            new_full_sha256,
            post_replace_verify,
        )
    } else {
        Err(ReplaceError::ExternallyModified)
    };
    if let Err(error) = &result {
        if !lstat_raw(target).is_ok_and(|st| st.identity == replacement)
            || std::fs::rename(&backup, target).is_err()
        {
            return Err(ReplaceError::Io(format!(
                "{error}. Не удалось восстановить оригинал. Резервная копия: {}",
                backup.display()
            )));
        }
    } else {
        let _ = remove_own_staging_file(&backup);
    }
    result
}
