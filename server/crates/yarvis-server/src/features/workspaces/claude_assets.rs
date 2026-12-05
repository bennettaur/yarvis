//! Copies each workspace repo's `.claude/skills` and `.claude/agents` entries
//! up into the workspace root's own `.claude` directory.
//! Ported from `sidecar/src/workspaces/claudeAssets.ts`.
//!
//! Claude Code only discovers skills and agents under the directory it starts
//! in, and a workspace root sits one level above the repos, so a repo's own
//! skills are invisible to the session. The `skills.paths`/`agents.paths`
//! settings keys look like the fix but load nothing. Copying is what makes
//! them available.

use std::collections::{HashMap, HashSet};
use std::fs::OpenOptions;
use std::io::{Read, Seek, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AssetKind {
    Skills,
    Agents,
}

impl AssetKind {
    pub const ALL: [AssetKind; 2] = [AssetKind::Skills, AssetKind::Agents];

    pub fn dir_name(self) -> &'static str {
        match self {
            Self::Skills => "skills",
            Self::Agents => "agents",
        }
    }
}

/// Records the copies we made so the next provision removes exactly those and
/// leaves anything the user put in the workspace root by hand alone.
const MANIFEST_FILE: &str = ".yarvis-copied.json";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetEntry {
    /// Name on disk: a skill directory, or an agent `.md` file.
    pub entry: String,
    /// What Claude Code addresses the entry by: a skill's directory name, an
    /// agent's declared `name`. Collisions are decided on this, not on the
    /// filename: `reviewer.md` and `code-reviewer.md` can both declare
    /// `name: reviewer`, and only one of them can answer to it.
    pub id: String,
}

