//! `yarvis-server heads-down-replay`: running the set and comparing two runs.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use sqlx::postgres::PgConnectOptions;

use super::results::{Outcome, Results, SituationResult, compare};
use super::runner::{Trial, run_once};
use super::situations::{Set, load};
use crate::config::Config;
use crate::database_url;
use crate::features::heads_down::config::{HeadsDownConfig, get_heads_down_config};
use crate::features::heads_down::pass::pass_model;
use crate::features::review_workspaces::replay::cli::{confirmed, printable};
use crate::secret_blob::SecretBlob;
use crate::settings::SettingsStore;
use crate::vault::Vault;

const USAGE: &str = "usage: bun run headsdown:replay run --label NAME [--model PROVIDER/MODEL] \
                     [--runs N] [--guidance FILE]
       bun run headsdown:replay compare NAME NAME";

/// Enough to tell a habit from chance without tripling the wait again.
const DEFAULT_RUNS: usize = 3;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HeadsDownReplayCommand {
    Run {
        label: String,
        /// Provider and model. The one heads-down mode uses when `None`.
        model: Option<(String, String)>,
        runs: usize,
        guidance: Option<PathBuf>,
    },
    Compare {
        labels: [String; 2],
    },
}

/// Parses what follows `heads-down-replay`, with `--config` already taken out.
pub fn parse(args: &[String]) -> Result<HeadsDownReplayCommand, String> {
    let mut words = args.iter().map(String::as_str);
    match words.next() {
        Some("compare") => match words.collect::<Vec<_>>().as_slice() {
            [a, b] => Ok(HeadsDownReplayCommand::Compare {
                labels: [a.to_string(), b.to_string()],
            }),
            _ => Err(USAGE.into()),
        },
        Some("run") => {
            let (mut label, mut model, mut runs, mut guidance) = (None, None, DEFAULT_RUNS, None);
            while let Some(flag) = words.next() {
                let value = words.next().ok_or(USAGE)?;
                match flag {
                    "--label" => label = Some(value.to_string()),
                    "--model" => {
                        // Only the first slash: a model's own name can have more.
                        let (provider, name) = value.split_once('/').ok_or(USAGE)?;
                        model = Some((provider.to_string(), name.to_string()));
                    }
                    "--runs" => {
                        runs = value.parse().ok().filter(|n| *n > 0).ok_or(USAGE)?;
                    }
                    "--guidance" => guidance = Some(PathBuf::from(value)),
                    _ => return Err(USAGE.into()),
                }
            }
            Ok(HeadsDownReplayCommand::Run {
                label: label.ok_or(USAGE)?,
                model,
                runs,
                guidance,
            })
        }
        _ => Err(USAGE.into()),
    }
}

/// Runs one command. `stop` resolves when the user interrupts it.
pub async fn run(
    config: &Config,
    command: HeadsDownReplayCommand,
    stop: impl Future<Output = ()>,
) -> Result<(), String> {
    let folder = config.server.data_dir.join("heads-down-replay");
    match command {
        HeadsDownReplayCommand::Compare { labels: [a, b] } => {
            let (a, b) = (Results::read(&folder, &a)?, Results::read(&folder, &b)?);
            println!("{}", compare(&a, &b));
            Ok(())
        }
        HeadsDownReplayCommand::Run {
            label,
            model,
            runs,
            guidance,
        } => {
            if Results::path(&folder, &label)?.exists() {
                return Err(format!("{label} already has results: use another --label"));
            }
            let test_url = std::env::var("TEST_DATABASE_URL")
                .map_err(|_| "set TEST_DATABASE_URL: each pass gets a throwaway database there")?;
            if is_app_database(config, &test_url).await? {
                return Err(
                    "TEST_DATABASE_URL names the app's own database: use another one".into(),
                );
            }
            let guidance = guidance
                .map(|path| {
                    std::fs::read_to_string(&path)
                        .map_err(|e| format!("couldn't read {}: {e}", path.display()))
                })
                .transpose()?;
            let trial = trial(config, model, guidance).await?;
            let set = Arc::new(load()?);
            let model = format!("{}/{}", trial.model_ref.provider, trial.model_ref.model);
            println!("{}", plan(&set, runs, &model, &folder));
            if !confirmed()? {
                println!("Nothing was started.");
                return Ok(());
            }
            let results = Results::new(&label, commit().await, model, trial.guidance.clone());
            tokio::select! {
                done = run_set(set, runs, trial, results, &folder) => done,
                () = stop => Err("Stopped. The situations that finished are saved.".into()),
            }
        }
    }
}

/// Whether `url` names the database the app is set up to use.
async fn is_app_database(config: &Config, url: &str) -> Result<bool, String> {
    let config = config.clone();
    // Blocking: the fallback reads the Keychain or runs `op`.
    let app = tokio::task::spawn_blocking(move || {
        database_url::resolve(&config, database_url::from_env(), || {
            database_url::from_legacy_secret_store(&config)
        })
    })
    .await
    .map_err(|e| e.to_string())??;
    Ok(place(url)? == place(&app.url)?)
}

/// The host, port and database a URL leads to.
fn place(url: &str) -> Result<(String, u16, String), String> {
    let options: PgConnectOptions = url
        .parse()
        .map_err(|_| "TEST_DATABASE_URL or the app's database URL can't be read".to_string())?;
    let local = options.get_socket().is_some()
        || options.get_host().starts_with('/')
        || matches!(
            options.get_host().trim_matches(['[', ']']),
            "localhost" | "127.0.0.1" | "::1"
        );
    let host = if local {
        "localhost"
    } else {
        options.get_host()
    };
    // Postgres falls back to the user's name.
    let database = options.get_database().unwrap_or(options.get_username());
    Ok((
        host.to_ascii_lowercase(),
        options.get_port(),
        database.to_string(),
    ))
}

