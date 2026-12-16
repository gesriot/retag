//! macOS filesystem operations complying with T8:
//! - Non-materializing access (`IOPOL_MATERIALIZE_DATALESS_FILES_OFF`) with prior policy restoration
//! - `SF_DATALESS`, symlink, and `nlink > 1` checks prior to any content read or write
//! - `EDEADLK` handling without retrying with materialization
//! - Physical file identity `(dev, ino)` for deduplication
//! - Directory scanning without following symlink dirs or materializing dataless dirs
//! - Coordinated safe replacement on the same volume preserving macOS metadata
//!   (creation date, owner/group, POSIX mode, ACL, Finder tags, FinderInfo, Spotlight comments,
//!   quarantine, resource fork, user/app xattrs) while excluding storage/compression/cloud-provider xattrs.

use crate::encoding::{Sha256Hasher, bytes_to_hex};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::ffi::{CStr, CString, OsStr};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// Physical identity of a file on disk: device ID + inode number (T8 & add deduplication).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileIdentity {
    pub dev: u64,
    pub ino: u64,
}

/// Low-level file metadata obtained via `lstat` under non-materializing IO policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileStat {
    pub identity: FileIdentity,
    pub size: u64,
    pub mtime_sec: i64,
    pub mtime_nsec: i64,
    #[serde(default)]
    pub ctime_sec: i64,
    #[serde(default)]
    pub ctime_nsec: i64,
    pub mode: u32,
    pub nlink: u64,
    pub uid: u32,
    pub gid: u32,
    pub flags: u32,
    pub is_symlink: bool,
    pub is_dir: bool,
    pub is_regular: bool,
    pub is_dataless: bool,
}

/// Reason a file cannot be opened/processed under T8 filesystem restrictions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FsRestriction {
    Symlink,
    HardLinked { nlink: u64 },
    DatalessStub,
    NotRegularFile,
    ChangedDuringRead,
    Unavailable(String),
}

impl FsRestriction {
    pub fn message_ru(&self) -> String {
        match self {
            FsRestriction::Symlink => {
                "Символическая ссылка не поддерживается в первой версии (ссылка и цель не изменяются)"
                    .into()
            }
            FsRestriction::HardLinked { nlink } => format!(
                "Файл имеет жёсткие ссылки (nlink = {nlink}); запись запрещена, чтобы не разрывать связь имён"
            ),
            FsRestriction::DatalessStub => {
                "Облачная заглушка (файл не загружен локально). Скопируйте файл локально или загрузите через Finder / клиент облака и нажмите «Перечитать»."
                    .into()
            }
            FsRestriction::NotRegularFile => "Объект не является обычным файлом".into(),
            FsRestriction::ChangedDuringRead => {
                "Файл изменился на диске во время чтения контрольного снимка".into()
            }
            FsRestriction::Unavailable(msg) => format!("Файл недоступен: {msg}"),
        }
    }

    pub fn is_unsupported(&self) -> bool {
        matches!(
            self,
            FsRestriction::Symlink
                | FsRestriction::HardLinked { .. }
                | FsRestriction::DatalessStub
                | FsRestriction::NotRegularFile
        )
    }
}

/// Global monotonic sequence number for ordering reads, reloads, snapshots, and draft edits.
pub fn next_op_seq() -> u64 {
    static OP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    OP_SEQ.fetch_add(1, Ordering::AcqRel)
}

/// Control snapshot verifying exact content and identity of a file (T8).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileSnapshot {
    pub identity: FileIdentity,
    pub size: u64,
    pub mtime_sec: i64,
    pub mtime_nsec: i64,
    pub full_sha256: String,
    pub preserved_start: u64,
    pub preserved_len: u64,
    pub preserved_sha256: String,
    pub tag_regions_sha256: String,
    pub preserved_edges_sha256: String,
    #[serde(default)]
    pub read_seq: u64,
}

/// Errors returned by `safe_replace_file`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReplaceError {
    ExternallyModified,
    Unsupported(FsRestriction),
    Unavailable(String),
    VerificationFailed(String),
    MetadataError(String),
    Io(String),
}

impl std::fmt::Display for ReplaceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ReplaceError::ExternallyModified => {
                write!(f, "Файл был изменён вне редактора перед записью")
            }
            ReplaceError::Unsupported(r) => write!(f, "{}", r.message_ru()),
            ReplaceError::Unavailable(m) => write!(f, "Недоступен: {m}"),
            ReplaceError::VerificationFailed(m) => write!(f, "Ошибка проверки результата: {m}"),
            ReplaceError::MetadataError(m) => {
                write!(f, "Не удалось сохранить метаданные файла: {m}")
            }
            ReplaceError::Io(m) => write!(f, "Ошибка записи: {m}"),
        }
    }
}

// ============================================================================
// macOS non-materializing IO policy guard (Apple TN3150)
// ============================================================================

#[cfg(target_os = "macos")]
const SF_DATALESS: u32 = 0x4000_0000;
#[cfg(target_os = "macos")]
const IOPOL_TYPE_VFS_MATERIALIZE_DATALESS_FILES: libc::c_int = 3;
#[cfg(target_os = "macos")]
const IOPOL_SCOPE_THREAD: libc::c_int = 1;
#[cfg(target_os = "macos")]
const IOPOL_MATERIALIZE_DATALESS_FILES_OFF: libc::c_int = 1;

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn getiopolicy_np(iotype: libc::c_int, scope: libc::c_int) -> libc::c_int;
    fn setiopolicy_np(iotype: libc::c_int, scope: libc::c_int, policy: libc::c_int) -> libc::c_int;
}

/// RAII guard that disables VFS materialization of dataless cloud stubs on the current thread
/// and restores the previous thread policy on drop.
pub struct DatalessGuard {
    #[cfg(target_os = "macos")]
    prev_policy: Option<libc::c_int>,
}

impl DatalessGuard {
    pub fn enter() -> io::Result<Self> {
        #[cfg(target_os = "macos")]
        {
            let prev = unsafe {
                getiopolicy_np(IOPOL_TYPE_VFS_MATERIALIZE_DATALESS_FILES, IOPOL_SCOPE_THREAD)
            };
            if prev < 0 {
                return Err(io::Error::last_os_error());
            }
            let rc = unsafe {
                setiopolicy_np(
                    IOPOL_TYPE_VFS_MATERIALIZE_DATALESS_FILES,
                    IOPOL_SCOPE_THREAD,
                    IOPOL_MATERIALIZE_DATALESS_FILES_OFF,
                )
            };
            if rc != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(Self {
                prev_policy: Some(prev),
            })
        }
        #[cfg(not(target_os = "macos"))]
        {
            Ok(Self {})
        }
    }
}

impl Drop for DatalessGuard {
    fn drop(&mut self) {
        #[cfg(target_os = "macos")]
        if let Some(prev) = self.prev_policy {
            unsafe {
                let _ = setiopolicy_np(
                    IOPOL_TYPE_VFS_MATERIALIZE_DATALESS_FILES,
                    IOPOL_SCOPE_THREAD,
                    prev,
                );
            }
        }
    }
}

/// Check if an `io::Error` is `EDEADLK` (returned by macOS VFS when materialization is blocked).
pub fn is_deadlk_error(err: &io::Error) -> bool {
    err.raw_os_error() == Some(libc::EDEADLK)
}

fn path_to_cstring(path: &Path) -> io::Result<CString> {
    CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "Путь содержит нулевой байт"))
}

/// Call `lstat` on a path under `DatalessGuard` without following symlinks or materializing stubs.
/// Also checks ancestor directories? Note: with `IOPOL_MATERIALIZE_DATALESS_FILES_OFF` active on
/// the thread, kernel rejects traversing a dataless intermediate directory with `EDEADLK`, which
/// we explicitly map to `FsRestriction::DatalessStub` without retrying!
pub fn lstat_no_materialize(path: &Path) -> Result<FileStat, FsRestriction> {
    let _guard = DatalessGuard::enter().map_err(|e| {
        FsRestriction::Unavailable(format!(
            "Не удалось включить запрет автозагрузки облачных заглушек: {e}"
        ))
    })?;
    lstat_raw(path)
}

fn lstat_raw(path: &Path) -> Result<FileStat, FsRestriction> {
    let cpath = path_to_cstring(path).map_err(|e| FsRestriction::Unavailable(e.to_string()))?;
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::lstat(cpath.as_ptr(), &mut st) };
    if rc != 0 {
        let err = io::Error::last_os_error();
        if is_deadlk_error(&err) {
            return Err(FsRestriction::DatalessStub);
        }
        return Err(FsRestriction::Unavailable(err.to_string()));
    }
    let ftype = st.st_mode & libc::S_IFMT;
    #[cfg(target_os = "macos")]
    let flags = st.st_flags;
    #[cfg(not(target_os = "macos"))]
    let flags = 0u32;

    #[cfg(target_os = "macos")]
    let is_dataless = (flags & SF_DATALESS) != 0;
    #[cfg(not(target_os = "macos"))]
    let is_dataless = false;

    Ok(FileStat {
        identity: FileIdentity {
            dev: st.st_dev as u64,
            ino: st.st_ino as u64,
        },
        size: st.st_size as u64,
        mtime_sec: st.st_mtime as i64,
        mtime_nsec: st.st_mtime_nsec as i64,
        ctime_sec: st.st_ctime as i64,
        ctime_nsec: st.st_ctime_nsec as i64,
        mode: st.st_mode as u32,
        nlink: st.st_nlink as u64,
        uid: st.st_uid,
        gid: st.st_gid,
        flags,
        is_symlink: ftype == libc::S_IFLNK,
        is_dir: ftype == libc::S_IFDIR,
        is_regular: ftype == libc::S_IFREG,
        is_dataless,
    })
}