impl AssetEntry {
    pub fn new(entry: &str, id: &str) -> Self {
        Self {
            entry: entry.into(),
            id: id.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoAssets {
    /// The repo's worktree directory name, prepended to disambiguate a clash.
    pub prefix: String,
    /// The repo's `.claude/<kind>` directory.
    pub source_dir: PathBuf,
    pub entries: Vec<AssetEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedCopy {
    pub prefix: String,
    pub source_dir: PathBuf,
    pub entry: String,
    pub id: String,
    /// Name the entry gets in the workspace root: `entry`, or a prefixed form.
    pub name: String,
    /// Identity the copy answers to: `id`, prefixed alongside `name`.
    pub declared_id: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AssetPlan {
    pub copies: Vec<PlannedCopy>,
    pub skipped: Vec<PlannedCopy>,
}

/// Decides what each repo's entries are called once they all live in one
/// directory. An identity offered by more than one repo, or already claimed by
/// an entry we don't manage, is prefixed with the repo's directory name, for
/// *every* repo offering it, so the outcome doesn't depend on repo order. A
/// contested identity renames the copy on disk too, since a renamed file still
/// declaring the old identity would collide as before. A contested *filename*
/// alone renames only the file: the identities never clashed, and renaming one
/// would break whatever referenced it. An entry whose prefixed name is taken
/// too is skipped rather than overwriting the copy that got there first.
pub fn plan_asset_copies(repos: &[RepoAssets], taken: &[AssetEntry]) -> AssetPlan {
    let mut id_offers: HashMap<&str, usize> = HashMap::new();
    let mut name_offers: HashMap<&str, usize> = HashMap::new();
    for entry in repos.iter().flat_map(|r| &r.entries) {
        *id_offers.entry(&entry.id).or_default() += 1;
        *name_offers.entry(&entry.entry).or_default() += 1;
    }

    let taken_ids: HashSet<&str> = taken.iter().map(|e| e.id.as_str()).collect();
    let taken_names: HashSet<&str> = taken.iter().map(|e| e.entry.as_str()).collect();
    let mut claimed_names: HashSet<String> = taken_names.iter().map(|s| s.to_string()).collect();
    let mut claimed_ids: HashSet<String> = taken_ids.iter().map(|s| s.to_string()).collect();
    let mut plan = AssetPlan::default();

    for repo in repos {
        for AssetEntry { entry, id } in &repo.entries {
            let id_contested = id_offers[id.as_str()] > 1 || taken_ids.contains(id.as_str());
            let name_contested =
                name_offers[entry.as_str()] > 1 || taken_names.contains(entry.as_str());
            let planned = PlannedCopy {
                prefix: repo.prefix.clone(),
                source_dir: repo.source_dir.clone(),
                entry: entry.clone(),
                id: id.clone(),
                name: if id_contested || name_contested {
                    format!("{}-{entry}", repo.prefix)
                } else {
                    entry.clone()
                },
                declared_id: if id_contested {
                    format!("{}-{id}", repo.prefix)
                } else {
                    id.clone()
                },
            };
            if claimed_names.contains(&planned.name) || claimed_ids.contains(&planned.declared_id) {
                plan.skipped.push(planned);
                continue;
            }
            claimed_names.insert(planned.name.clone());
            claimed_ids.insert(planned.declared_id.clone());
            plan.copies.push(planned);
        }
    }
    plan
}

/// Entries of `dir` shaped like the kind asks for, or none when it is missing
/// or unreadable. Dotfiles are skipped: neither a skill nor an agent is one,
/// and our own manifest lives in the directory we copy into.
///
/// A symlink is refused outright. A copy of one would still point at the
/// source's target, so writing the copy's frontmatter would rewrite that
/// target, any file the user can write. The entries come out of a checked-out
/// repo, so this is reachable by anyone who can push to one.
fn read_entries(dir: &Path, kind: AssetKind) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .filter_map(Result::ok)
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            // `file_type` doesn't follow links, so a symlink is neither a
            // directory nor a file here.
            let file_type = e.file_type().ok()?;
            let shaped = match kind {
                AssetKind::Skills => file_type.is_dir(),
                AssetKind::Agents => file_type.is_file() && name.ends_with(".md"),
            };
            (!name.starts_with('.') && shaped).then_some(name)
        })
        .collect();
    // readdir order is the filesystem's; sorting keeps plans stable.
    names.sort();
    names
}

static FRONTMATTER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(---\r?\n)((?s:.*?))(\r?\n---)").expect("frontmatter pattern"));
static NAME_FIELD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^name:\s*(.+?)\s*$").expect("name pattern"));
static NAME_LINE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^name:[^\r\n]*").expect("name line pattern"));

/// The `name` an agent definition declares, or `None` when it declares none.
fn declared_name(file: &Path) -> Option<String> {
    let content = std::fs::read_to_string(file).ok()?;
    let fields = FRONTMATTER.captures(&content)?.get(2)?.as_str().to_string();
    let name = NAME_FIELD.captures(&fields)?.get(1)?.as_str();
    let name = name.strip_prefix(['"', '\'']).unwrap_or(name);
    let name = name.strip_suffix(['"', '\'']).unwrap_or(name);
    (!name.is_empty()).then(|| name.to_string())
}

/// Entries of an asset directory paired with the identity each answers to.
fn read_asset_entries(dir: &Path, kind: AssetKind) -> Vec<AssetEntry> {
    read_entries(dir, kind)
        .into_iter()
        .map(|entry| {
            let id = match kind {
                AssetKind::Skills => entry.clone(),
                AssetKind::Agents => declared_name(&dir.join(&entry))
                    .unwrap_or_else(|| entry.trim_end_matches(".md").to_string()),
            };
            AssetEntry { entry, id }
        })
        .collect()
}

/// What each kind's directory holds after a sync.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CopiedAssets {
    pub skills: Vec<String>,
    pub agents: Vec<String>,
}

impl CopiedAssets {
    fn of(&self, kind: AssetKind) -> &Vec<String> {
        match kind {
            AssetKind::Skills => &self.skills,
            AssetKind::Agents => &self.agents,
        }
    }

