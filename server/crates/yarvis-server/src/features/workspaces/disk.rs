//! Disk space for workspaces: the free space on the volumes agents fill, the
//! largest build folders in workspaces, the user-triggered cleanup of those
//! that belong to archived or merged workspaces, and the `disk-watchdog` job
//! that rings the attention bell when space runs low.
//!
//! Nothing here deletes on its own. The only deletion is
//! [`clean_build_folders`], from the user's click, and it removes only build
//! folders the server finds itself (a Cargo `target/` beside a `Cargo.toml`, a
//! SwiftPM `.build/` beside a `Package.swift`) inside a workspace that is
//! archived or whose every repo's PR has merged. Whatever is deleted is a
//! cache the next build recreates.

use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::extract::State;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;

use super::service::{self, WorkspaceStatus, WorkspaceSummary};
use crate::AppState;
use crate::disk::{self, Level, Thresholds, Volume};
use crate::error::{ApiError, ApiResult};
use crate::features::attention::raise::{
    RaisableKind, RaiseAttention, raise_attention, resolve_raised_attention,
};
use crate::features::attention::service::{AttentionCategory, AttentionSource};
use crate::features::jobs::schedule::JobSchedule;
use crate::features::jobs::scheduler::{JobDefinition, JobLane, JobResult};

/// Dedupe key of the low-space attention item.
const LOW_SPACE_KEY: &str = "disk:low-space";

/// How deep below a workspace folder build folders are looked for. Deep
/// enough for `<workspace>/<worktree>/apps/macos/.build`, shallow enough that
/// a scan doesn't wander a whole source tree.
const MAX_SCAN_DEPTH: usize = 4;

/// Folders never descended into while looking: a dependency tree holds no
/// build folder of the workspace's own, and a build folder is measured, not
/// searched.
const SKIPPED_DIRS: &[&str] = &["node_modules", "target"];

/// `/api/sidecar/api/workspaces/disk`.
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/disk", get(status))
        .route("/disk/build-folders", get(build_folders))
        .route("/disk/build-folders/clean", post(clean))
}

/// The paths whose volumes are watched: the workspaces folder, where every
/// worktree builds, and the temp folder, which builds and agents also fill.
fn watched_paths(state: &AppState) -> Vec<PathBuf> {
    vec![state.workspaces.root().to_path_buf(), std::env::temp_dir()]
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DiskStatus {
    volumes: Vec<Volume>,
    thresholds: Thresholds,
    /// The tightest volume's level.
    level: Level,
}

fn read_status(state: &AppState) -> DiskStatus {
    let thresholds = Thresholds::from_settings(&state.settings.snapshot());
    let volumes = disk::volumes_of(&watched_paths(state));
    let level = disk::tightest(&volumes).map_or(Level::Ok, |v| thresholds.level(v.available_bytes));
    DiskStatus {
        volumes,
        thresholds,
        level,
    }
}

async fn status(State(state): State<AppState>) -> ApiResult<Json<DiskStatus>> {
    let status = tokio::task::spawn_blocking(move || read_status(&state))
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(status))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum BuildKind {
    Cargo,
    Swiftpm,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum CleanReason {
    Archived,
    Merged,
}

/// Why a workspace's build folders may be cleaned, or `None` while it may
/// still need them. Merged means every repo has a PR and every one of those
/// (the repo's main PR, see `prs.rs`) has merged.
fn clean_reason(
    status: WorkspaceStatus,
    repo_count: usize,
    pr_states: &[Option<&str>],
) -> Option<CleanReason> {
    match status {
        WorkspaceStatus::Archived => Some(CleanReason::Archived),
        WorkspaceStatus::Active | WorkspaceStatus::Error => {
            // A repo with no PR yet has work nobody merged, so every repo
            // needs one.
            let merged = repo_count > 0
                && pr_states.len() == repo_count
                && pr_states.iter().all(|s| *s == Some("merged"));
            merged.then_some(CleanReason::Merged)
        }
        // Mid-change: provisioning or teardown owns the folder right now.
        WorkspaceStatus::Creating | WorkspaceStatus::Archiving => None,
    }
}

fn summary_clean_reason(workspace: &WorkspaceSummary) -> Option<CleanReason> {
    let states: Vec<Option<&str>> = workspace
        .prs
        .iter()
        .map(|pr| pr.pr_state.as_deref())
        .collect();
    clean_reason(workspace.status, workspace.repo_names.len(), &states)
}

/// A build folder found in a workspace, with its size.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct BuildFolder {
    workspace_id: Uuid,
    workspace_name: String,
    workspace_status: WorkspaceStatus,
    /// Set when the cleanup may remove it.
    clean_reason: Option<CleanReason>,
    path: PathBuf,
    kind: BuildKind,
    bytes: u64,
}

/// A folder and the bytes it holds.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct SizedFolder {
    path: PathBuf,
    bytes: u64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct BuildFolderScan {
    /// Largest first.
    folders: Vec<BuildFolder>,
    /// `sharedCargoTargetDir`'s size, when it is set and exists. Never
    /// cleaned from here: every workspace builds into it.
    shared_cargo_target: Option<SizedFolder>,
}

/// The workspace's folder, when it exists and lies inside the workspaces
/// folder. A row's `root_path` is trusted no further than that, since a
/// cleanup deletes below it.
fn contained_folder(workspaces_root: &Path, root_path: &str) -> Option<PathBuf> {
    let root = std::fs::canonicalize(workspaces_root).ok()?;
    let folder = std::fs::canonicalize(root_path).ok()?;
    (folder != root && folder.starts_with(&root)).then_some(folder)
}

/// A real directory at `path`, never one reached through a symlink.
fn is_real_dir(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_dir())
}

