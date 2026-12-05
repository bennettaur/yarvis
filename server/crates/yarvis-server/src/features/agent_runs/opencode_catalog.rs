//! The model catalog OpenCode runs read from a file (`OPENCODE_MODELS_PATH`).
//! Ported from `sidecar/src/agentRuns/opencodeCatalog.ts`.
//!
//! An OpenCode process with empty folders of its own knows only the catalog
//! built into its binary until it downloads the live one, and it downloads it
//! in the background: a run that picks its model first fails with "Model
//! unavailable" for any model newer than the build. So Yarvis keeps the
//! catalog itself, refreshed at most once a day, and hands each process a copy.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use futures_util::future::BoxFuture;
use serde_json::Value;

use crate::AppState;

const CATALOG_URL: &str = "https://models.dev/api.json";

/// How long a downloaded catalog is used before it is fetched again.
const CATALOG_MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60);

/// A catalog is a few MB; anything far past that is not one.
const MAX_CATALOG_BYTES: usize = 64 * 1024 * 1024;

const FETCH_TIMEOUT: Duration = Duration::from_secs(30);

/// Fetches a URL, answering its status and body. Tests swap it out.
pub type Fetch =
    Arc<dyn Fn(String) -> BoxFuture<'static, Result<(u16, Vec<u8>), String>> + Send + Sync>;

/// Beside `settings.json`, outside anything an OpenCode run may write.
pub fn catalog_path(state: &AppState) -> PathBuf {
    state
        .settings
        .path()
        .parent()
        .unwrap_or(Path::new("."))
        .join("cache")
        .join("opencode-models.json")
}

/// The cached catalog's age, or `None` when there is none.
fn cached_age(path: &Path, now: SystemTime) -> Option<Duration> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    Some(now.duration_since(modified).unwrap_or_default())
}

/// The real fetch: a 30s deadline, and a body cut off past the size cap.
fn http_fetch() -> Fetch {
    Arc::new(|url| {
        Box::pin(async move {
            yarvis_llm::http::ensure_crypto_provider();
            let client = reqwest::Client::builder()
                .timeout(FETCH_TIMEOUT)
                .build()
                .map_err(|e| e.to_string())?;
            let mut res = client.get(url).send().await.map_err(|e| e.to_string())?;
            let status = res.status().as_u16();
            let mut body = Vec::new();
            while let Some(chunk) = res.chunk().await.map_err(|e| e.to_string())? {
                body.extend_from_slice(&chunk);
                if body.len() > MAX_CATALOG_BYTES {
                    return Err("the model catalog is too large".into());
                }
            }
            Ok((status, body))
        })
    })
}

async fn download(path: &Path, fetch: &Fetch) -> Result<(), String> {
    let (status, body) = fetch(CATALOG_URL.to_string()).await?;
    if !(200..300).contains(&status) {
        return Err(format!("models.dev answered {status}"));
    }
    if body.len() > MAX_CATALOG_BYTES {
        return Err("the model catalog is too large".into());
    }
    let parsed: Value = serde_json::from_slice(&body).map_err(|e| e.to_string())?;
    if !parsed.is_object() {
        return Err("the model catalog is not a JSON object".into());
    }
    let dir = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    // Written aside and renamed, so a run never copies half a catalog.
    let temp = PathBuf::from(format!("{}.{}.tmp", path.display(), std::process::id()));
    std::fs::write(&temp, &body).map_err(|e| e.to_string())?;
    std::fs::rename(&temp, path).map_err(|e| e.to_string())
}

/// One fetch at a time: a run that starts while one is going waits for it,
/// then finds the catalog fresh.
static REFRESHING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// The cached catalog's path, refreshed first when it is missing or a day old.
pub async fn open_code_catalog(state: &AppState) -> Option<PathBuf> {
    open_code_catalog_with(&http_fetch(), &catalog_path(state)).await
}