/// The user's own settings and secrets are read here, for the model, and never
/// given to a pass.
async fn trial(
    config: &Config,
    model: Option<(String, String)>,
    guidance: Option<String>,
) -> Result<Trial, String> {
    let settings = SettingsStore::new(SettingsStore::default_path());
    let vault = Vault::new(&config.server.data_dir);
    let secrets = SecretBlob::from_config(config.secrets.backend, settings.clone(), &vault);
    let heads_down = match model {
        Some((provider, model)) => HeadsDownConfig {
            provider: Some(provider),
            model: Some(model),
            ..HeadsDownConfig::default()
        },
        None => get_heads_down_config(&settings)
            .await
            .map_err(|e| e.to_string())?,
    };
    let (model, budget, model_ref) = pass_model(&secrets, &settings, &heads_down).await?;
    Ok(Trial {
        model,
        budget,
        model_ref,
        guidance,
    })
}

fn plan(set: &Set, runs: usize, model: &str, folder: &Path) -> String {
    let situations = set.situations.len();
    let cost = match Results::last_on(folder, model) {
        Some(last) => format!(
            "The last {} on it: {}, {} tokens.",
            last.passes(),
            last.cost(),
            last.tokens()
        ),
        None => "No run on it yet to tell the cost from.".into(),
    };
    format!(
        "{} passes on {model}: {situations} situations, {runs} runs each. {cost}",
        situations * runs
    )
}

/// Saved after each situation, so stopping partway keeps what was paid for.
async fn run_set(
    set: Arc<Set>,
    runs: usize,
    trial: Trial,
    mut results: Results,
    folder: &Path,
) -> Result<(), String> {
    // Not `println!`, which panics once the terminal has been closed.
    let say = |line: String| {
        let _ = writeln!(std::io::stdout(), "{}", printable(&line));
    };
    for (index, situation) in set.situations.iter().enumerate() {
        let mut outcomes = Vec::with_capacity(runs);
        for _ in 0..runs {
            outcomes.push(run_once(set.clone(), index, trial.clone()).await);
        }
        say(match summary(&outcomes) {
            Some(problems) => format!("{} ({}): {problems}", situation.id, situation.title),
            None => format!("{}: ok", situation.id),
        });
        results.situations.push(SituationResult {
            id: situation.id.clone(),
            version: set.versions[index].clone(),
            outcomes,
        });
        results.save(folder)?;
    }
    say(format!(
        "Cost: {}. Tokens: {}. Saved in {}",
        results.cost(),
        results.tokens(),
        Results::path(folder, &results.label)?.display()
    ));
    Ok(())
}

/// What went wrong in one situation's runs, on one line.
fn summary(outcomes: &[Outcome]) -> Option<String> {
    let mut problems = Vec::new();
    for outcome in outcomes {
        if let Some(error) = &outcome.error {
            problems.push(format!("failed: {error}"));
        }
        for (name, lines) in outcome.score.iter().flat_map(|s| {
            [
                ("wrong", &s.wrong),
                ("needless question", &s.needless),
                ("left undone", &s.undone),
            ]
        }) {
            problems.extend(lines.iter().map(|line| format!("{name}: {line}")));
        }
    }
    // Runs often go wrong the same way.
    let mut distinct: Vec<String> = Vec::new();
    for problem in problems {
        if !distinct.contains(&problem) {
            distinct.push(problem);
        }
    }
    (!distinct.is_empty()).then(|| distinct.join("; "))
}

/// This checkout's commit, or "unknown" outside one.
async fn commit() -> String {
    let checkout = Path::new(env!("CARGO_MANIFEST_DIR"));
    let args = ["describe", "--always", "--dirty", "--exclude=*"];
    let runner = yarvis_git::runner::default_git_runner();
    match yarvis_git::runner::git(runner, &args, Some(checkout), None, None).await {
        Ok(commit) => commit.trim().to_string(),
        Err(_) => "unknown".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(line: &str) -> Result<HeadsDownReplayCommand, String> {
        let words: Vec<String> = line.split_whitespace().map(str::to_string).collect();
        parse(&words)
    }

    #[test]
    fn the_apps_own_database_is_told_from_another_on_the_same_server() {
        let app = place("postgres://me:pw@localhost/yarvis").unwrap();
        for (url, same) in [
            ("postgres://localhost:5432/yarvis", true),
            ("postgres://other@127.0.0.1/yarvis?sslmode=disable", true),
            ("postgres://localhost:5432/yarvis_test", false),
            ("postgres://localhost:5433/yarvis", false),
            ("postgres://db.example/yarvis", false),
        ] {
            assert_eq!(place(url).unwrap() == app, same, "{url}");
        }
    }

    #[test]
    fn parses_each_command() {
        assert_eq!(
            parsed("run --label before"),
            Ok(HeadsDownReplayCommand::Run {
                label: "before".into(),
                model: None,
                runs: 3,
                guidance: None,
            })
        );
        assert_eq!(
            parsed("run --label a --model custom:x/org/model --runs 1 --guidance g.md"),
            Ok(HeadsDownReplayCommand::Run {
                label: "a".into(),
                model: Some(("custom:x".into(), "org/model".into())),
                runs: 1,
                guidance: Some("g.md".into()),
            })
        );
        assert_eq!(
            parsed("compare before after"),
            Ok(HeadsDownReplayCommand::Compare {
                labels: ["before".into(), "after".into()],
            })
        );
        for bad in [
            "",
            "run",
            "run --label",
            "run --label a --yes",
            "run --label a --runs 0",
            "run --label a --model gpt",
            "compare a",
        ] {
            assert!(parsed(bad).is_err(), "{bad}");
        }
    }
}