    fn of_mut(&mut self, kind: AssetKind) -> &mut Vec<String> {
        match kind {
            AssetKind::Skills => &mut self.skills,
            AssetKind::Agents => &mut self.agents,
        }
    }
}

/// The disambiguating prefix for a repo: its worktree directory name, reduced
/// to the characters Claude Code accepts in a skill name. A repo called
/// `docs.site` would otherwise produce a copy that exists but never loads.
fn prefix_for(worktree: &Path) -> String {
    let base = worktree
        .file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let mut prefix = String::new();
    for c in base.chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            prefix.push(c);
        } else if !prefix.ends_with('-') {
            prefix.push('-');
        }
    }
    let prefix = prefix.trim_matches('-');
    if prefix.is_empty() {
        "repo".into()
    } else {
        prefix.into()
    }
}

/// True for a name that stays inside the directory it is resolved against.
fn is_plain_entry_name(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains('/') && !name.contains('\\')
}

/// Reads the previous run's manifest. Anything but a plain entry name is
/// dropped: it can only come from a hand-edited file, and every name here is
/// about to be removed recursively, where `..` alone would take the whole
/// `.claude` directory, settings and all.
fn read_manifest(file: &Path) -> CopiedAssets {
    let mut manifest = CopiedAssets::default();
    let parsed: Value = match std::fs::read(file) {
        Ok(bytes) => match serde_json::from_slice(&bytes) {
            Ok(value) => value,
            Err(e) => {
                tracing::error!("[workspaces] unreadable {}: {e}", file.display());
                return manifest;
            }
        },
        Err(e) => {
            if e.kind() != std::io::ErrorKind::NotFound {
                tracing::error!("[workspaces] unreadable {}: {e}", file.display());
            }
            return manifest;
        }
    };
    for kind in AssetKind::ALL {
        let Some(names) = parsed.get(kind.dir_name()).and_then(Value::as_array) else {
            continue;
        };
        *manifest.of_mut(kind) = names
            .iter()
            .filter_map(Value::as_str)
            .filter(|n| is_plain_entry_name(n))
            .map(String::from)
            .collect();
    }
    manifest
}

/// Files in a workspace root's `.claude` that are Yarvis's or Claude Code's
/// own: the manifest, the generated settings, and what Claude Code writes
/// itself (`.cc-writes`, and `settings.local.json` for "don't ask again"
/// answers, which only apply to this workspace).
const CLAUDE_OWN_FILES: [&str; 4] = [
    MANIFEST_FILE,
    "settings.json",
    "settings.local.json",
    ".cc-writes",
];

/// What in a workspace root's `.claude` is the user's rather than Yarvis's, as
/// paths relative to `.claude`: anything but [`CLAUDE_OWN_FILES`] and the
/// copies the manifest lists.
pub fn user_claude_entries(root_path: &Path) -> Vec<String> {
    let claude_dir = root_path.join(".claude");
    let Ok(names) = std::fs::read_dir(&claude_dir) else {
        return Vec::new();
    };
    let copied = read_manifest(&claude_dir.join(MANIFEST_FILE));
    let mut found = Vec::new();
    for name in names.filter_map(Result::ok) {
        let name = name.file_name().to_string_lossy().into_owned();
        if CLAUDE_OWN_FILES.contains(&name.as_str()) {
            continue;
        }
        let Some(kind) = AssetKind::ALL.into_iter().find(|k| k.dir_name() == name) else {
            found.push(name);
            continue;
        };
        let Ok(entries) = std::fs::read_dir(claude_dir.join(kind.dir_name())) else {
            found.push(name);
            continue;
        };
        let listed: HashSet<&String> = copied.of(kind).iter().collect();
        for entry in entries.filter_map(Result::ok) {
            let entry = entry.file_name().to_string_lossy().into_owned();
            if !listed.contains(&entry) {
                found.push(format!("{}/{entry}", kind.dir_name()));
            }
        }
    }
    found
}

