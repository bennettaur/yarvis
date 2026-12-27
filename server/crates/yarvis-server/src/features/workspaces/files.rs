//! Reading and writing a single file inside a workspace repo's worktree, for
//! the editor tab. Git is not involved: the editor shows the file as it is on
//! disk, which is what the agent working in the worktree is also seeing.

use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};

use axum::http::StatusCode;
use serde::Serialize;
use sha2::{Digest, Sha256};

use super::env_file::holds_filled_secrets;
use crate::error::ApiError;

/// A failure the caller can turn straight into an HTTP status (400, 404 or 409).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct WorktreeFileError {
    pub message: String,
    pub status: StatusCode,
}

impl WorktreeFileError {
    fn new(status: StatusCode, message: &str) -> Self {
        Self {
            message: message.to_string(),
            status,
        }
    }

    fn bad_request(message: &str) -> Self {
        Self::new(StatusCode::BAD_REQUEST, message)
    }

    fn not_found(message: &str) -> Self {
        Self::new(StatusCode::NOT_FOUND, message)
    }
}

impl From<WorktreeFileError> for ApiError {
    fn from(e: WorktreeFileError) -> Self {
        ApiError::new(e.status, e.message)
    }
}

/// Where a file stops being something to open in an editor. Past this it is a
/// build artifact or a data blob: sending it to the frontend costs more than
/// the editing it enables, and CodeMirror holds the whole document in memory.
pub const MAX_FILE_BYTES: u64 = 2_000_000;

/// Why an env file filled in from 1Password isn't sent to a client.
pub const FILLED_SECRETS: &str =
    "this file holds secrets filled in from 1Password, so Yarvis doesn't show it";

/// How far in we look for a NUL byte before calling a file text. Matches what
/// git itself samples when deciding whether a blob is binary.
const BINARY_SNIFF_BYTES: usize = 8_000;

