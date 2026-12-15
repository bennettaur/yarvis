//! Which isolation mode a run's builder gets. The line sets one and the repo
//! can set a floor; the run takes the stricter, and records it when its build
//! starts so editing either mid-run changes nothing.

use sqlx::PgPool;
use uuid::Uuid;

use super::app_identity::GithubIdentity;
use crate::factory_lines::BuilderIsolation;

/// What the repo says about isolation, read when the build starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RepoIsolation {
    pub floor: Option<BuilderIsolation>,
    pub container_builds: bool,
    pub identity: GithubIdentity,
}

/// The stricter of the line's mode and the repo's floor, or why the run
/// can't build that way.
pub fn resolve(line: BuilderIsolation, repo: RepoIsolation) -> Result<BuilderIsolation, String> {
    let mode = repo.floor.map_or(line, |floor| floor.max(line));
    if mode == BuilderIsolation::Container && !repo.container_builds {
        return Err(
            "builder isolation \"container\" needs a repo that builds on Linux; turn on \
             container builds for it, or lower the line's isolation"
                .into(),
        );
    }
    // A locked or container builder can't push, so only the engine can
    // publish for it, which it does only as the app.
    if mode != BuilderIsolation::Host && repo.identity != GithubIdentity::App {
        return Err(format!(
            "builder isolation \"{}\" needs the repo to build as the yarvis GitHub App",
            mode.as_str()
        ));
    }
    if !mode.is_available() {
        return Err(mode.unavailable_message());
    }
    Ok(mode)
}

/// Resolves the run's mode from its line snapshot and its repo, and records
/// it on the run. Called when the build starts, after the identity snapshot.
/// A run with no line snapshot builds on the host, as runs did before lines.
pub async fn snapshot_isolation(
    db: &PgPool,
    run_id: Uuid,
    line: Option<BuilderIsolation>,
    identity: GithubIdentity,
) -> Result<BuilderIsolation, String> {
    let row: Option<(Option<String>, bool)> = sqlx::query_as(
        "SELECT r.min_builder_isolation, r.container_builds
         FROM factory_runs f JOIN repos r ON r.id = f.repo_id WHERE f.id = $1",
    )
    .bind(run_id)
    .fetch_optional(db)
    .await
    .map_err(|e| format!("couldn't read the repo's builder isolation: {e}"))?;
    let (floor, container_builds) = row.ok_or("the run's repo is gone")?;
    let floor = match floor.as_deref() {
        None => None,
        // The column's check allows only known modes, so an unknown one means
        // a newer build wrote it; refuse rather than build less isolated.
        Some(value) => Some(BuilderIsolation::parse(value).ok_or_else(|| {
            format!("the repo's builder isolation floor \"{value}\" isn't one this build knows")
        })?),
    };
    let mode = resolve(
        line.unwrap_or_default(),
        RepoIsolation {
            floor,
            container_builds,
            identity,
        },
    )?;
    sqlx::query("UPDATE factory_runs SET builder_isolation = $2, updated_at = now() WHERE id = $1")
        .bind(run_id)
        .bind(mode.as_str())
        .execute(db)
        .await
        .map_err(|e| format!("couldn't record the run's builder isolation: {e}"))?;
    Ok(mode)
}

#[cfg(test)]
mod tests {
    use super::*;
    use BuilderIsolation::{Container, Host, Locked};

    fn repo(floor: Option<BuilderIsolation>, identity: GithubIdentity) -> RepoIsolation {
        RepoIsolation {
            floor,
            container_builds: true,
            identity,
        }
    }

    #[test]
    fn host_line_without_a_floor_builds_on_the_host() {
        assert_eq!(resolve(Host, repo(None, GithubIdentity::User)), Ok(Host));
        assert_eq!(
            resolve(Host, repo(Some(Host), GithubIdentity::User)),
            Ok(Host)
        );
    }

    #[test]
    fn the_stricter_of_line_and_floor_wins() {
        // Both resolve above host, so they're refused as unavailable, naming
        // the stricter mode.
        let err = resolve(Host, repo(Some(Locked), GithubIdentity::App)).unwrap_err();
        assert!(err.contains("\"locked\""), "{err}");
        let err = resolve(Container, repo(Some(Locked), GithubIdentity::App)).unwrap_err();
        assert!(err.contains("\"container\""), "{err}");
        let err = resolve(Locked, repo(Some(Host), GithubIdentity::App)).unwrap_err();
        assert!(err.contains("\"locked\""), "{err}");
    }

    #[test]
    fn container_needs_a_repo_that_builds_on_linux() {
        let mut no_linux = repo(None, GithubIdentity::App);
        no_linux.container_builds = false;
        let err = resolve(Container, no_linux).unwrap_err();
        assert!(err.contains("builds on Linux"), "{err}");
    }

    #[test]
    fn the_new_modes_need_the_app_identity() {
        for mode in [Locked, Container] {
            let err = resolve(mode, repo(None, GithubIdentity::User)).unwrap_err();
            assert!(err.contains("GitHub App"), "{err}");
        }
    }
}
