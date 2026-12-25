use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

use axum::http::StatusCode;
use yarvis_server::features::workspaces::files::*;

/// A worktree and a folder beside it, under a canonical temp root: on macOS
/// the temp root is reached through a symlink, and the resolver answers with
/// the real path.
struct Fixture {
    _dir: tempfile::TempDir,
    worktree: PathBuf,
    outside: PathBuf,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let worktree = root.join("worktree");
    let outside = root.join("outside");
    fs::create_dir_all(worktree.join("src")).unwrap();
    fs::create_dir_all(&outside).unwrap();
    Fixture {
        _dir: dir,
        worktree,
        outside,
    }
}

fn status_of<T: std::fmt::Debug>(result: Result<T, WorktreeFileError>) -> StatusCode {
    result.expect_err("did not fail").status
}

fn write(path: &Path, content: impl AsRef<[u8]>) {
    fs::write(path, content).unwrap();
}

// ---- resolveInWorktree ----

#[test]
fn resolves_a_path_inside_the_worktree() {
    let f = fixture();
    write(&f.worktree.join("src/a.ts"), "x");
    assert_eq!(
        resolve_in_worktree(&f.worktree, "src/a.ts").unwrap(),
        f.worktree.join("src/a.ts")
    );
}

#[test]
fn a_new_file_goes_only_in_a_real_folder_of_the_worktree() {
    let f = fixture();
    for (path, full) in [(".env", ".env"), ("src/.env", "src/.env")] {
        assert_eq!(
            resolve_new_in_worktree(&f.worktree, path).unwrap(),
            f.worktree.join(full)
        );
    }
    symlink(&f.outside, f.worktree.join("linked")).unwrap();
    for bad in [
        "",
        "src/",
        "..",
        "../x",
        "src/../x",
        "/x",
        "/etc/x",
        ".GIT",
        ".git/config",
        "linked/.env",
        "missing/.env",
    ] {
        assert_eq!(
            status_of(resolve_new_in_worktree(&f.worktree, bad)),
            StatusCode::BAD_REQUEST,
            "{bad}"
        );
    }
}

#[test]
fn refuses_an_absolute_path() {
    let f = fixture();
    assert_eq!(
        status_of(resolve_in_worktree(&f.worktree, "/etc/passwd")),
        StatusCode::BAD_REQUEST
    );
}

#[test]
fn refuses_a_traversal_segment() {
    let f = fixture();
    assert_eq!(
        status_of(resolve_in_worktree(&f.worktree, "src/../../outside/secret")),
        StatusCode::BAD_REQUEST
    );
}

#[test]
fn refuses_a_path_with_control_characters() {
    let f = fixture();
    assert_eq!(
        status_of(resolve_in_worktree(&f.worktree, "src/a\u{0}.ts")),
        StatusCode::BAD_REQUEST
    );
}

#[test]
fn refuses_the_worktrees_own_git_which_is_a_regular_file_it_could_rewrite() {
    // `git worktree add` writes a `.git` file holding `gitdir: …`; repointing
    // it makes the next git command run hooks and config we don't control.
    let f = fixture();
    write(&f.worktree.join(".git"), "gitdir: /real/gitdir\n");
    assert_eq!(
        status_of(resolve_in_worktree(&f.worktree, ".git")),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        status_of(resolve_in_worktree(&f.worktree, ".git/hooks/pre-commit")),
        StatusCode::BAD_REQUEST
    );
}

#[test]
fn refuses_a_symlink_that_lands_on_git() {
    // Checking the caller's string would pass this: the input names `evil`.
    let f = fixture();
    write(&f.worktree.join(".git"), "gitdir: /real/gitdir\n");
    symlink(f.worktree.join(".git"), f.worktree.join("evil")).unwrap();
    assert_eq!(
        status_of(resolve_in_worktree(&f.worktree, "evil")),
        StatusCode::BAD_REQUEST
    );
}

#[test]
fn refuses_git_however_it_is_cased() {
    // macOS's filesystem is case-insensitive, so `.GIT` opens the same file.
    let f = fixture();
    write(&f.worktree.join(".git"), "gitdir: /real/gitdir\n");
    assert_eq!(
        status_of(resolve_in_worktree(&f.worktree, ".GIT")),
        StatusCode::BAD_REQUEST
    );
}

