//! Runs git and gh for the server. Every command gets the hardened
//! environment, and a clone or worktree whose git data holds a symlink is
//! refused before git runs on it. Reads no settings and no database.