/// The Cargo and SwiftPM build folders at or below `dir`, up to `depth`
/// levels down. Hidden folders, symlinks and [`SKIPPED_DIRS`] aren't entered.
fn find_build_folders(dir: &Path, depth: usize, out: &mut Vec<(PathBuf, BuildKind)>) {
    for (manifest, folder, kind) in [
        ("Cargo.toml", "target", BuildKind::Cargo),
        ("Package.swift", ".build", BuildKind::Swiftpm),
    ] {
        let build = dir.join(folder);
        if dir.join(manifest).is_file() && is_real_dir(&build) {
            out.push((build, kind));
        }
    }
    if depth == 0 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with('.') || SKIPPED_DIRS.contains(&name.as_ref()) {
            continue;
        }
        // `file_type` doesn't follow symlinks, so a link out of the tree is
        // never walked.
        if entry.file_type().is_ok_and(|t| t.is_dir()) {
            find_build_folders(&entry.path(), depth - 1, out);
        }
    }
}

/// Bytes allocated under `path`, symlinks not followed. Unreadable entries
/// count as nothing rather than failing the scan.
fn allocated_bytes(path: &Path) -> u64 {
    let mut total = 0u64;
    let mut stack = vec![path.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            total = total.saturating_add(meta.blocks().saturating_mul(512));
            if meta.file_type().is_dir() {
                stack.push(entry.path());
            }
        }
    }
    total
}

/// One workspace's build folders, measured.
fn scan_workspace(workspaces_root: &Path, workspace: &WorkspaceSummary) -> Vec<BuildFolder> {
    let Some(folder) = contained_folder(workspaces_root, &workspace.root_path) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    find_build_folders(&folder, MAX_SCAN_DEPTH, &mut found);
    let clean_reason = summary_clean_reason(workspace);
    found
        .into_iter()
        .map(|(path, kind)| BuildFolder {
            workspace_id: workspace.id,
            workspace_name: workspace.name.clone(),
            workspace_status: workspace.status,
            clean_reason,
            bytes: allocated_bytes(&path),
            path,
            kind,
        })
        .collect()
}