#[test]
fn refuses_a_nested_git_as_a_submodules_is() {
    let f = fixture();
    fs::create_dir_all(f.worktree.join("vendor/lib")).unwrap();
    write(
        &f.worktree.join("vendor/lib/.git"),
        "gitdir: /real/gitdir\n",
    );
    assert_eq!(
        status_of(resolve_in_worktree(&f.worktree, "vendor/lib/.git")),
        StatusCode::BAD_REQUEST
    );
}

#[test]
fn refuses_a_symlink_pointing_out_of_the_worktree() {
    let f = fixture();
    write(&f.outside.join("secret"), "shh");
    symlink(f.outside.join("secret"), f.worktree.join("escape")).unwrap();
    assert_eq!(
        status_of(resolve_in_worktree(&f.worktree, "escape")),
        StatusCode::BAD_REQUEST
    );
}

#[test]
fn refuses_a_symlinked_folder_holding_git_under_another_case() {
    // A link to a folder whose own `.Git` is the target, so only the resolved
    // path's segments show it.
    let f = fixture();
    fs::create_dir_all(f.worktree.join("vendor/.Git")).unwrap();
    write(&f.worktree.join("vendor/.Git/config"), "x");
    symlink(f.worktree.join("vendor/.Git"), f.worktree.join("plain")).unwrap();
    assert_eq!(
        status_of(resolve_in_worktree(&f.worktree, "plain/config")),
        StatusCode::BAD_REQUEST
    );
}

// ---- readWorktreeFile ----

#[test]
fn returns_the_files_text_and_a_hash() {
    let f = fixture();
    write(&f.worktree.join("src/a.ts"), "const a = 1;\n");
    let file = read_worktree_file(&f.worktree, "src/a.ts").unwrap();
    assert_eq!(file.content.as_deref(), Some("const a = 1;\n"));
    assert_eq!(file.unreadable, None);
    let hash = file.hash.unwrap();
    assert!(
        hash.len() == 64
            && hash
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    );
    assert_eq!(file.size, 13);
}

#[test]
fn describes_a_binary_file_rather_than_returning_its_bytes() {
    let f = fixture();
    write(&f.worktree.join("logo.png"), [0x89, 0x50, 0x00, 0x01]);
    let file = read_worktree_file(&f.worktree, "logo.png").unwrap();
    assert_eq!(file.unreadable, Some(FileUnreadable::Binary));
    assert_eq!(file.content, None);
}

#[test]
fn describes_a_file_past_the_size_cap_rather_than_reading_it() {
    let f = fixture();
    write(
        &f.worktree.join("big.txt"),
        "a".repeat(MAX_FILE_BYTES as usize + 1),
    );
    let file = read_worktree_file(&f.worktree, "big.txt").unwrap();
    assert_eq!(file.unreadable, Some(FileUnreadable::TooLarge));
    assert_eq!(file.content, None);
}

#[test]
fn describes_a_file_that_is_not_valid_utf8_rather_than_decoding_it_lossily() {
    // Latin-1 "café": decoding would turn 0xE9 into U+FFFD, and a save would
    // write that replacement back over it.
    let f = fixture();
    write(
        &f.worktree.join("latin1.txt"),
        [0x63, 0x61, 0x66, 0xe9, 0x0a],
    );
    let file = read_worktree_file(&f.worktree, "latin1.txt").unwrap();
    assert_eq!(file.unreadable, Some(FileUnreadable::Encoding));
    assert_eq!(file.content, None);
}

#[test]
fn _404s_on_a_missing_file() {
    let f = fixture();
    assert_eq!(
        status_of(read_worktree_file(&f.worktree, "src/missing.ts")),
        StatusCode::NOT_FOUND
    );
}

#[test]
fn refuses_a_named_pipe_rather_than_blocking_on_it() {
    // Opening a FIFO for reading waits for a writer, which would wedge the
    // request; the open is non-blocking and the descriptor is then rejected.
    let f = fixture();
    let status = std::process::Command::new("mkfifo")
        .arg(f.worktree.join("pipe"))
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(
        status_of(read_worktree_file(&f.worktree, "pipe")),
        StatusCode::BAD_REQUEST
    );
}