/// Validate a path against all T8 pre-read/pre-write restrictions (symlink, dataless, nlink > 1, regular file).
/// Also checks parent directories on the path for `SF_DATALESS` before opening.
pub fn check_file_allowed(path: &Path) -> Result<FileStat, FsRestriction> {
    let _guard = DatalessGuard::enter().map_err(|e| {
        FsRestriction::Unavailable(format!(
            "Не удалось включить запрет автозагрузки облачных заглушек: {e}"
        ))
    })?;
    check_file_allowed_under_guard(path)
}

fn check_file_allowed_under_guard(path: &Path) -> Result<FileStat, FsRestriction> {
    // Check ancestor directories (non-materializing) to catch dataless intermediate directories cleanly
    let mut cur = path.parent();
    while let Some(dir) = cur {
        if dir.as_os_str().is_empty() || dir == Path::new("/") {
            break;
        }
        match lstat_raw(dir) {
            Ok(st) if st.is_dataless => return Err(FsRestriction::DatalessStub),
            Ok(_) => {}
            Err(FsRestriction::DatalessStub) => return Err(FsRestriction::DatalessStub),
            Err(_) => break,
        }
        cur = dir.parent();
    }

    let st = lstat_raw(path)?;
    if st.is_symlink {
        return Err(FsRestriction::Symlink);
    }
    if st.is_dataless {
        return Err(FsRestriction::DatalessStub);
    }
    if !st.is_regular {
        return Err(FsRestriction::NotRegularFile);
    }
    if st.nlink > 1 {
        return Err(FsRestriction::HardLinked { nlink: st.nlink });
    }
    Ok(st)
}

/// An open read-only file handle that holds `DatalessGuard` active for its entire lifetime
/// so all subsequent `read`/`seek` calls remain protected against cloud stub materialization!
pub struct GuardedFile {
    pub file: File,
    pub stat: FileStat,
    _guard: DatalessGuard,
}

impl FileStat {
    pub fn version_token(&self) -> String {
        format!("{:x}-{:x}-{:x}-{:x}-{:x}-{:x}-{:x}", self.identity.dev, self.identity.ino,
            self.size, self.mtime_sec, self.mtime_nsec, self.ctime_sec, self.ctime_nsec)
    }

    pub(crate) fn same_version(&self, other: &Self) -> bool {
        self.identity == other.identity && self.size == other.size
            && (self.mtime_sec, self.mtime_nsec) == (other.mtime_sec, other.mtime_nsec)
            && (self.ctime_sec, self.ctime_nsec) == (other.ctime_sec, other.ctime_nsec)
    }
}

impl GuardedFile {
    pub fn verify_version(&self, path: &Path, expected: &FileStat) -> Result<(), FsRestriction> {
        let descriptor = fstat_file(&self.file)?;
        let current = check_file_allowed_under_guard(path)?;
        if expected.same_version(&descriptor) && expected.same_version(&current) {
            Ok(())
        } else {
            Err(FsRestriction::ChangedDuringRead)
        }
    }
}

impl Read for GuardedFile {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.file.read(buf)
    }
}

impl Seek for GuardedFile {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.file.seek(pos)
    }
}

/// Open a file read-only while keeping `DatalessGuard` active on the current thread until dropped,
/// enforcing `O_NOFOLLOW` and re-checking `fstat` (regular file, not dataless, `nlink == 1`).
pub fn open_readonly_guarded(path: &Path) -> Result<GuardedFile, FsRestriction> {
    let guard = DatalessGuard::enter().map_err(|e| {
        FsRestriction::Unavailable(format!(
            "Не удалось включить запрет автозагрузки облачных заглушек: {e}"
        ))
    })?;
    let pre = check_file_allowed_under_guard(path)?;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .map_err(|e| {
            if is_deadlk_error(&e) {
                FsRestriction::DatalessStub
            } else if e.raw_os_error() == Some(libc::ELOOP) {
                FsRestriction::Symlink
            } else {
                FsRestriction::Unavailable(e.to_string())
            }
        })?;
    let post = fstat_file(&file)?;
    if post.is_dataless {
        return Err(FsRestriction::DatalessStub);
    }
    if !post.is_regular {
        return Err(FsRestriction::NotRegularFile);
    }
    if post.nlink > 1 {
        return Err(FsRestriction::HardLinked { nlink: post.nlink });
    }
    if post.identity != pre.identity {
        return Err(FsRestriction::ChangedDuringRead);
    }
    Ok(GuardedFile {
        file,
        stat: post,
        _guard: guard,
    })
}

/// Legacy helper returning `(File, FileStat)` — callers performing reads should prefer `open_readonly_guarded`
/// so `DatalessGuard` remains active for the entire read duration!
pub fn open_readonly_safe(path: &Path) -> Result<(File, FileStat), FsRestriction> {
    let g = open_readonly_guarded(path)?;
    Ok((g.file, g.stat))
}

/// Read an entire auxiliary file (such as a user-chosen JPEG/PNG cover art) under continuous `DatalessGuard`
/// without ever triggering cloud stub materialization! Refuses dataless stubs, dataless ancestor dirs, and
/// non-regular files.
pub fn read_file_bytes_no_materialize(
    path: &Path,
    max_bytes: Option<usize>,
) -> Result<Vec<u8>, FsRestriction> {
    let _guard = DatalessGuard::enter().map_err(|e| {
        FsRestriction::Unavailable(format!(
            "Не удалось включить запрет автозагрузки облачных заглушек: {e}"
        ))
    })?;

    // Check ancestor directories without materializing
    let mut cur = path.parent();
    while let Some(dir) = cur {
        if dir.as_os_str().is_empty() || dir == Path::new("/") {
            break;
        }
        match lstat_raw(dir) {
            Ok(st) if st.is_dataless => return Err(FsRestriction::DatalessStub),
            Ok(_) => {}
            Err(FsRestriction::DatalessStub) => return Err(FsRestriction::DatalessStub),
            Err(_) => break,
        }
        cur = dir.parent();
    }

    let lst = lstat_raw(path)?;
    if lst.is_dataless {
        return Err(FsRestriction::DatalessStub);
    }
    if lst.is_symlink {
        return Err(FsRestriction::Symlink);
    }
    if !lst.is_regular {
        return Err(FsRestriction::NotRegularFile);
    }
    if let Some(limit) = max_bytes {
        if lst.size > limit as u64 {
            return Err(FsRestriction::Unavailable(format!(
                "Файл слишком велик ({} Б, максимум {limit} Б)",
                lst.size
            )));
        }
    }

    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .map_err(|e| {
            if is_deadlk_error(&e) {
                FsRestriction::DatalessStub
            } else if e.raw_os_error() == Some(libc::ELOOP) {
                FsRestriction::Symlink
            } else {
                FsRestriction::Unavailable(e.to_string())
            }
        })?;
    let post = fstat_file(&file)?;
    if post.is_dataless {
        return Err(FsRestriction::DatalessStub);
    }
    if !post.is_regular {
        return Err(FsRestriction::NotRegularFile);
    }
    if let Some(limit) = max_bytes {
        if post.size > limit as u64 {
            return Err(FsRestriction::Unavailable(format!(
                "Файл слишком велик ({} Б, максимум {limit} Б)",
                post.size
            )));
        }
    }
    let signature = |st: &FileStat| (st.identity, st.size, st.mtime_sec, st.mtime_nsec);
    if signature(&lst) != signature(&post) {
        return Err(FsRestriction::ChangedDuringRead);
    }
    let mut bytes = Vec::with_capacity(post.size as usize);
    let limit = max_bytes.map_or(u64::MAX, |limit| (limit as u64).saturating_add(1));
    (&mut file).take(limit).read_to_end(&mut bytes).map_err(|e| {
        if is_deadlk_error(&e) {
            FsRestriction::DatalessStub
        } else {
            FsRestriction::Unavailable(e.to_string())
        }
    })?;
    if max_bytes.is_some_and(|limit| bytes.len() > limit)
        || bytes.len() as u64 != post.size || signature(&fstat_file(&file)?) != signature(&post)
        || signature(&lstat_raw(path)?) != signature(&post)
    {
        return Err(FsRestriction::ChangedDuringRead);
    }
    Ok(bytes)
}

fn fstat_file(file: &File) -> Result<FileStat, FsRestriction> {
    use std::os::unix::io::AsRawFd;
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::fstat(file.as_raw_fd(), &mut st) };
    if rc != 0 {
        let err = io::Error::last_os_error();
        if is_deadlk_error(&err) {
            return Err(FsRestriction::DatalessStub);
        }
        return Err(FsRestriction::Unavailable(err.to_string()));
    }
    let ftype = st.st_mode & libc::S_IFMT;
    #[cfg(target_os = "macos")]
    let flags = st.st_flags;
    #[cfg(not(target_os = "macos"))]
    let flags = 0u32;
    #[cfg(target_os = "macos")]
    let is_dataless = (flags & SF_DATALESS) != 0;
    #[cfg(not(target_os = "macos"))]
    let is_dataless = false;

    Ok(FileStat {
        identity: FileIdentity {
            dev: st.st_dev as u64,
            ino: st.st_ino as u64,
        },
        size: st.st_size as u64,
        mtime_sec: st.st_mtime as i64,
        mtime_nsec: st.st_mtime_nsec as i64,
        ctime_sec: st.st_ctime as i64,
        ctime_nsec: st.st_ctime_nsec as i64,
        mode: st.st_mode as u32,
        nlink: st.st_nlink as u64,
        uid: st.st_uid,
        gid: st.st_gid,
        flags,
        is_symlink: ftype == libc::S_IFLNK,
        is_dir: ftype == libc::S_IFDIR,
        is_regular: ftype == libc::S_IFREG,
        is_dataless,
    })
}

/// Entry skipped or reported while scanning a directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScanReportItem {
    pub path: String,
    pub reason: String,
}