/// Why a file came back without its contents.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum FileUnreadable {
    Binary,
    TooLarge,
    Encoding,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WorktreeFile {
    pub path: String,
    /// UTF-8 text, or `None` when `unreadable` says why there is none.
    pub content: Option<String>,
    pub unreadable: Option<FileUnreadable>,
    /// sha256 of the bytes on disk, handed back on save so a write that would
    /// clobber someone else's edit can be refused. `None` for a file too large
    /// to have been read, which is therefore one nothing can be saved over.
    pub hash: Option<String>,
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WriteResult {
    pub hash: String,
    pub size: u64,
}

/// True when `text` holds a C0 control character or DEL.
pub fn has_control_characters(text: &str) -> bool {
    text.chars().any(|c| c <= '\u{1f}' || c == '\u{7f}')
}

/// The absolute path a worktree-relative path names, refusing anything that
/// leaves the worktree.
///
/// The lexical checks are not defence in depth on their own: the path is
/// chosen by whoever is driving the UI, and a `..` segment or an absolute path
/// would otherwise let the editor read and *write* any file the user's account
/// can reach. A symlink inside the worktree can point out of it just as
/// effectively, so the resolved target is what the containment check is
/// applied to.
pub fn resolve_in_worktree(worktree_path: &Path, path: &str) -> Result<PathBuf, WorktreeFileError> {
    if path.is_empty() {
        return Err(WorktreeFileError::bad_request("path is required"));
    }
    if path.starts_with('/') {
        return Err(WorktreeFileError::bad_request(
            "path must be relative to the worktree",
        ));
    }
    if path
        .split('/')
        .any(|segment| segment == "." || segment == "..")
    {
        return Err(WorktreeFileError::bad_request(
            "path must not escape the worktree",
        ));
    }
    if has_control_characters(path) {
        return Err(WorktreeFileError::bad_request(
            "path must not contain control characters",
        ));
    }
    let root = std::fs::canonicalize(worktree_path)
        .map_err(|_| WorktreeFileError::not_found("worktree not found"))?;
    let full = root.join(path);
    // A path that doesn't exist yet is checked lexically, which is only sound
    // because nothing here creates files: `write_worktree_file` refuses a
    // missing one. Adding create-file support means resolving the parent
    // instead, or a symlinked parent directory becomes an escape.
    let target = std::fs::canonicalize(&full).unwrap_or(full);
    let Ok(inside) = target.strip_prefix(&root) else {
        return Err(WorktreeFileError::bad_request(
            "path must not escape the worktree",
        ));
    };
    // A worktree's `.git` is a regular file holding `gitdir: …`, and rewriting
    // it hands git an attacker-chosen common dir whose hooks and config run on
    // the next git command, in a worktree an agent session runs git in
    // constantly. A nested one (a submodule's) does the same for that
    // submodule.
    //
    // Tested on the *resolved* path, since a symlink `evil -> .git` is a
    // genuine path to it. Every segment, because only the first would miss
    // `vendor/lib/.git`; case-insensitively, because on macOS `.GIT` opens the
    // same file.
    let names_git = inside.components().any(|c| match c {
        Component::Normal(segment) => segment.to_string_lossy().eq_ignore_ascii_case(".git"),
        _ => false,
    });
    if names_git {
        return Err(WorktreeFileError::bad_request(
            "path must not be inside .git",
        ));
    }
    Ok(target)
}

/// The absolute path of a file to create, whose folder must exist. The folder
/// is resolved like any worktree path; the last segment is joined as given, so
/// the caller opens it without following a link.
pub fn resolve_new_in_worktree(
    worktree_path: &Path,
    path: &str,
) -> Result<PathBuf, WorktreeFileError> {
    let (folder, name) = path.rsplit_once('/').unwrap_or(("", path));
    if matches!(name, "" | "." | "..") || name.eq_ignore_ascii_case(".git") {
        return Err(WorktreeFileError::bad_request("path must name a file"));
    }
    if has_control_characters(name) {
        return Err(WorktreeFileError::bad_request(
            "path must not contain control characters",
        ));
    }
    // `/name` splits to an empty folder too, which `resolve_in_worktree` refuses.
    let folder = if folder.is_empty() && !path.starts_with('/') {
        std::fs::canonicalize(worktree_path)
            .map_err(|_| WorktreeFileError::not_found("worktree not found"))?
    } else {
        resolve_in_worktree(worktree_path, folder)?
    };
    if !folder.is_dir() {
        return Err(WorktreeFileError::bad_request(
            "the file's folder doesn't exist in this worktree",
        ));
    }
    Ok(folder.join(name))
}

/// Opens a path already resolved by [`resolve_in_worktree`]. The descriptor is
/// what every later check reads, so nothing can be substituted after the path
/// was vetted. `O_NOFOLLOW` refuses a leaf swapped for a symlink since then.
/// `O_NONBLOCK` because a named pipe left in the worktree would otherwise hang
/// the open until someone writes to it; it is a no-op for regular files, and
/// the caller's `fstat` refuses anything else.
fn open_in_worktree(full: &Path, write: bool) -> Result<File, WorktreeFileError> {
    OpenOptions::new()
        .read(true)
        .write(write)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(full)
        .map_err(|_| WorktreeFileError::not_found("file not found"))
}

fn sha256(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// Whether bytes look binary the way git decides it: a NUL near the start.
pub fn is_binary(bytes: &[u8]) -> bool {
    bytes[..bytes.len().min(BINARY_SNIFF_BYTES)].contains(&0)
}

/// Reads exactly `size` bytes from the start of `file`, or fails: a file that
/// changed length under us is not one to hash or save over.
fn read_whole(file: &mut File, size: u64) -> Result<Vec<u8>, WorktreeFileError> {
    let mut bytes = Vec::with_capacity(size as usize);
    Read::by_ref(file)
        .take(size)
        .read_to_end(&mut bytes)
        .ok()
        .filter(|&n| n as u64 == size)
        .ok_or_else(|| WorktreeFileError::bad_request("file could not be read in full"))?;
    Ok(bytes)
}

/// Reads one file for the editor. Oversized, binary, and non-UTF-8 files come
/// back described rather than as an error, so the tab can say what it is
/// holding.
pub fn read_worktree_file(
    worktree_path: &Path,
    path: &str,
) -> Result<WorktreeFile, WorktreeFileError> {
    let full = resolve_in_worktree(worktree_path, path)?;
    let mut file = open_in_worktree(&full, false)?;
    // Everything is decided from the descriptor, never from a second lookup by
    // path: a stat followed by a read by path lets the leaf be swapped in
    // between, which is how a size cap gets bypassed.
    let stat = file
        .metadata()
        .map_err(|_| WorktreeFileError::not_found("file not found"))?;
    if stat.is_dir() {
        return Err(WorktreeFileError::bad_request("path is a directory"));
    }
    if !stat.is_file() {
        return Err(WorktreeFileError::bad_request("path is not a regular file"));
    }
    if stat.len() > MAX_FILE_BYTES {
        // Reading an oversized file is the cost the cap exists to avoid, and
        // nothing can be saved back over it, so no hash is owed.
        return Ok(WorktreeFile {
            path: path.to_string(),
            content: None,
            unreadable: Some(FileUnreadable::TooLarge),
            hash: None,
            size: stat.len(),
        });
    }

    let bytes = read_whole(&mut file, stat.len())?;
    if holds_filled_secrets(&bytes) {
        return Err(WorktreeFileError::bad_request(FILLED_SECRETS));
    }
    let hash = sha256(&bytes);
    let size = bytes.len() as u64;
    let described = |unreadable| WorktreeFile {
        path: path.to_string(),
        content: None,
        unreadable: Some(unreadable),
        hash: Some(hash.clone()),
        size,
    };
    if is_binary(&bytes) {
        return Ok(described(FileUnreadable::Binary));
    }
    // A lossy decode would turn a Latin-1 byte into U+FFFD, and saving would
    // write that replacement back over every such byte in the file.
    match String::from_utf8(bytes) {
        Ok(content) => Ok(WorktreeFile {
            path: path.to_string(),
            content: Some(content),
            unreadable: None,
            hash: Some(hash),
            size,
        }),
        Err(_) => Ok(described(FileUnreadable::Encoding)),
    }
}

/// Writes an edited file back, refusing the write when the file on disk is no
/// longer what was read. The worktree is shared with an agent session that
/// rewrites files as it works, so a save whose base is stale would silently
/// drop whatever it did; the caller re-reads and merges instead.
///
/// Everything after the path is resolved goes through one file descriptor:
/// re-opening by path between the hash check and the write would let the leaf
/// be swapped for a symlink pointing anywhere. Written in place rather than
/// through a temp file and a rename, which would replace the inode and so
/// lose the file's mode.
///
/// That in-place write is also why a hard-linked file is refused. Containment
/// is established for the *path*, and a second link to the same inode from
/// outside the worktree means the bytes are not where the path says they are.
/// Git cannot store hard links, so nothing checked out is one.
pub fn write_worktree_file(
    worktree_path: &Path,
    path: &str,
    content: &str,
    expected_hash: &str,
) -> Result<WriteResult, WorktreeFileError> {
    let full = resolve_in_worktree(worktree_path, path)?;
    let bytes = content.as_bytes();
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(WorktreeFileError::bad_request("file is too large to save"));
    }

    // Read-write without create: a missing file is a missing file, not a new one.
    let mut file = open_in_worktree(&full, true)?;
    let stat = file
        .metadata()
        .map_err(|_| WorktreeFileError::not_found("file not found"))?;
    if !stat.is_file() {
        return Err(WorktreeFileError::bad_request("path is not a regular file"));
    }
    if stat.nlink() != 1 {
        return Err(WorktreeFileError::bad_request(
            "file has more than one link",
        ));
    }
    if stat.len() > MAX_FILE_BYTES {
        return Err(WorktreeFileError::bad_request("file is too large to edit"));
    }
    let current = read_whole(&mut file, stat.len())?;
    if sha256(&current) != expected_hash {
        return Err(WorktreeFileError::new(
            StatusCode::CONFLICT,
            "file changed on disk since it was opened",
        ));
    }

    // A short write would leave the file truncated to whatever landed, so it
    // is reported rather than answered with a hash for bytes that aren't there.
    let written = file
        .set_len(0)
        .and_then(|()| std::io::Seek::rewind(&mut file))
        .and_then(|()| file.write_all(bytes));
    if written.is_err() {
        return Err(WorktreeFileError::bad_request(
            "file could not be written in full",
        ));
    }
    Ok(WriteResult {
        hash: sha256(bytes),
        size: bytes.len() as u64,
    })
}