/// Points a renamed copy's frontmatter `name` at the name it now answers to.
/// A skill is addressed by its directory name and an agent by its frontmatter
/// `name`, so this is cosmetic for skills and load-bearing for agents.
fn align_frontmatter_name(copied_path: &Path, kind: AssetKind, declared: &str) {
    let file = match kind {
        AssetKind::Skills => copied_path.join("SKILL.md"),
        AssetKind::Agents => copied_path.to_path_buf(),
    };
    // `O_NOFOLLOW` rather than an lstat first: the copy's own SKILL.md can be
    // a symlink even when its directory was not, and a check by path followed
    // by a write by path lets the leaf be swapped in between. Every later step
    // reads the descriptor. `O_NONBLOCK` so a fifo committed to a repo can't
    // wedge provisioning on the open.
    let Ok(mut fd) = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&file)
    else {
        // Missing, a symlink, or not something we may write: nothing to rename.
        return;
    };
    if let Err(e) = rewrite_name(&mut fd, declared) {
        tracing::error!(
            "[workspaces] could not rename {} entry in {}: {e}",
            kind.dir_name(),
            file.display()
        );
    }
}

fn rewrite_name(fd: &mut std::fs::File, declared: &str) -> std::io::Result<()> {
    let stat = fd.metadata()?;
    if !stat.is_file() {
        return Ok(());
    }
    let mut bytes = Vec::with_capacity(stat.len() as usize);
    Read::by_ref(fd).take(stat.len()).read_to_end(&mut bytes)?;
    if bytes.len() as u64 != stat.len() {
        return Ok(());
    }
    let Ok(content) = String::from_utf8(bytes) else {
        return Ok(());
    };
    let Some(caps) = FRONTMATTER.captures(&content) else {
        return Ok(());
    };
    let (block, opener, fields, closing) = (&caps[0], &caps[1], &caps[2], &caps[3]);
    // A definition that declares no name is given one, so the copies are
    // distinct whatever the loader falls back to.
    let replacement = format!("name: {declared}");
    let renamed = if NAME_LINE.is_match(fields) {
        NAME_LINE
            .replacen(fields, 1, regex::NoExpand(&replacement))
            .into_owned()
    } else {
        format!("{replacement}\n{fields}")
    };
    if renamed == fields {
        return Ok(());
    }
    let out = format!("{opener}{renamed}{closing}{}", &content[block.len()..]);
    fd.set_len(0)?;
    fd.rewind()?;
    fd.write_all(out.as_bytes())
}

/// The ids of copies that hide one of the user's own global definitions, each
/// logged. Claude Code prefers the project's over `~/.claude`'s, so a repo
/// shipping a skill the user already has quietly takes its place for the whole
/// workspace, and nothing else would say so.
pub fn warn_on_shadowed_globals(
    kind: AssetKind,
    copies: &[PlannedCopy],
    global_root: &Path,
) -> Vec<String> {
    let global_ids: HashSet<String> = read_asset_entries(&global_root.join(kind.dir_name()), kind)
        .into_iter()
        .map(|e| e.id)
        .collect();
    copies
        .iter()
        .filter(|copy| global_ids.contains(&copy.declared_id))
        .map(|copy| {
            tracing::error!(
                "[workspaces] {} {} from {} shadows the one in ~/.claude",
                kind.dir_name(),
                copy.declared_id,
                copy.prefix
            );
            copy.declared_id.clone()
        })
        .collect()
}

/// Copies a file or directory without following symlinks: a link inside a
/// skill directory is recreated as the same link, as `cpSync` with
/// `dereference: false` did. `align_frontmatter_name` refuses to write through
/// one.
fn copy_tree(from: &Path, to: &Path) -> std::io::Result<()> {
    let meta = std::fs::symlink_metadata(from)?;
    if meta.file_type().is_symlink() {
        let target = std::fs::read_link(from)?;
        return std::os::unix::fs::symlink(target, to);
    }
    if meta.is_dir() {
        std::fs::create_dir_all(to)?;
        for entry in std::fs::read_dir(from)? {
            let entry = entry?;
            copy_tree(&entry.path(), &to.join(entry.file_name()))?;
        }
        return Ok(());
    }
    if meta.is_file() {
        std::fs::copy(from, to)?;
    }
    // Sockets, fifos and devices aren't part of a skill.
    Ok(())
}

fn remove_entry(path: &Path) -> std::io::Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => std::fs::remove_dir_all(path),
        Ok(_) => std::fs::remove_file(path),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