/// Result of scanning a folder for `.mp3` files.
#[derive(Debug, Clone, Default)]
pub struct FolderScanResult {
    /// Candidate `.mp3` paths (case-insensitive extension) found in the folder.
    /// Note: explicit symlinks/hardlinks/dataless files with `.mp3` inside a folder are still
    /// checked during add; symlink directories and dataless directories are never traversed.
    pub candidate_mp3s: Vec<PathBuf>,
    pub skipped: Vec<ScanReportItem>,
}

/// Check if filename has `.mp3` extension (case-insensitive).
pub fn has_mp3_extension(path: &Path) -> bool {
    path.extension()
        .and_then(OsStr::to_str)
        .map(|ext| ext.eq_ignore_ascii_case("mp3"))
        .unwrap_or(false)
}

/// Scan a directory for `.mp3` files under `DatalessGuard`.
/// - `include_subfolders`: false by default per spec.
/// - Never follows symlink directories.
/// - Never materializes dataless directories; records them in `skipped`.
pub fn scan_folder_for_mp3(root: &Path, include_subfolders: bool) -> FolderScanResult {
    scan_folder_for_mp3_cancellable(root, include_subfolders, None)
}

/// Cancellable variant of `scan_folder_for_mp3` for background import workers.
pub fn scan_folder_for_mp3_cancellable(
    root: &Path,
    include_subfolders: bool,
    cancel: Option<&AtomicBool>,
) -> FolderScanResult {
    let mut res = FolderScanResult::default();
    let Ok(_guard) = DatalessGuard::enter() else {
        res.skipped.push(ScanReportItem {
            path: root.display().to_string(),
            reason: "Не удалось включить защиту от автозагрузки облачных заглушек".into(),
        });
        return res;
    };
    let mut visited_dirs: HashSet<FileIdentity> = HashSet::new();
    scan_dir_inner(root, include_subfolders, cancel, &mut visited_dirs, &mut res);
    res.candidate_mp3s.sort();
    res
}

fn scan_dir_inner(
    dir: &Path,
    recurse: bool,
    cancel: Option<&AtomicBool>,
    visited: &mut HashSet<FileIdentity>,
    res: &mut FolderScanResult,
) {
    if let Some(c) = cancel {
        if c.load(Ordering::Relaxed) {
            return;
        }
    }
    let st = match lstat_raw(dir) {
        Ok(s) => s,
        Err(FsRestriction::DatalessStub) => {
            res.skipped.push(ScanReportItem {
                path: dir.display().to_string(),
                reason: "Облачный каталог не загружен локально (dataless) – пропуск без загрузки".into(),
            });
            return;
        }
        Err(r) => {
            res.skipped.push(ScanReportItem {
                path: dir.display().to_string(),
                reason: r.message_ru(),
            });
            return;
        }
    };
    if st.is_symlink {
        res.skipped.push(ScanReportItem {
            path: dir.display().to_string(),
            reason: "Символическая ссылка на каталог не обходится".into(),
        });
        return;
    }
    if st.is_dataless {
        res.skipped.push(ScanReportItem {
            path: dir.display().to_string(),
            reason: "Облачный каталог не загружен локально (dataless) – пропуск без загрузки".into(),
        });
        return;
    }
    if !st.is_dir {
        res.skipped.push(ScanReportItem {
            path: dir.display().to_string(),
            reason: "Путь не является каталогом".into(),
        });
        return;
    }
    if !visited.insert(st.identity) {
        return;
    }

    let entries = match std::fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(e) => {
            let reason = if is_deadlk_error(&e) {
                "Облачный каталог не загружен локально (dataless) – пропуск без загрузки".into()
            } else {
                format!("Нет доступа к каталогу: {e}")
            };
            res.skipped.push(ScanReportItem {
                path: dir.display().to_string(),
                reason,
            });
            return;
        }
    };

    let mut subdirs = Vec::new();
    for entry_res in entries {
        if let Some(c) = cancel {
            if c.load(Ordering::Relaxed) {
                return;
            }
        }
        let entry = match entry_res {
            Ok(e) => e,
            Err(e) => {
                res.skipped.push(ScanReportItem {
                    path: dir.display().to_string(),
                    reason: format!("Ошибка чтения записи каталога: {e}"),
                });
                continue;
            }
        };
        let p = entry.path();
        let est = match lstat_raw(&p) {
            Ok(s) => s,
            Err(FsRestriction::DatalessStub) => {
                if has_mp3_extension(&p) {
                    res.candidate_mp3s.push(p);
                } else {
                    res.skipped.push(ScanReportItem {
                        path: p.display().to_string(),
                        reason: "Облачный объект не загружен локально (dataless)".into(),
                    });
                }
                continue;
            }
            Err(r) => {
                res.skipped.push(ScanReportItem {
                    path: p.display().to_string(),
                    reason: r.message_ru(),
                });
                continue;
            }
        };

        if est.is_symlink {
            if has_mp3_extension(&p) {
                res.candidate_mp3s.push(p);
            }
            continue;
        }
        if est.is_dir {
            if recurse {
                if est.is_dataless {
                    res.skipped.push(ScanReportItem {
                        path: p.display().to_string(),
                        reason: "Облачный подкаталог не загружен локально (dataless) – пропуск без загрузки".into(),
                    });
                } else {
                    subdirs.push(p);
                }
            }
            continue;
        }
        if has_mp3_extension(&p) {
            res.candidate_mp3s.push(p);
        }
    }

    subdirs.sort();
    for sub in subdirs {
        if let Some(c) = cancel {
            if c.load(Ordering::Relaxed) {
                return;
            }
        }
        scan_dir_inner(&sub, recurse, cancel, visited, res);
    }
}

/// Stream-hash the full file AND its verified preserved region under continuous `DatalessGuard`,
/// re-scanning tag boundaries and tag/edge fingerprints on the SAME open descriptor so an external
/// modification between Phase-1 indexing and Phase-2 snapshot (Findings 1 & 2) can NEVER pair old
/// tag boundaries with new bytes! Verifies both `fstat` and `lstat` before and after reading.
pub fn compute_file_snapshot(
    path: &Path,
    _expected_preserved_start: u64,
    _expected_preserved_len: u64,
    cancel: Option<&AtomicBool>,
) -> Result<FileSnapshot, FsRestriction> {
    let read_seq = next_op_seq();
    if let Some(c) = cancel {
        if c.load(Ordering::Relaxed) {
            return Err(FsRestriction::Unavailable("Чтение отменено".into()));
        }
    }
    let mut guarded = open_readonly_guarded(path)?;
    let st_before = guarded.stat;

    // Re-scan tags & preserved boundaries on THIS open descriptor (under DatalessGuard!)
    let scanned_now = crate::tags::scan_mp3_file(&mut guarded.file).map_err(|e| {
        if is_deadlk_error(&e) {
            FsRestriction::DatalessStub
        } else {
            FsRestriction::Unavailable(e.to_string())
        }
    })?;

    if let Some(c) = cancel {
        if c.load(Ordering::Relaxed) {
            return Err(FsRestriction::Unavailable("Чтение отменено".into()));
        }
    }

    // Use the ACTUAL preserved boundaries of the file we are hashing!
    let actual_pres_start = scanned_now.preserved_start;
    let actual_pres_len = scanned_now.preserved_len;
    let pres_end = actual_pres_start.saturating_add(actual_pres_len);

    guarded
        .file
        .seek(SeekFrom::Start(0))
        .map_err(|e| FsRestriction::Unavailable(e.to_string()))?;

    let mut full_hasher = Sha256Hasher::new();
    let mut pres_hasher = Sha256Hasher::new();

    let mut buf = [0u8; 65_536];
    let mut offset = 0u64;
    loop {
        if let Some(c) = cancel {
            if c.load(Ordering::Relaxed) {
                return Err(FsRestriction::Unavailable("Чтение отменено".into()));
            }
        }
        let n = guarded.file.read(&mut buf).map_err(|e| {
            if is_deadlk_error(&e) {
                FsRestriction::DatalessStub
            } else {
                FsRestriction::Unavailable(e.to_string())
            }
        })?;
        if n == 0 {
            break;
        }
        let chunk = &buf[..n];
        full_hasher.update(chunk);

        let chunk_start = offset;
        let chunk_end = offset + n as u64;
        if chunk_end > actual_pres_start && chunk_start < pres_end {
            let ov_start = actual_pres_start.saturating_sub(chunk_start) as usize;
            let ov_end = (pres_end.min(chunk_end) - chunk_start) as usize;
            pres_hasher.update(&chunk[ov_start..ov_end]);
        }
        offset = chunk_end;
    }

    if offset != st_before.size {
        return Err(FsRestriction::ChangedDuringRead);
    }

    // Verify BOTH open descriptor stability (`fstat`) AND path stability (`lstat`) after read!
    let fstat_after = fstat_file(&guarded.file)?;
    if fstat_after.identity != st_before.identity
        || fstat_after.size != st_before.size
        || fstat_after.mtime_sec != st_before.mtime_sec
        || fstat_after.mtime_nsec != st_before.mtime_nsec
        || fstat_after.is_dataless
        || !fstat_after.is_regular
        || fstat_after.nlink > 1
    {
        return Err(FsRestriction::ChangedDuringRead);
    }

    let lstat_after = lstat_raw(path)?;
    if lstat_after.is_symlink {
        return Err(FsRestriction::Symlink);
    }
    if lstat_after.is_dataless {
        return Err(FsRestriction::DatalessStub);
    }
    if lstat_after.nlink > 1 {
        return Err(FsRestriction::HardLinked {
            nlink: lstat_after.nlink,
        });
    }
    if lstat_after.identity != st_before.identity
        || lstat_after.size != st_before.size
        || lstat_after.mtime_sec != st_before.mtime_sec
        || lstat_after.mtime_nsec != st_before.mtime_nsec
        || !lstat_after.is_regular
    {
        return Err(FsRestriction::ChangedDuringRead);
    }

    Ok(FileSnapshot {
        identity: st_before.identity,
        size: st_before.size,
        mtime_sec: st_before.mtime_sec,
        mtime_nsec: st_before.mtime_nsec,
        full_sha256: full_hasher.finalize_hex(),
        preserved_start: actual_pres_start,
        preserved_len: actual_pres_len,
        preserved_sha256: pres_hasher.finalize_hex(),
        tag_regions_sha256: scanned_now.tag_regions_sha256,
        preserved_edges_sha256: scanned_now.preserved_edges_sha256,
        read_seq,
    })
}

