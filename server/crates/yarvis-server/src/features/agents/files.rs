//! Writing the markdown files that define specialists and heads-down
//! routines, for the tools and routes that create one.

use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

#[derive(Debug, thiserror::Error)]
pub enum DefinitionFileError {
    /// A refusal to show the user or the model as is.
    #[error("{0}")]
    Refused(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

/// The folder definitions are read from, created if missing. A symlinked
/// folder is refused: the loader skips one, so a file written through it would
/// never load.
pub fn ensure_definitions_dir(dir: &Path) -> Result<(), DefinitionFileError> {
    std::fs::create_dir_all(dir)?;
    if std::fs::symlink_metadata(dir)?.file_type().is_symlink() {
        return Err(DefinitionFileError::Refused(format!(
            "{} is a symlink",
            dir.display()
        )));
    }
    Ok(())
}

/// Writes a new file, failing if anything is already at `path`, symlinks included.
pub fn create_definition_file(path: &Path, content: &str) -> Result<(), DefinitionFileError> {
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .custom_flags(libc::O_NOFOLLOW)
        .mode(0o600)
        .open(path)
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::AlreadyExists {
                DefinitionFileError::Refused(format!("{} already exists", path.display()))
            } else {
                e.into()
            }
        })?;
    if let Err(e) = file.write_all(content.as_bytes()) {
        // Half a definition would still load, and would block a second try.
        let _ = std::fs::remove_file(path);
        return Err(e.into());
    }
    Ok(())
}