#[test]
fn _400s_on_a_directory() {
    let f = fixture();
    assert_eq!(
        status_of(read_worktree_file(&f.worktree, "src")),
        StatusCode::BAD_REQUEST
    );
}

// ---- writeWorktreeFile ----

#[test]
fn writes_the_file_when_the_hash_still_matches() {
    let f = fixture();
    let path = f.worktree.join("src/a.ts");
    write(&path, "old\n");
    let before = read_worktree_file(&f.worktree, "src/a.ts").unwrap();

    let result =
        write_worktree_file(&f.worktree, "src/a.ts", "new\n", &before.hash.unwrap()).unwrap();

    assert_eq!(fs::read_to_string(&path).unwrap(), "new\n");
    assert_eq!(
        Some(result.hash),
        read_worktree_file(&f.worktree, "src/a.ts").unwrap().hash
    );
    assert_eq!(result.size, 4);
}

#[test]
fn _409s_when_the_file_changed_on_disk_since_it_was_read() {
    let f = fixture();
    write(&f.worktree.join("src/a.ts"), "old\n");
    let before = read_worktree_file(&f.worktree, "src/a.ts").unwrap();
    write(&f.worktree.join("src/a.ts"), "someone else\n");

    assert_eq!(
        status_of(write_worktree_file(
            &f.worktree,
            "src/a.ts",
            "mine\n",
            &before.hash.unwrap()
        )),
        StatusCode::CONFLICT
    );
    assert_eq!(
        fs::read_to_string(f.worktree.join("src/a.ts")).unwrap(),
        "someone else\n"
    );
}

#[test]
fn refuses_a_file_hard_linked_to_one_outside_the_worktree() {
    // realpath cannot see a second link: there is one inode, and its path
    // inside the worktree is genuine. Writing in place would land on the
    // outside file.
    let f = fixture();
    write(&f.outside.join("secret"), "shh\n");
    fs::hard_link(f.outside.join("secret"), f.worktree.join("linked")).unwrap();
    let before = read_worktree_file(&f.worktree, "linked").unwrap();

    assert_eq!(
        status_of(write_worktree_file(
            &f.worktree,
            "linked",
            "mine\n",
            &before.hash.unwrap()
        )),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        fs::read_to_string(f.outside.join("secret")).unwrap(),
        "shh\n"
    );
}

#[test]
fn refuses_content_past_the_byte_cap_and_leaves_the_file_alone() {
    let f = fixture();
    write(&f.worktree.join("src/a.ts"), "old\n");
    let before = read_worktree_file(&f.worktree, "src/a.ts").unwrap();

    let oversized = "a".repeat(MAX_FILE_BYTES as usize + 1);
    assert_eq!(
        status_of(write_worktree_file(
            &f.worktree,
            "src/a.ts",
            &oversized,
            &before.hash.unwrap()
        )),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        fs::read_to_string(f.worktree.join("src/a.ts")).unwrap(),
        "old\n"
    );
}

#[test]
fn _404s_rather_than_creating_a_file_that_isnt_there() {
    let f = fixture();
    assert_eq!(
        status_of(write_worktree_file(&f.worktree, "src/new.ts", "x", "")),
        StatusCode::NOT_FOUND
    );
    assert!(!f.worktree.join("src/new.ts").exists());
}

#[test]
fn refuses_a_write_that_escapes_the_worktree() {
    let f = fixture();
    write(&f.outside.join("secret"), "shh");
    assert_eq!(
        status_of(write_worktree_file(
            &f.worktree,
            "../outside/secret",
            "x",
            ""
        )),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(fs::read_to_string(f.outside.join("secret")).unwrap(), "shh");
}

#[test]
fn refuses_a_write_through_a_dangling_symlink() {
    // A link to a file that doesn't exist yet is checked lexically, and the
    // open must not create its target.
    let f = fixture();
    symlink(f.outside.join("planted"), f.worktree.join("dangling")).unwrap();
    assert_eq!(
        status_of(write_worktree_file(&f.worktree, "dangling", "x", "")),
        StatusCode::NOT_FOUND
    );
    assert!(!f.outside.join("planted").exists());
}