/// Stream-hash just the full file (used to verify source hasn't changed externally before replacing).
fn hash_open_file(file: &mut File) -> Result<(u64, String), FsRestriction> {
    file.seek(SeekFrom::Start(0))
        .map_err(|e| FsRestriction::Unavailable(e.to_string()))?;
    let mut hasher = Sha256Hasher::new();
    let mut buf = [0u8; 65_536];
    let mut total = 0u64;
    loop {
        let n = file.read(&mut buf).map_err(|e| {
            if is_deadlk_error(&e) {
                FsRestriction::DatalessStub
            } else {
                FsRestriction::Unavailable(e.to_string())
            }
        })?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total += n as u64;
    }
    Ok((total, hasher.finalize_hex()))
}

// ============================================================================
// macOS filesystem metadata capture & restore (T8)
// ============================================================================

#[cfg(target_os = "macos")]
#[repr(C)]
struct AttrList {
    bitmapcount: u16,
    reserved: u16,
    commonattr: u32,
    volattr: u32,
    dirattr: u32,
    fileattr: u32,
    forkattr: u32,
}

/// Read `ATTR_CMN_CRTIME` via `getattrlist(2)`.
/// Note: macOS `getattrlist` packs attributes at 4-byte alignment (`length: u32` at [0..4],
/// `tv_sec: i64` at [4..12], `tv_nsec: i64` at [12..20], total 20 bytes) with NO 8-byte padding!
#[cfg(target_os = "macos")]
fn getattrlist_crtime_cpath(cpath: &CStr) -> io::Result<libc::timespec> {
    let mut al = AttrList {
        bitmapcount: ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: ATTR_CMN_CRTIME,
        volattr: 0,
        dirattr: 0,
        fileattr: 0,
        forkattr: 0,
    };
    let mut buf = [0u8; 32];
    let rc = unsafe {
        getattrlist(
            cpath.as_ptr(),
            &mut al,
            buf.as_mut_ptr() as *mut libc::c_void,
            buf.len(),
            FSOPT_NOFOLLOW,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    let len = u32::from_ne_bytes(buf[0..4].try_into().unwrap()) as usize;
    if len < 20 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("Неожиданная длина буфера getattrlist: {len}"),
        ));
    }
    let tv_sec = i64::from_ne_bytes(buf[4..12].try_into().unwrap()) as libc::time_t;
    let tv_nsec = i64::from_ne_bytes(buf[12..20].try_into().unwrap()) as libc::c_long;
    Ok(libc::timespec { tv_sec, tv_nsec })
}

#[cfg(target_os = "macos")]
const ATTR_BIT_MAP_COUNT: u16 = 5;
#[cfg(target_os = "macos")]
const ATTR_CMN_CRTIME: u32 = 0x0000_0200;
#[cfg(target_os = "macos")]
const FSOPT_NOFOLLOW: libc::c_uint = 0x0000_0001;
#[cfg(target_os = "macos")]
const ACL_TYPE_EXTENDED: libc::c_int = 0x0000_0100;
#[cfg(target_os = "macos")]
const XATTR_NOFOLLOW: libc::c_int = 0x0001;

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn getattrlist(
        path: *const libc::c_char,
        attrlist: *mut AttrList,
        attrbuf: *mut libc::c_void,
        attrbufsize: libc::size_t,
        options: libc::c_uint,
    ) -> libc::c_int;
    fn setattrlist(
        path: *const libc::c_char,
        attrlist: *mut AttrList,
        attrbuf: *mut libc::c_void,
        attrbufsize: libc::size_t,
        options: libc::c_uint,
    ) -> libc::c_int;
    fn acl_init(count: libc::c_int) -> *mut libc::c_void;
    fn acl_get_file(path_p: *const libc::c_char, acl_type: libc::c_int) -> *mut libc::c_void;
    fn acl_set_file(
        path_p: *const libc::c_char,
        acl_type: libc::c_int,
        acl: *mut libc::c_void,
    ) -> libc::c_int;
    fn acl_to_text(acl: *mut libc::c_void, len_p: *mut libc::ssize_t) -> *mut libc::c_char;
    fn acl_free(obj_p: *mut libc::c_void) -> libc::c_int;
}

/// Safely remove ONLY our own temporary or backup file (`.retag-tmp-*` or `.retag-bak-*`).
/// If a copied restrictive ACL (such as `deny delete`) or read-only mode blocks unlinking our OWN
/// temporary file, strip the ACL and restore owner write mode on THAT temporary file only and retry.
/// NEVER modifies or deletes the original file!
fn remove_own_staging_file(path: &Path) -> io::Result<()> {
    let fname = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("");
    if !fname.starts_with(".retag-tmp-") && !fname.starts_with(".retag-bak-") {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Refusing to remove non-staging file",
        ));
    }
    match std::fs::symlink_metadata(path) {
        Ok(m) if !m.file_type().is_symlink() && m.file_type().is_file() => {}
        Ok(_) => return Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    }

    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(first_err) => {
            // Strip ACL and ensure owner write bits ONLY on our own staging file before retrying unlink!
            if let Ok(cpath) = path_to_cstring(path) {
                #[cfg(target_os = "macos")]
                unsafe {
                    let empty_acl = acl_init(0);
                    if !empty_acl.is_null() {
                        let _ = acl_set_file(cpath.as_ptr(), ACL_TYPE_EXTENDED, empty_acl);
                        acl_free(empty_acl);
                    }
                    let _ = libc::chflags(cpath.as_ptr(), 0);
                }
                unsafe {
                    let _ = libc::chmod(cpath.as_ptr(), 0o600);
                }
            }
            match std::fs::remove_file(path) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
                Err(_) => Err(first_err),
            }
        }
    }
}

/// Verify that a file at `path` still exists as a regular non-symlink matching `(expected_size, expected_sha)`.
fn verify_original_intact(path: &Path, expected_size: u64, expected_sha: &str) -> bool {
    let Ok(mut guarded) = open_readonly_guarded(path) else {
        return false;
    };
    if guarded.stat.size != expected_size {
        return false;
    }
    match hash_open_file(&mut guarded.file) {
        Ok((sz, sha)) => sz == expected_size && sha == expected_sha,
        Err(_) => false,
    }
}

#[cfg(target_os = "macos")]
fn acl_ptr_to_text(acl_ptr: *mut libc::c_void) -> Option<String> {
    if acl_ptr.is_null() {
        return None;
    }
    let mut len: libc::ssize_t = 0;
    let txt_ptr = unsafe { acl_to_text(acl_ptr, &mut len) };
    if txt_ptr.is_null() {
        return None;
    }
    let s = unsafe { CStr::from_ptr(txt_ptr).to_string_lossy().into_owned() };
    unsafe {
        acl_free(txt_ptr as *mut libc::c_void);
    }
    Some(s)
}

/// Returns true for macOS storage/compression/cloud-provider/SIP system attributes that MUST NOT
/// be blindly copied (per T8: "Служебные атрибуты физического хранения, сжатия и облачного
/// провайдера формируются средствами файловой системы/провайдера; копировать их вслепую нельзя").
fn is_system_storage_or_cloud_xattr(name: &str) -> bool {
    name == "com.apple.decmpfs"
        || name == "com.apple.dataless"
        || name == "com.apple.macl"
        || name == "com.apple.provenance"
        || name == "com.apple.rootless"
        || name.starts_with("com.apple.fileprovider.")
        || name.starts_with("com.apple.icloud.")
        || name.starts_with("com.apple.CloudDocs.")
        || name.starts_with("com.apple.fs.")
        || name.starts_with("com.apple.system.")
        || name.starts_with("com.dropbox.")
        || name.starts_with("com.microsoft.OneDrive.")
        || name.starts_with("com.google.drivefs.")
}

struct CapturedMetadata {
    mode: u32,
    uid: u32,
    gid: u32,
    #[cfg(target_os = "macos")]
    crtime: Option<libc::timespec>,
    xattrs: Vec<(String, Vec<u8>)>,
    #[cfg(target_os = "macos")]
    acl_ptr: *mut libc::c_void,
    #[cfg(target_os = "macos")]
    acl_text: Option<String>,
}

#[cfg(target_os = "macos")]
impl Drop for CapturedMetadata {
    fn drop(&mut self) {
        if !self.acl_ptr.is_null() {
            unsafe {
                acl_free(self.acl_ptr);
            }
            self.acl_ptr = std::ptr::null_mut();
        }
    }
}