/// The user's own `~/.claude`, whose definitions a copy can shadow.
fn global_claude_root() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default()
        .join(".claude")
}

/// (Re)copies every repo's skills and agents into `<root_path>/.claude` and
/// answers with what now lives there. Idempotent: the previous run's copies
/// are removed first, so a repo dropped from the workspace takes its skills
/// with it. Best-effort: a failure is logged, never fatal to provisioning.
pub fn sync_claude_assets(root_path: &Path, repo_worktree_paths: &[PathBuf]) -> CopiedAssets {
    sync_claude_assets_with(root_path, repo_worktree_paths, &global_claude_root())
}

/// [`sync_claude_assets`] with the user's global `.claude` named, for tests.
pub fn sync_claude_assets_with(
    root_path: &Path,
    repo_worktree_paths: &[PathBuf],
    global_root: &Path,
) -> CopiedAssets {
    let mut written = CopiedAssets::default();
    let claude_dir = root_path.join(".claude");
    let manifest_file = claude_dir.join(MANIFEST_FILE);
    if let Err(e) = sync_into(&claude_dir, repo_worktree_paths, global_root, &mut written) {
        tracing::error!("[workspaces] failed to copy repo skills/agents: {e}");
    }
    // Written even when the run failed part-way, so the copies already
    // recorded are still cleaned up next time.
    let manifest = serde_json::to_string_pretty(&written).map(|mut s| {
        s.push('\n');
        s
    });
    if let Err(e) = manifest
        .map_err(std::io::Error::other)
        .and_then(|text| std::fs::write(&manifest_file, text))
    {
        tracing::error!(
            "[workspaces] failed to record copied skills/agents in {}: {e}",
            manifest_file.display()
        );
    }
    written
}

fn sync_into(
    claude_dir: &Path,
    repo_worktree_paths: &[PathBuf],
    global_root: &Path,
    written: &mut CopiedAssets,
) -> std::io::Result<()> {
    let previous = read_manifest(&claude_dir.join(MANIFEST_FILE));
    std::fs::create_dir_all(claude_dir)?;

    for kind in AssetKind::ALL {
        let dest_dir = claude_dir.join(kind.dir_name());
        for name in previous.of(kind) {
            if let Err(e) = remove_entry(&dest_dir.join(name)) {
                // Kept in the manifest so the next run tries again. Dropped, it
                // would read back as one of the user's own and outlive its repo.
                tracing::error!(
                    "[workspaces] could not remove stale {} entry {name}: {e}",
                    kind.dir_name()
                );
                written.of_mut(kind).push(name.clone());
            }
        }

        let repos: Vec<RepoAssets> = repo_worktree_paths
            .iter()
            .filter_map(|worktree| {
                let source_dir = worktree.join(".claude").join(kind.dir_name());
                let entries = read_asset_entries(&source_dir, kind);
                (!entries.is_empty()).then(|| RepoAssets {
                    prefix: prefix_for(worktree),
                    source_dir,
                    entries,
                })
            })
            .collect();
        if repos.is_empty() {
            continue;
        }

        // Whatever survived the removal above is the user's own; it keeps its name.
        let plan = plan_asset_copies(&repos, &read_asset_entries(&dest_dir, kind));
        std::fs::create_dir_all(&dest_dir)?;
        for copy in &plan.copies {
            let dest = dest_dir.join(&copy.name);
            // Recorded before the copy: one that fails part-way leaves a
            // partial entry behind, which must not read back next run as the
            // user's own. A name that never landed costs nothing to remove.
            written.of_mut(kind).push(copy.name.clone());
            copy_tree(&copy.source_dir.join(&copy.entry), &dest)?;
            if copy.declared_id != copy.id {
                align_frontmatter_name(&dest, kind, &copy.declared_id);
            }
        }
        warn_on_shadowed_globals(kind, &plan.copies, global_root);
        for copy in &plan.skipped {
            tracing::error!(
                "[workspaces] skipped {} entry {} from {}: {} is taken",
                kind.dir_name(),
                copy.entry,
                copy.prefix,
                copy.name
            );
        }
    }
    Ok(())
}