/// The catalog at `path`, refreshed through `fetch` when it is missing or a
/// day old. A failed refresh keeps the old one; with none at all it answers
/// `None`, and the run falls back to OpenCode's own catalog and download.
pub async fn open_code_catalog_with(fetch: &Fetch, path: &Path) -> Option<PathBuf> {
    let stale =
        |path: &Path| cached_age(path, SystemTime::now()).is_none_or(|a| a > CATALOG_MAX_AGE);
    if stale(path) {
        let _refreshing = REFRESHING.lock().await;
        if stale(path)
            && let Err(e) = download(path, fetch).await
        {
            tracing::error!("[agent-runs] could not refresh the OpenCode model catalog: {e}");
        }
    }
    cached_age(path, SystemTime::now()).map(|_| path.to_path_buf())
}

/// A copy of the catalog inside a process's own folder, since the sandbox
/// keeps the process out of `~/.yarvis`. `None` when there is no catalog.
pub fn copy_catalog(catalog: Option<&Path>, folder: &Path) -> Option<PathBuf> {
    let catalog = catalog?;
    let copy = folder.join("models.json");
    match std::fs::copy(catalog, &copy) {
        Ok(_) => Some(copy),
        Err(e) => {
            tracing::warn!(
                "[agent-runs] could not copy the OpenCode model catalog; the run will use OpenCode's own: {e}"
            );
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    const DAY: Duration = Duration::from_secs(24 * 60 * 60);

    /// A fetch that answers `body` and counts its calls.
    fn fake_fetch(body: &str, status: u16) -> (Fetch, Arc<Mutex<Vec<String>>>) {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let seen = calls.clone();
        let body = body.as_bytes().to_vec();
        let fetch: Fetch = Arc::new(move |url| {
            seen.lock().unwrap().push(url);
            let body = body.clone();
            Box::pin(async move { Ok((status, body)) })
        });
        (fetch, calls)
    }

    // The fetches share REFRESHING with every test, which only serialises them.
    #[tokio::test]
    async fn downloads_it_when_there_is_none_and_uses_the_copy_for_a_day() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cache").join("models.json");
        let (fetch, calls) = fake_fetch(r#"{"opencode": {}}"#, 200);
        assert_eq!(
            open_code_catalog_with(&fetch, &path).await,
            Some(path.clone())
        );
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            r#"{"opencode": {}}"#
        );
        assert_eq!(
            open_code_catalog_with(&fetch, &path).await,
            Some(path.clone())
        );
        assert_eq!(*calls.lock().unwrap(), vec![CATALOG_URL.to_string()]);
    }

    #[tokio::test]
    async fn downloads_it_again_once_it_is_a_day_old_and_keeps_the_old_one_when_that_fails() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("models.json");
        std::fs::write(&path, r#"{"old": {}}"#).unwrap();
        let old = SystemTime::now() - 2 * DAY;
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(old)
            .unwrap();
        let (fetch, calls) = fake_fetch("nope", 503);
        assert_eq!(
            open_code_catalog_with(&fetch, &path).await,
            Some(path.clone())
        );
        assert_eq!(calls.lock().unwrap().len(), 1);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), r#"{"old": {}}"#);
    }

    #[tokio::test]
    async fn answers_null_with_no_catalog_at_all_and_refuses_a_download_that_isnt_a_json_object() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("models.json");
        assert_eq!(
            open_code_catalog_with(&fake_fetch("[1, 2]", 200).0, &path).await,
            None
        );
        assert_eq!(
            open_code_catalog_with(&fake_fetch("<html>", 200).0, &path).await,
            None
        );
    }

    #[test]
    fn copies_it_into_a_processs_folder_or_answers_null_without_one() {
        let folder = tempfile::tempdir().unwrap();
        let source = folder.path().join("source.json");
        std::fs::write(&source, "{}").unwrap();
        assert_eq!(
            copy_catalog(Some(&source), folder.path()),
            Some(folder.path().join("models.json"))
        );
        assert_eq!(copy_catalog(None, folder.path()), None);
        assert_eq!(
            copy_catalog(Some(&folder.path().join("missing.json")), folder.path()),
            None
        );
    }
}