fn capture_live_metadata(path: &Path, st: &FileStat) -> Result<CapturedMetadata, ReplaceError> {
    let cpath = path_to_cstring(path).map_err(|e| ReplaceError::MetadataError(e.to_string()))?;

    #[cfg(target_os = "macos")]
    let crtime = match getattrlist_crtime_cpath(&cpath) {
        Ok(ts) => Some(ts),
        Err(err) => {
            // ENOTSUP on filesystems without birth time is non-fatal; real I/O errors fail cleanly
            if err.raw_os_error() == Some(libc::ENOTSUP) {
                None
            } else {
                return Err(ReplaceError::MetadataError(format!(
                    "Не удалось прочитать дату создания: {err}"
                )));
            }
        }
    };

    // Extended attributes (including Finder tags, FinderInfo, Spotlight comments, quarantine, ResourceFork, user xattrs)
    let mut xattrs = Vec::new();
    #[cfg(target_os = "macos")]
    {
        let list_len = unsafe {
            libc::listxattr(cpath.as_ptr(), std::ptr::null_mut(), 0, XATTR_NOFOLLOW)
        };
        if list_len < 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() != Some(libc::ENOTSUP) {
                return Err(ReplaceError::MetadataError(format!(
                    "Не удалось прочитать список расширенных атрибутов: {err}"
                )));
            }
        } else if list_len > 0 {
            let mut names_buf = vec![0u8; list_len as usize];
            let actual = unsafe {
                libc::listxattr(
                    cpath.as_ptr(),
                    names_buf.as_mut_ptr() as *mut libc::c_char,
                    names_buf.len(),
                    XATTR_NOFOLLOW,
                )
            };
            if actual < 0 {
                return Err(ReplaceError::MetadataError(format!(
                    "Ошибка чтения списка расширенных атрибутов: {}",
                    io::Error::last_os_error()
                )));
            }
            for raw_name in names_buf[..actual as usize].split(|&b| b == 0) {
                if raw_name.is_empty() {
                    continue;
                }
                let Ok(name_str) = std::str::from_utf8(raw_name) else {
                    continue;
                };
                if is_system_storage_or_cloud_xattr(name_str) {
                    continue;
                }
                let cname = CString::new(raw_name)
                    .map_err(|_| ReplaceError::MetadataError("Некорректное имя xattr".into()))?;
                let val_len = unsafe {
                    libc::getxattr(
                        cpath.as_ptr(),
                        cname.as_ptr(),
                        std::ptr::null_mut(),
                        0,
                        0,
                        XATTR_NOFOLLOW,
                    )
                };
                if val_len < 0 {
                    let err = io::Error::last_os_error();
                    if err.raw_os_error() == Some(libc::ENOATTR) {
                        continue;
                    }
                    return Err(ReplaceError::MetadataError(format!(
                        "Не удалось прочитать расширенный атрибут {name_str}: {err}"
                    )));
                }
                let mut val = vec![0u8; val_len as usize];
                if val_len > 0 {
                    let read_len = unsafe {
                        libc::getxattr(
                            cpath.as_ptr(),
                            cname.as_ptr(),
                            val.as_mut_ptr() as *mut libc::c_void,
                            val.len(),
                            0,
                            XATTR_NOFOLLOW,
                        )
                    };
                    if read_len < 0 {
                        return Err(ReplaceError::MetadataError(format!(
                            "Не удалось прочитать значение атрибута {name_str}: {}",
                            io::Error::last_os_error()
                        )));
                    }
                    val.truncate(read_len as usize);
                }
                xattrs.push((name_str.to_string(), val));
            }
        }
    }

    // Extended ACL
    #[cfg(target_os = "macos")]
    let (acl_ptr, acl_text) = {
        let p = unsafe { acl_get_file(cpath.as_ptr(), ACL_TYPE_EXTENDED) };
        if p.is_null() {
            let err = io::Error::last_os_error();
            // ENOENT / ENOTSUP means no ACL present; other errors are real failures
            if !matches!(
                err.raw_os_error(),
                Some(libc::ENOENT) | Some(libc::ENOTSUP) | Some(libc::EINVAL) | Some(0)
            ) {
                return Err(ReplaceError::MetadataError(format!(
                    "Не удалось прочитать ACL: {err}"
                )));
            }
            (p, None)
        } else {
            let txt = acl_ptr_to_text(p);
            (p, txt)
        }
    };

    Ok(CapturedMetadata {
        mode: st.mode & 0o7777,
        uid: st.uid,
        gid: st.gid,
        #[cfg(target_os = "macos")]
        crtime,
        xattrs,
        #[cfg(target_os = "macos")]
        acl_ptr,
        #[cfg(target_os = "macos")]
        acl_text,
    })
}

fn apply_metadata_to_temp(
    temp_path: &Path,
    meta: &CapturedMetadata,
) -> Result<(), ReplaceError> {
    let cpath =
        path_to_cstring(temp_path).map_err(|e| ReplaceError::MetadataError(e.to_string()))?;

    // 1. POSIX permissions
    if unsafe { libc::chmod(cpath.as_ptr(), meta.mode as libc::mode_t) } != 0 {
        return Err(ReplaceError::MetadataError(format!(
            "Не удалось применить POSIX-права: {}",
            io::Error::last_os_error()
        )));
    }

    // 2. Owner/group (only call chown when differing from current temp file owner/group)
    if let Ok(tst) = lstat_raw(temp_path) {
        if tst.uid != meta.uid || tst.gid != meta.gid {
            let rc = unsafe { libc::lchown(cpath.as_ptr(), meta.uid, meta.gid) };
            if rc != 0 {
                // If changing uid failed due to non-root, try preserving gid alone first,
                // otherwise report metadata error if owner/group cannot be preserved.
                let err = io::Error::last_os_error();
                if tst.uid == meta.uid {
                    return Err(ReplaceError::MetadataError(format!(
                        "Не удалось сохранить группу файла: {err}"
                    )));
                } else {
                    return Err(ReplaceError::MetadataError(format!(
                        "Не удалось сохранить владельца/группу файла: {err}"
                    )));
                }
            }
        }
    }

    // 3. Extended attributes
    #[cfg(target_os = "macos")]
    for (name, val) in &meta.xattrs {
        let cname = CString::new(name.as_bytes())
            .map_err(|_| ReplaceError::MetadataError("Некорректное имя xattr".into()))?;
        let rc = unsafe {
            libc::setxattr(
                cpath.as_ptr(),
                cname.as_ptr(),
                val.as_ptr() as *const libc::c_void,
                val.len(),
                0,
                XATTR_NOFOLLOW,
            )
        };
        if rc != 0 {
            return Err(ReplaceError::MetadataError(format!(
                "Не удалось записать расширенный атрибут {name}: {}",
                io::Error::last_os_error()
            )));
        }
    }

    // 4. ACL
    #[cfg(target_os = "macos")]
    if !meta.acl_ptr.is_null() {
        let rc = unsafe { acl_set_file(cpath.as_ptr(), ACL_TYPE_EXTENDED, meta.acl_ptr) };
        if rc != 0 {
            return Err(ReplaceError::MetadataError(format!(
                "Не удалось применить ACL: {}",
                io::Error::last_os_error()
            )));
        }
    }

    // 5. Creation/birth time (set last so earlier writes don't disturb anything; mtime remains current!)
    #[cfg(target_os = "macos")]
    if let Some(mut cr) = meta.crtime {
        let mut al = AttrList {
            bitmapcount: ATTR_BIT_MAP_COUNT,
            reserved: 0,
            commonattr: ATTR_CMN_CRTIME,
            volattr: 0,
            dirattr: 0,
            fileattr: 0,
            forkattr: 0,
        };
        let rc = unsafe {
            setattrlist(
                cpath.as_ptr(),
                &mut al,
                &mut cr as *mut libc::timespec as *mut libc::c_void,
                std::mem::size_of::<libc::timespec>(),
                FSOPT_NOFOLLOW,
            )
        };
        if rc != 0 {
            let err = io::Error::last_os_error();
            // If source had a birth time that cannot be preserved (even ENOTSUP on write), refuse destructive replace!
            let already_matches = get_crtime(temp_path)
                .map(|t| t.tv_sec == cr.tv_sec && t.tv_nsec == cr.tv_nsec)
                .unwrap_or(false);
            if !already_matches {
                return Err(ReplaceError::MetadataError(format!(
                    "Не удалось сохранить дату создания: {err}"
                )));
            }
        }
    }

    Ok(())
}

/// Verify after `replaceItemAtURL` (while the original backup still exists!) that all mandatory
/// T8 filesystem attributes (mode, owner/group, crtime, all copied xattrs including FinderInfo,
/// ResourceFork, Finder tags, Spotlight comments, quarantine, and extended ACL) survived intact!
fn verify_live_metadata_matches(
    live_path: &Path,
    expected: &CapturedMetadata,
) -> Result<FileStat, ReplaceError> {
    let st = lstat_raw(live_path).map_err(|r| {
        if r.is_unsupported() {
            ReplaceError::Unsupported(r)
        } else {
            ReplaceError::Unavailable(r.message_ru())
        }
    })?;
    if st.is_symlink || !st.is_regular || st.is_dataless || st.nlink != 1 {
        return Err(ReplaceError::VerificationFailed(
            "Итоговый файл на диске не соответствует требованиям обычного локального файла".into(),
        ));
    }
    if (st.mode & 0o7777) != expected.mode {
        return Err(ReplaceError::MetadataError(format!(
            "POSIX-права после замены не совпали: ожидалось {:o}, получено {:o}",
            expected.mode,
            st.mode & 0o7777
        )));
    }
    if st.uid != expected.uid || st.gid != expected.gid {
        return Err(ReplaceError::MetadataError(format!(
            "Владелец/группа после замены не совпали: ожидалось {}:{}, получено {}:{}",
            expected.uid, expected.gid, st.uid, st.gid
        )));
    }

    #[cfg(target_os = "macos")]
    {
        let cpath = path_to_cstring(live_path)
            .map_err(|e| ReplaceError::MetadataError(e.to_string()))?;

        // Check creation/birth time
        if let Some(exp_cr) = expected.crtime {
            let live_cr = get_crtime(live_path).map_err(|e| {
                ReplaceError::MetadataError(format!(
                    "Не удалось проверить дату создания после замены: {e}"
                ))
            })?;
            if live_cr.tv_sec != exp_cr.tv_sec || live_cr.tv_nsec != exp_cr.tv_nsec {
                return Err(ReplaceError::MetadataError(
                    "Дата создания файла не сохранилась после замены".into(),
                ));
            }
        }

        // Check every copied extended attribute (FinderInfo, ResourceFork, Finder tags, Spotlight, quarantine, user xattrs)
        for (name, exp_val) in &expected.xattrs {
            let cname = CString::new(name.as_bytes())
                .map_err(|_| ReplaceError::MetadataError("Некорректное имя xattr".into()))?;
            let val_len = unsafe {
                libc::getxattr(
                    cpath.as_ptr(),
                    cname.as_ptr(),
                    std::ptr::null_mut(),
                    0,
                    0,
                    XATTR_NOFOLLOW,
                )
            };
            if val_len < 0 {
                return Err(ReplaceError::MetadataError(format!(
                    "Расширенный атрибут {name} отсутствует после замены: {}",
                    io::Error::last_os_error()
                )));
            }
            let mut actual_val = vec![0u8; val_len as usize];
            if val_len > 0 {
                let rd = unsafe {
                    libc::getxattr(
                        cpath.as_ptr(),
                        cname.as_ptr(),
                        actual_val.as_mut_ptr() as *mut libc::c_void,
                        actual_val.len(),
                        0,
                        XATTR_NOFOLLOW,
                    )
                };
                if rd < 0 {
                    return Err(ReplaceError::MetadataError(format!(
                        "Не удалось проверить расширенный атрибут {name} после замены: {}",
                        io::Error::last_os_error()
                    )));
                }
                actual_val.truncate(rd as usize);
            }
            if &actual_val != exp_val {
                return Err(ReplaceError::MetadataError(format!(
                    "Значение расширенного атрибута {name} не совпало после замены"
                )));
            }
        }

        // Check extended ACL
        if let Some(ref exp_acl) = expected.acl_text {
            let live_acl_ptr = unsafe { acl_get_file(cpath.as_ptr(), ACL_TYPE_EXTENDED) };
            if live_acl_ptr.is_null() {
                return Err(ReplaceError::MetadataError(
                    "ACL не сохранился после замены".into(),
                ));
            }
            let live_txt = acl_ptr_to_text(live_acl_ptr);
            unsafe {
                acl_free(live_acl_ptr);
            }
            if live_txt.as_deref() != Some(exp_acl.as_str()) {
                return Err(ReplaceError::MetadataError(
                    "Содержимое ACL не совпало после замены".into(),
                ));
            }
        }
    }

    Ok(st)
}