fn scan(
    workspaces_root: &Path,
    workspaces: &[WorkspaceSummary],
    shared: Option<String>,
) -> BuildFolderScan {
    let mut folders: Vec<BuildFolder> = workspaces
        .iter()
        .flat_map(|w| scan_workspace(workspaces_root, w))
        .collect();
    folders.sort_by_key(|f| std::cmp::Reverse(f.bytes));
    let shared_cargo_target = shared
        .map(PathBuf::from)
        .filter(|p| is_real_dir(p))
        .map(|path| SizedFolder {
            bytes: allocated_bytes(&path),
            path,
        });
    BuildFolderScan {
        folders,
        shared_cargo_target,
    }
}

async fn build_folders(State(state): State<AppState>) -> ApiResult<Json<BuildFolderScan>> {
    let workspaces = service::list_workspaces(&state, false)
        .await
        .map_err(ApiError::from)?;
    let root = state.workspaces.root().to_path_buf();
    let shared = state.settings.snapshot().shared_cargo_target_dir;
    let result = tokio::task::spawn_blocking(move || scan(&root, &workspaces, shared))
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(result))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CleanBody {
    /// The workspaces whose build folders the user chose to clean. Each is
    /// checked again here; one that no longer qualifies is skipped.
    workspace_ids: Vec<Uuid>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Skipped {
    workspace_id: Uuid,
    reason: &'static str,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct CleanError {
    path: PathBuf,
    message: String,
}

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct CleanOutcome {
    removed: Vec<SizedFolder>,
    /// Workspaces asked for that weren't cleaned, and why.
    skipped: Vec<Skipped>,
    errors: Vec<CleanError>,
    freed_bytes: u64,
}

/// Removes the build folders of the asked-for workspaces that are archived or
/// merged. Each folder is found again by the server's own walk, never taken
/// from the request.
fn clean_build_folders(
    workspaces_root: &Path,
    workspaces: &[WorkspaceSummary],
    asked: &[Uuid],
    shared_cargo_target: Option<&Path>,
) -> CleanOutcome {
    // Every workspace builds into it, so it is never one workspace's to clean,
    // even when the user put it inside one.
    let shared = shared_cargo_target.and_then(|p| std::fs::canonicalize(p).ok());
    let mut outcome = CleanOutcome::default();
    for id in asked {
        let Some(workspace) = workspaces.iter().find(|w| w.id == *id) else {
            outcome.skipped.push(Skipped {
                workspace_id: *id,
                reason: "no such workspace",
            });
            continue;
        };
        if summary_clean_reason(workspace).is_none() {
            outcome.skipped.push(Skipped {
                workspace_id: *id,
                reason: "not archived, and not every PR has merged",
            });
            continue;
        }
        for folder in scan_workspace(workspaces_root, workspace) {
            if shared
                .as_deref()
                .is_some_and(|s| s.starts_with(&folder.path) || folder.path.starts_with(s))
            {
                continue;
            }
            // Checked again just before removing, since the walk and the
            // delete are apart: the scan's paths are canonical, so one that no
            // longer resolves to itself had a folder on its way swapped for a
            // symlink, and the leaf must still be a real directory.
            let unchanged = std::fs::canonicalize(&folder.path).is_ok_and(|p| p == folder.path);
            if !unchanged || !is_real_dir(&folder.path) {
                continue;
            }
            match std::fs::remove_dir_all(&folder.path) {
                Ok(()) => {
                    outcome.freed_bytes = outcome.freed_bytes.saturating_add(folder.bytes);
                    outcome.removed.push(SizedFolder {
                        path: folder.path,
                        bytes: folder.bytes,
                    });
                }
                Err(e) => outcome.errors.push(CleanError {
                    path: folder.path,
                    message: e.to_string(),
                }),
            }
        }
    }
    outcome
}

async fn clean(
    State(state): State<AppState>,
    Json(body): Json<CleanBody>,
) -> ApiResult<Json<CleanOutcome>> {
    let workspaces = service::list_workspaces(&state, false)
        .await
        .map_err(ApiError::from)?;
    let root = state.workspaces.root().to_path_buf();
    let shared = state
        .settings
        .snapshot()
        .shared_cargo_target_dir
        .map(PathBuf::from);
    let outcome = tokio::task::spawn_blocking(move || {
        clean_build_folders(&root, &workspaces, &body.workspace_ids, shared.as_deref())
    })
    .await
    .map_err(ApiError::internal)?;
    if outcome.freed_bytes > 0 {
        tracing::info!(
            "[disk] cleaned {} build folders, freeing {}",
            outcome.removed.len(),
            disk::format_gb(outcome.freed_bytes)
        );
    }
    Ok(Json(outcome))
}

pub fn jobs() -> Vec<JobDefinition> {
    vec![disk_watchdog_job()]
}

/// The level the last run saw, kept as the job's cursor so the bell rings
/// once per drop in level rather than on every run.
#[derive(Serialize, Deserialize)]
struct WatchdogCursor {
    level: Level,
}

fn disk_watchdog_job() -> JobDefinition {
    JobDefinition {
        name: "disk-watchdog".into(),
        description: "Every five minutes, check free space where workspaces and temp files live, and warn when it runs low.".into(),
        schedule: JobSchedule::Interval(Duration::from_secs(5 * 60)),
        run: Arc::new(|ctx| {
            Box::pin(async move {
                let state = ctx.state.clone();
                let status = tokio::task::spawn_blocking(move || read_status(&state))
                    .await
                    .map_err(|e| e.to_string())?;
                let previous = ctx
                    .cursor
                    .and_then(|c| serde_json::from_value::<WatchdogCursor>(c).ok())
                    .map_or(Level::Ok, |c| c.level);
                let db = ctx.state.db.pool().map_err(|e| e.to_string())?;
                let tightest = disk::tightest(&status.volumes);
                // Acts only on a change of level: a run at the same level
                // leaves the item as the user last saw (or dismissed) it. A
                // move between warning and critical rewrites the pending item,
                // whose text says whether sessions are paused.
                if status.level != previous {
                    match tightest {
                        Some(volume) if status.level != Level::Ok => {
                            let item = low_space_item(status.level, volume, status.thresholds);
                            raise_attention(db, item).await.map_err(|e| e.to_string())?;
                        }
                        _ => {
                            resolve_raised_attention(db, LOW_SPACE_KEY, AttentionSource::System)
                                .await
                                .map_err(|e| e.to_string())?;
                        }
                    }
                }
                Ok(JobResult {
                    detail: tightest.map(|v| {
                        format!("{} free at {}", disk::format_gb(v.available_bytes), v.path.display())
                    }),
                    cursor: Some(json!(WatchdogCursor {
                        level: status.level
                    })),
                    ..JobResult::default()
                })
            })
        }),
        lease: None,
        lane: JobLane::Independent,
    }
}

fn low_space_item(level: Level, volume: &Volume, thresholds: Thresholds) -> RaiseAttention {
    let title = match level {
        Level::Critical => "Disk almost full: new agent sessions are paused",
        _ => "Disk space is running low",
    };
    let consequence = match level {
        Level::Critical => "New agent sessions won't start until space recovers.".to_string(),
        _ => format!(
            "New agent sessions stop starting below {}.",
            disk::format_gb(thresholds.critical_bytes)
        ),
    };
    RaiseAttention {
        body: Some(format!(
            "{} free on the disk holding {}. {consequence} Settings → Repositories → Disk space \
             lists the largest build folders and can clean those of archived or merged workspaces.",
            disk::format_gb(volume.available_bytes),
            volume.path.display(),
        )),
        dedupe_key: Some(LOW_SPACE_KEY.to_string()),
        ..RaiseAttention::new(AttentionCategory::Build, RaisableKind::Action, title)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn archived_workspaces_are_always_cleanable() {
        assert_eq!(
            clean_reason(WorkspaceStatus::Archived, 1, &[None]),
            Some(CleanReason::Archived)
        );
    }

    #[test]
    fn an_active_workspace_is_cleanable_only_once_every_repo_merged() {
        let reason = |repos, states: Vec<Option<&'static str>>| {
            clean_reason(WorkspaceStatus::Active, repos, &states)
        };
        assert_eq!(reason(1, vec![Some("merged")]), Some(CleanReason::Merged));
        assert_eq!(
            reason(2, vec![Some("merged"), Some("merged")]),
            Some(CleanReason::Merged)
        );
        // One repo has no PR yet.
        assert_eq!(reason(2, vec![Some("merged")]), None);
        assert_eq!(reason(1, vec![Some("open")]), None);
        assert_eq!(reason(1, vec![Some("closed")]), None);
        assert_eq!(reason(0, vec![]), None);
    }

    #[test]
    fn a_workspace_mid_change_is_never_cleanable() {
        for status in [WorkspaceStatus::Creating, WorkspaceStatus::Archiving] {
            assert_eq!(clean_reason(status, 1, &[Some("merged")]), None);
        }
    }

    fn touch(path: &Path) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, b"x").unwrap();
    }

    #[test]
    fn finds_cargo_and_swiftpm_build_folders_beside_their_manifests() {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path();
        touch(&ws.join("repo/server/Cargo.toml"));
        touch(&ws.join("repo/server/target/debug/app"));
        touch(&ws.join("repo/apps/macos/Package.swift"));
        touch(&ws.join("repo/apps/macos/.build/debug/App"));
        // A `target` with no manifest beside it is someone else's folder.
        touch(&ws.join("repo/docs/target/page.html"));
        // Dependency trees aren't searched.
        touch(&ws.join("repo/node_modules/pkg/Cargo.toml"));
        touch(&ws.join("repo/node_modules/pkg/target/x"));
        let mut found = Vec::new();
        find_build_folders(ws, MAX_SCAN_DEPTH, &mut found);
        found.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(
            found,
            vec![
                (ws.join("repo/apps/macos/.build"), BuildKind::Swiftpm),
                (ws.join("repo/server/target"), BuildKind::Cargo),
            ]
        );
    }

    #[test]
    fn a_symlinked_build_folder_is_never_listed() {
        let dir = tempfile::tempdir().unwrap();
        let elsewhere = dir.path().join("elsewhere");
        touch(&elsewhere.join("keep.txt"));
        let ws = dir.path().join("ws");
        touch(&ws.join("repo/Cargo.toml"));
        std::os::unix::fs::symlink(&elsewhere, ws.join("repo/target")).unwrap();
        let mut found = Vec::new();
        find_build_folders(&ws, MAX_SCAN_DEPTH, &mut found);
        assert!(found.is_empty(), "{found:?}");
    }

    #[test]
    fn a_folder_outside_the_workspaces_root_is_not_contained() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("workspaces");
        std::fs::create_dir_all(root.join("ws")).unwrap();
        std::fs::create_dir_all(dir.path().join("other")).unwrap();
        let path = |p: PathBuf| p.to_string_lossy().into_owned();
        assert!(contained_folder(&root, &path(root.join("ws"))).is_some());
        assert!(contained_folder(&root, &path(dir.path().join("other"))).is_none());
        assert!(contained_folder(&root, &path(root.join("ws/../../other"))).is_none());
        assert!(contained_folder(&root, &path(root.clone())).is_none());
        assert!(contained_folder(&root, &path(root.join("missing"))).is_none());
    }

    #[test]
    fn allocated_bytes_counts_nested_files() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("a/b")).unwrap();
        std::fs::write(dir.path().join("a/b/big"), vec![0u8; 64 * 1024]).unwrap();
        assert!(allocated_bytes(dir.path()) >= 64 * 1024);
    }
}