/// Create a unique temporary file on the SAME volume (same parent directory) as `target`.
fn create_same_volume_temp(target: &Path) -> io::Result<(PathBuf, File)> {
    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    let pid = std::process::id();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    for attempt in 0u32..1000 {
        let name = format!(".retag-tmp-{pid}-{nanos}-{attempt}.mp3");
        let candidate = parent.join(name);
        match OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&candidate)
        {
            Ok(f) => return Ok((candidate, f)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "Не удалось создать временный файл на том же томе",
    ))
}

/// Safely replace `target` with `new_tag_bytes` + the exact preserved region from `target`,
/// returning BOTH the fresh `FileSnapshot` AND the fresh `ScannedFile` re-read from the live
/// replaced file (so callers never pair a new snapshot with an old scan!).
///
/// Guarantees per T8:
/// 1. Temp file is created on the same volume, synced, and verified from disk (tag bytes, P0/P4,
///    opaque headers/order, and preserved region SHA-256) BEFORE touching the original.
/// 2. Under `NSFileCoordinator` + `DatalessGuard`, source is re-verified (no symlink, `nlink == 1`,
///    not `SF_DATALESS`, full SHA-256 == `snapshot.full_sha256`).
/// 3. Live macOS attributes (POSIX mode, owner/group, ACL, user/app xattrs, Finder tags, FinderInfo,
///    Spotlight comments, quarantine, ResourceFork, birth time) are copied to temp BEFORE replacing.
/// 4. Atomic replacement via `NSFileManager.replaceItemAtURL` keeps an intact backup on disk until
///    post-replacement verification (live metadata check, re-scan, full & preserved SHA-256 check,
///    and `post_replace_verify` callback) succeeds; on ANY failure, the original is atomically restored!
pub fn safe_replace_file_with_post_hook<F, P>(
    target: &Path,
    snapshot: &FileSnapshot,
    new_tag_bytes: &[u8],
    verify_temp: F,
    post_replace_verify: P,
) -> Result<(FileSnapshot, crate::tags::ScannedFile), ReplaceError>
where
    F: Fn(&Path, &[u8], u64, &str) -> Result<(), String>,
    P: Fn(&Path, &crate::tags::ScannedFile) -> Result<(), String>,
{
    let _guard = DatalessGuard::enter().map_err(|e| {
        ReplaceError::Unavailable(format!(
            "Не удалось включить запрет автозагрузки облачных заглушек: {e}"
        ))
    })?;

    // Pre-check before staging
    check_file_allowed_under_guard(target).map_err(|r| {
        if r.is_unsupported() {
            ReplaceError::Unsupported(r)
        } else {
            ReplaceError::Unavailable(r.message_ru())
        }
    })?;

    // Stage temp file on the same volume
    let (temp_path, mut temp_file) =
        create_same_volume_temp(target).map_err(|e| ReplaceError::Io(e.to_string()))?;

    // Ensure our own temp file is always cleaned up on error (even if a restrictive ACL like `deny delete`
    // was already copied onto it before replacement failed; NEVER touches the original file!)
    struct TempCleanup(Option<PathBuf>);
    impl Drop for TempCleanup {
        fn drop(&mut self) {
            if let Some(p) = self.0.take() {
                let _ = remove_own_staging_file(&p);
            }
        }
    }
    let mut cleanup = TempCleanup(Some(temp_path.clone()));

    // Write new tag + stream preserved region from source under continuous DatalessGuard
    let new_full_sha256 = {
        let mut src_guarded = open_readonly_guarded(target).map_err(|r| {
            if r.is_unsupported() {
                ReplaceError::Unsupported(r)
            } else if matches!(r, FsRestriction::ChangedDuringRead) {
                ReplaceError::ExternallyModified
            } else {
                ReplaceError::Unavailable(r.message_ru())
            }
        })?;
        src_guarded
            .file
            .seek(SeekFrom::Start(snapshot.preserved_start))
            .map_err(|e| ReplaceError::Io(e.to_string()))?;

        let mut full_hasher = Sha256Hasher::new();
        let mut pres_hasher = Sha256Hasher::new();

        if !new_tag_bytes.is_empty() {
            temp_file
                .write_all(new_tag_bytes)
                .map_err(|e| ReplaceError::Io(e.to_string()))?;
            full_hasher.update(new_tag_bytes);
        }

        let mut remaining = snapshot.preserved_len;
        let mut buf = [0u8; 65_536];
        while remaining > 0 {
            let want = (remaining as usize).min(buf.len());
            let n = src_guarded.file.read(&mut buf[..want]).map_err(|e| {
                if is_deadlk_error(&e) {
                    ReplaceError::Unsupported(FsRestriction::DatalessStub)
                } else {
                    ReplaceError::Io(e.to_string())
                }
            })?;
            if n == 0 {
                return Err(ReplaceError::ExternallyModified);
            }
            let chunk = &buf[..n];
            temp_file
                .write_all(chunk)
                .map_err(|e| ReplaceError::Io(e.to_string()))?;
            full_hasher.update(chunk);
            pres_hasher.update(chunk);
            remaining -= n as u64;
        }
        temp_file
            .sync_all()
            .map_err(|e| ReplaceError::Io(e.to_string()))?;

        let written_pres_sha = pres_hasher.finalize_hex();
        if written_pres_sha != snapshot.preserved_sha256 {
            return Err(ReplaceError::ExternallyModified);
        }
        full_hasher.finalize_hex()
    };
    drop(temp_file);

    // Re-read & verify the temp file completely from disk before touching the original!
    {
        let mut verify_f = File::open(&temp_path).map_err(|e| ReplaceError::Io(e.to_string()))?;
        let tlen = verify_f
            .metadata()
            .map_err(|e| ReplaceError::Io(e.to_string()))?
            .len();
        let expected_len = new_tag_bytes.len() as u64 + snapshot.preserved_len;
        if tlen != expected_len {
            return Err(ReplaceError::VerificationFailed(format!(
                "Несоответствие длины временного файла: ожидалось {expected_len}, получено {tlen}"
            )));
        }
        // Verify preserved region hash by re-reading from temp file
        verify_f
            .seek(SeekFrom::Start(new_tag_bytes.len() as u64))
            .map_err(|e| ReplaceError::Io(e.to_string()))?;
        let mut rehash = Sha256Hasher::new();
        let mut buf = [0u8; 65_536];
        let mut read_total = 0u64;
        loop {
            let n = verify_f
                .read(&mut buf)
                .map_err(|e| ReplaceError::Io(e.to_string()))?;
            if n == 0 {
                break;
            }
            rehash.update(&buf[..n]);
            read_total += n as u64;
        }
        let disk_pres_sha = rehash.finalize_hex();
        if read_total != snapshot.preserved_len || disk_pres_sha != snapshot.preserved_sha256 {
            return Err(ReplaceError::VerificationFailed(
                "Контрольная сумма сохраняемой аудиообласти не совпала после записи".into(),
            ));
        }
    }

    // Domain verification (parses written ID3v2.4, checks exact tag bytes, P0/P4, opaque payloads & headers/order per T4)
    verify_temp(
        &temp_path,
        new_tag_bytes,
        snapshot.preserved_len,
        &snapshot.preserved_sha256,
    )
    .map_err(ReplaceError::VerificationFailed)?;

    // Coordinated final check + live metadata transfer + recoverable atomic replacement + post-replace verify & rescan
    let (new_snap, fresh_scanned) = coordinated_replace(
        target,
        &temp_path,
        snapshot,
        new_tag_bytes,
        &new_full_sha256,
        &post_replace_verify,
    )?;
    // Temp file has been moved into place by replaceItemAtURL (or restored cleanly on error above)
    cleanup.0 = None;

    Ok((new_snap, fresh_scanned))
}

/// Safe atomic replace + mandatory live post-verification and rescan (returning both fresh snapshot & scan).
pub fn safe_replace_file_and_rescan<F>(
    target: &Path,
    snapshot: &FileSnapshot,
    new_tag_bytes: &[u8],
    verify_temp: F,
) -> Result<(FileSnapshot, crate::tags::ScannedFile), ReplaceError>
where
    F: Fn(&Path, &[u8], u64, &str) -> Result<(), String>,
{
    safe_replace_file_with_post_hook(target, snapshot, new_tag_bytes, verify_temp, |_, _| Ok(()))
}

/// Compatibility wrapper returning only the fresh `FileSnapshot` after full post-replace verification & rescan.
pub fn safe_replace_file<F>(
    target: &Path,
    snapshot: &FileSnapshot,
    new_tag_bytes: &[u8],
    verify_temp: F,
) -> Result<FileSnapshot, ReplaceError>
where
    F: Fn(&Path, &[u8], u64, &str) -> Result<(), String>,
{
    let (snap, _) = safe_replace_file_and_rescan(target, snapshot, new_tag_bytes, verify_temp)?;
    Ok(snap)
}

/// Helper verifying the live replaced file on disk (metadata + rescan + full & preserved SHA-256 + hook).
fn verify_and_rescan_live_replaced<P>(
    coordinated_path: &Path,
    meta: &CapturedMetadata,
    expected_tag_len: u64,
    expected_pres_len: u64,
    expected_pres_sha: &str,
    expected_full_sha: &str,
    post_replace_verify: &P,
) -> Result<(FileSnapshot, crate::tags::ScannedFile), ReplaceError>
where
    P: Fn(&Path, &crate::tags::ScannedFile) -> Result<(), String>,
{
    // 1. Verify all mandatory macOS filesystem attributes survived intact
    let live_stat = verify_live_metadata_matches(coordinated_path, meta)?;
    let expected_total_len = expected_tag_len.saturating_add(expected_pres_len);
    if live_stat.size != expected_total_len {
        return Err(ReplaceError::VerificationFailed(format!(
            "Размер итогового файла не совпал после замены: ожидалось {expected_total_len}, получено {}",
            live_stat.size
        )));
    }

    // 2. Re-open under DatalessGuard, re-scan tags & verify full + preserved SHA-256 on disk
    let mut guarded = open_readonly_guarded(coordinated_path).map_err(|r| {
        if r.is_unsupported() {
            ReplaceError::Unsupported(r)
        } else {
            ReplaceError::VerificationFailed(format!(
                "Не удалось повторно открыть файл после замены: {}",
                r.message_ru()
            ))
        }
    })?;
    if guarded.stat.identity != live_stat.identity || guarded.stat.size != expected_total_len {
        return Err(ReplaceError::VerificationFailed(
            "Итоговый файл изменился сразу после замены".into(),
        ));
    }

    let fresh_scanned = crate::tags::scan_mp3_file(&mut guarded.file).map_err(|e| {
        ReplaceError::VerificationFailed(format!(
            "Не удалось повторно разобрать файл после замены: {e}"
        ))
    })?;
    if fresh_scanned.preserved_start != expected_tag_len
        || fresh_scanned.preserved_len != expected_pres_len
    {
        return Err(ReplaceError::VerificationFailed(format!(
            "Границы сохраняемой области после замены не совпали: ожидалось ({expected_tag_len}, {expected_pres_len}), получено ({}, {})",
            fresh_scanned.preserved_start, fresh_scanned.preserved_len
        )));
    }

    guarded.file.seek(SeekFrom::Start(0)).map_err(|e| {
        ReplaceError::VerificationFailed(format!("Ошибка позиционирования при проверке: {e}"))
    })?;
    let mut full_hasher = Sha256Hasher::new();
    let mut pres_hasher = Sha256Hasher::new();
    let pres_end = expected_tag_len.saturating_add(expected_pres_len);
    let mut buf = [0u8; 65_536];
    let mut offset = 0u64;
    loop {
        let n = guarded.file.read(&mut buf).map_err(|e| {
            ReplaceError::VerificationFailed(format!("Ошибка повторного чтения после замены: {e}"))
        })?;
        if n == 0 {
            break;
        }
        let chunk = &buf[..n];
        full_hasher.update(chunk);
        let chunk_start = offset;
        let chunk_end = offset + n as u64;
        if chunk_end > expected_tag_len && chunk_start < pres_end {
            let ov_start = expected_tag_len.saturating_sub(chunk_start) as usize;
            let ov_end = (pres_end.min(chunk_end) - chunk_start) as usize;
            pres_hasher.update(&chunk[ov_start..ov_end]);
        }
        offset = chunk_end;
    }
    let live_full_sha = full_hasher.finalize_hex();
    let live_pres_sha = pres_hasher.finalize_hex();
    if offset != expected_total_len
        || live_full_sha != expected_full_sha
        || live_pres_sha != expected_pres_sha
    {
        return Err(ReplaceError::VerificationFailed(
            "Контрольная сумма итогового файла на диске не совпала после замены".into(),
        ));
    }

    // 3. Caller post-replace verification (e.g., domain check or test failure injection)
    post_replace_verify(coordinated_path, &fresh_scanned)
        .map_err(ReplaceError::VerificationFailed)?;

    let new_snap = FileSnapshot {
        identity: live_stat.identity,
        size: live_stat.size,
        mtime_sec: live_stat.mtime_sec,
        mtime_nsec: live_stat.mtime_nsec,
        full_sha256: live_full_sha,
        preserved_start: expected_tag_len,
        preserved_len: expected_pres_len,
        preserved_sha256: live_pres_sha,
        tag_regions_sha256: fresh_scanned.tag_regions_sha256.clone(),
        preserved_edges_sha256: fresh_scanned.preserved_edges_sha256.clone(),
        read_seq: next_op_seq(),
    };

    Ok((new_snap, fresh_scanned))
}

fn make_backup_item_name(parent: &Path) -> String {
    let pid = std::process::id();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    for attempt in 0u32..1000 {
        let name = format!(".retag-bak-{pid}-{nanos}-{attempt}.mp3");
        if !parent.join(&name).exists() {
            return name;
        }
    }
    format!(".retag-bak-{pid}-{nanos}.mp3")
}

#[cfg(target_os = "macos")]
fn coordinated_replace<P>(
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
    use block2::RcBlock;
    use objc2::rc::Retained;
    use objc2_foundation::{
        NSError, NSFileCoordinator, NSFileCoordinatorWritingOptions, NSFileManager,
        NSFileManagerItemReplacementOptions, NSString, NSURL,
    };
    use std::cell::RefCell;
    use std::ptr::NonNull;

    let target_str = target.to_str().ok_or_else(|| {
        ReplaceError::Unavailable("Путь содержит некорректную UTF-8 последовательность".into())
    })?;
    let temp_str = temp_path.to_str().ok_or_else(|| {
        ReplaceError::Io("Временный путь содержит некорректную UTF-8 последовательность".into())
    })?;

    let target_url = NSURL::fileURLWithPath(&NSString::from_str(target_str));
    let temp_url = NSURL::fileURLWithPath(&NSString::from_str(temp_str));

    let coordinator = NSFileCoordinator::new();
    let mut coord_err: Option<Retained<NSError>> = None;
    let inner_result: RefCell<Option<Result<(FileSnapshot, crate::tags::ScannedFile), ReplaceError>>> =
        RefCell::new(None);

    let block = RcBlock::new(|new_url: NonNull<NSURL>| {
        // Re-ensure non-materializing policy inside coordinator callback
        let _inner_guard = match DatalessGuard::enter() {
            Ok(g) => g,
            Err(e) => {
                *inner_result.borrow_mut() = Some(Err(ReplaceError::Unavailable(e.to_string())));
                return;
            }
        };

        let coordinated_path = unsafe {
            let url_ref = new_url.as_ref();
            url_ref
                .path()
                .map(|s| PathBuf::from(s.to_string()))
                .unwrap_or_else(|| target.to_path_buf())
        };

        // 1. Re-check live source restrictions (symlink, dataless, nlink > 1) under continuous DatalessGuard
        let mut src_guarded = match open_readonly_guarded(&coordinated_path) {
            Ok(v) => v,
            Err(r) => {
                let err = if r.is_unsupported() {
                    ReplaceError::Unsupported(r)
                } else if matches!(r, FsRestriction::ChangedDuringRead) {
                    ReplaceError::ExternallyModified
                } else {
                    ReplaceError::Unavailable(r.message_ru())
                };
                *inner_result.borrow_mut() = Some(Err(err));
                return;
            }
        };
        let live_stat = src_guarded.stat;

        // 2. Re-verify exact source content SHA-256 (not just size/mtime per T8!)
        match hash_open_file(&mut src_guarded.file) {
            Ok((sz, sha)) => {
                if sz != snapshot.size || sha != snapshot.full_sha256 {
                    *inner_result.borrow_mut() = Some(Err(ReplaceError::ExternallyModified));
                    return;
                }
            }
            Err(r) => {
                let err = if r.is_unsupported() {
                    ReplaceError::Unsupported(r)
                } else {
                    ReplaceError::Unavailable(r.message_ru())
                };
                *inner_result.borrow_mut() = Some(Err(err));
                return;
            }
        }
        drop(src_guarded);

        // 3. Capture LIVE source attributes (if Finder tags changed externally while MP3 bytes
        // stayed the same, preserve the LIVE Finder tags per T8!)
        let meta = match capture_live_metadata(&coordinated_path, &live_stat) {
            Ok(m) => m,
            Err(e) => {
                *inner_result.borrow_mut() = Some(Err(e));
                return;
            }
        };

        // 4. Apply metadata to temp BEFORE replacing; any failure aborts without touching original!
        if let Err(e) = apply_metadata_to_temp(temp_path, &meta) {
            *inner_result.borrow_mut() = Some(Err(e));
            return;
        }

        // 5. Atomic recoverable replacement using NSFileManager.replaceItemAtURL, KEEPING backup on disk
        // until all post-replace content & attribute verifications succeed!
        let parent_dir = coordinated_path
            .parent()
            .unwrap_or_else(|| Path::new("."));
        let backup_name = make_backup_item_name(parent_dir);
        let backup_path = parent_dir.join(&backup_name);
        let backup_ns = NSString::from_str(&backup_name);

        let fm = NSFileManager::defaultManager();
        let coord_url_ref = unsafe { new_url.as_ref() };
        let mut resulting: Option<Retained<NSURL>> = None;
        let opts = NSFileManagerItemReplacementOptions::UsingNewMetadataOnly
            | NSFileManagerItemReplacementOptions::WithoutDeletingBackupItem;
        let rep = fm.replaceItemAtURL_withItemAtURL_backupItemName_options_resultingItemURL_error(
            coord_url_ref,
            &temp_url,
            Some(&backup_ns),
            opts,
            Some(&mut resulting),
        );
        match rep {
            Ok(()) => {
                // 6. Post-replacement mandatory verification + full re-read BEFORE deleting backup!
                match verify_and_rescan_live_replaced(
                    &coordinated_path,
                    &meta,
                    new_tag_bytes.len() as u64,
                    snapshot.preserved_len,
                    &snapshot.preserved_sha256,
                    new_full_sha256,
                    post_replace_verify,
                ) {
                    Ok(res) => {
                        // All checks passed! Remove our backup copy now.
                        let _ = remove_own_staging_file(&backup_path);
                        *inner_result.borrow_mut() = Some(Ok(res));
                    }
                    Err(verify_err) => {
                        // Post-replace verification or re-read failed! Atomically restore the intact original from backup!
                        let restore_res = if let Some(bstr) = backup_path.to_str() {
                            let backup_url = NSURL::fileURLWithPath(&NSString::from_str(bstr));
                            let mut restored_url: Option<Retained<NSURL>> = None;
                            fm.replaceItemAtURL_withItemAtURL_backupItemName_options_resultingItemURL_error(
                                coord_url_ref,
                                &backup_url,
                                None,
                                NSFileManagerItemReplacementOptions::UsingNewMetadataOnly,
                                Some(&mut restored_url),
                            )
                            .map_err(|e| e.localizedDescription().to_string())
                        } else {
                            Err("Некорректный путь резервной копии".into())
                        };

                        match restore_res {
                            Ok(()) if verify_original_intact(&coordinated_path, snapshot.size, &snapshot.full_sha256) => {
                                let _ = remove_own_staging_file(&backup_path);
                                *inner_result.borrow_mut() = Some(Err(verify_err));
                            }
                            Ok(()) => {
                                *inner_result.borrow_mut() = Some(Err(ReplaceError::Io(format!(
                                    "{verify_err}; проверка восстановленного оригинала не прошла – резервная копия сохранена: {}",
                                    backup_path.display()
                                ))));
                            }
                            Err(restore_err) => {
                                // Keep backup intact on disk and report its exact path!
                                *inner_result.borrow_mut() = Some(Err(ReplaceError::Io(format!(
                                    "{verify_err}; также не удалось автоматически восстановить оригинал (резервная копия сохранена: {}): {restore_err}",
                                    backup_path.display()
                                ))));
                            }
                        }
                    }
                }
            }
            Err(ns_err) => {
                let msg = ns_err.localizedDescription().to_string();
                // NEVER delete backup without first verifying the original is 100% intact!
                if verify_original_intact(&coordinated_path, snapshot.size, &snapshot.full_sha256) {
                    let _ = remove_own_staging_file(&backup_path);
                    *inner_result.borrow_mut() = Some(Err(ReplaceError::Io(format!(
                        "Безопасная замена не выполнена (оригинал проверен и сохранён): {msg}"
                    ))));
                } else if backup_path.exists() {
                    // Original is missing or altered after failed replace – attempt recovery from backup!
                    let restore_res = if let Some(bstr) = backup_path.to_str() {
                        let backup_url = NSURL::fileURLWithPath(&NSString::from_str(bstr));
                        let mut restored_url: Option<Retained<NSURL>> = None;
                        fm.replaceItemAtURL_withItemAtURL_backupItemName_options_resultingItemURL_error(
                            coord_url_ref,
                            &backup_url,
                            None,
                            NSFileManagerItemReplacementOptions::UsingNewMetadataOnly,
                            Some(&mut restored_url),
                        )
                        .map_err(|e| e.localizedDescription().to_string())
                    } else {
                        Err("Некорректный путь резервной копии".into())
                    };
                    match restore_res {
                        Ok(()) if verify_original_intact(&coordinated_path, snapshot.size, &snapshot.full_sha256) => {
                            let _ = remove_own_staging_file(&backup_path);
                            *inner_result.borrow_mut() = Some(Err(ReplaceError::Io(format!(
                                "Безопасная замена не выполнена (оригинал восстановлен из резервной копии): {msg}"
                            ))));
                        }
                        _ => {
                            // Preserve backup on disk and report its exact path!
                            *inner_result.borrow_mut() = Some(Err(ReplaceError::Io(format!(
                                "Безопасная замена не выполнена ({msg}); не удалось подтвердить целостность оригинала – резервная копия сохранена: {}",
                                backup_path.display()
                            ))));
                        }
                    }
                } else {
                    *inner_result.borrow_mut() = Some(Err(ReplaceError::Io(format!(
                        "Безопасная замена не выполнена: {msg}"
                    ))));
                }
            }
        }
    });

    coordinator.coordinateWritingItemAtURL_options_error_byAccessor(
        &target_url,
        NSFileCoordinatorWritingOptions::ForReplacing,
        Some(&mut coord_err),
        &block,
    );
    drop(block);

    if let Some(err) = coord_err {
        let domain = err.domain().to_string();
        let code = err.code();
        let desc = err.localizedDescription().to_string();
        let reason = err
            .localizedFailureReason()
            .map(|r| format!(" ({})", r))
            .unwrap_or_default();
        return Err(ReplaceError::Unavailable(format!(
            "Ошибка координированного доступа [{domain}:{code}]: {desc}{reason}"
        )));
    }

    inner_result.into_inner().unwrap_or_else(|| {
        Err(ReplaceError::Unavailable(
            "Координированный доступ не выполнил замену".into(),
        ))
    })
}

#[cfg(not(target_os = "macos"))]
fn coordinated_replace<P>(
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
    let mut src_guarded = open_readonly_guarded(target)
        .map_err(|r| ReplaceError::Unavailable(r.message_ru()))?;
    let live_stat = src_guarded.stat;
    let (sz, sha) = hash_open_file(&mut src_guarded.file)
        .map_err(|r| ReplaceError::Unavailable(r.message_ru()))?;
    if sz != snapshot.size || sha != snapshot.full_sha256 {
        return Err(ReplaceError::ExternallyModified);
    }
    drop(src_guarded);
    let meta = capture_live_metadata(target, &live_stat)?;
    apply_metadata_to_temp(temp_path, &meta)?;
    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    let backup_path = parent.join(make_backup_item_name(parent));
    std::fs::rename(target, &backup_path).map_err(|e| ReplaceError::Io(e.to_string()))?;
    if let Err(e) = std::fs::rename(temp_path, target) {
        let _ = std::fs::rename(&backup_path, target);
        return Err(ReplaceError::Io(e.to_string()));
    }
    match verify_and_rescan_live_replaced(
        target,
        &meta,
        new_tag_bytes.len() as u64,
        snapshot.preserved_len,
        &snapshot.preserved_sha256,
        new_full_sha256,
        post_replace_verify,
    ) {
        Ok(res) => {
            let _ = std::fs::remove_file(&backup_path);
            Ok(res)
        }
        Err(e) => {
            let _ = std::fs::rename(&backup_path, target);
            Err(e)
        }
    }
}

/// Read an exact byte range from disk safely under continuous `DatalessGuard`, verifying the file identity
/// and size haven't drifted (used for on-demand artwork and raw block inspection).
pub fn read_file_slice_safe(
    path: &Path,
    offset: u64,
    len: usize,
) -> Result<Vec<u8>, FsRestriction> {
    let mut guarded = open_readonly_guarded(path)?;
    let bytes = guarded.read_slice(offset, len)?;
    guarded.verify_version(path, &guarded.stat)?;
    Ok(bytes)
}

impl GuardedFile {
    pub fn read_versioned<T, E>(&mut self, path: &Path, read: impl FnOnce(&mut File) -> Result<T, E>) -> Result<Result<T, E>, FsRestriction> {
        let result = read(&mut self.file);
        self.verify_version(path, &self.stat)?;
        Ok(result)
    }

    pub fn read_slice(&mut self, offset: u64, len: usize) -> Result<Vec<u8>, FsRestriction> {
        if offset.saturating_add(len as u64) > self.stat.size {
            return Err(FsRestriction::Unavailable(
                "Диапазон байтов выходит за пределы текущего файла (возможно, файл изменён извне)".into(),
            ));
        }
        self
            .file
            .seek(SeekFrom::Start(offset))
            .map_err(|e| FsRestriction::Unavailable(e.to_string()))?;
        let mut out = vec![0u8; len];
        self.file.read_exact(&mut out).map_err(|e| {
            if is_deadlk_error(&e) {
                FsRestriction::DatalessStub
            } else {
                FsRestriction::Unavailable(e.to_string())
            }
        })?;
        Ok(out)
    }
}

/// Helper to read a file's birth/creation time (`ATTR_CMN_CRTIME`).
#[cfg(target_os = "macos")]
pub fn get_crtime(path: &Path) -> io::Result<libc::timespec> {
    let cpath = path_to_cstring(path)?;
    getattrlist_crtime_cpath(&cpath)
}

/// Unused helper re-export so `CStr` / `bytes_to_hex` imports stay clean.
#[allow(dead_code)]
fn _keep_imports(_: &CStr) -> String {
    bytes_to_hex(&[])
}
