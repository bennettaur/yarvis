//! The `gh` commands a factory builder may run through Yarvis, parsed from
//! its argv. The server parses, never the shim: a builder can call the route
//! with any body, so the allowlist has to hold on the trusted side. The `gh`
//! the server then runs is rebuilt from the parsed request
//! ([`ReadRequest::gh_args`]), so nothing the builder typed reaches it
//! unchecked.

/// What the shim says when a command isn't on the list.
pub const ALLOWED_COMMANDS: &str = "gh pr view, gh pr diff, gh pr checks, gh pr list, gh issue \
     view, gh issue list, gh run view (with --log or --log-failed), gh run list, gh search code, \
     gh search issues and gh search prs (plain words, no qualifiers), and gh api with GET under \
     this run's repo";

/// Most results a list or search returns.
const MAX_LIMIT: u64 = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListKind {
    Prs,
    Issues,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchKind {
    Code,
    Issues,
    Prs,
}

/// A PR named by number or by branch. A URL could name another repo, so
/// it's refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrRef {
    Number(u64),
    Branch(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    PrView {
        pr: Option<PrRef>,
        comments: bool,
    },
    PrDiff {
        pr: Option<PrRef>,
        name_only: bool,
        patch: bool,
    },
    PrChecks {
        pr: Option<PrRef>,
        required: bool,
    },
    RunView {
        run: u64,
        log: bool,
        log_failed: bool,
        job: Option<u64>,
        attempt: Option<u64>,
        verbose: bool,
    },
    RunList {
        branch: Option<String>,
        workflow: Option<String>,
        limit: Option<u64>,
        status: Option<String>,
        event: Option<String>,
        commit: Option<String>,
    },
    IssueView {
        issue: u64,
        comments: bool,
    },
    /// `gh pr list` or `gh issue list`, with checked filter values.
    List {
        kind: ListKind,
        filters: Vec<(&'static str, String)>,
        limit: Option<u64>,
    },
    /// `gh search`, held to the run's repo: its words carry no qualifier.
    Search {
        kind: SearchKind,
        words: Vec<String>,
        filters: Vec<(&'static str, String)>,
        limit: Option<u64>,
    },
    Api {
        /// Relative to the API root, without a leading slash, and inside
        /// `repos/<owner>/<repo>/` of the run's repo ([`check_api_path`]).
        path: String,
        paginate: bool,
    },
}

/// One allowed `gh` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadRequest {
    pub command: Command,
    /// `--json` fields, for the commands that take them.
    pub json: Option<String>,
    /// `--repo`, if given. It must be the run's repo.
    pub repo: Option<String>,
}

/// The flags each command accepts. `true` means it takes a value.
const PR_VIEW_FLAGS: &[(&str, &str, bool)] = &[("-c", "--comments", false), ("", "--json", true)];
const PR_DIFF_FLAGS: &[(&str, &str, bool)] = &[("", "--name-only", false), ("", "--patch", false)];
const PR_CHECKS_FLAGS: &[(&str, &str, bool)] = &[("", "--required", false), ("", "--json", true)];
const RUN_VIEW_FLAGS: &[(&str, &str, bool)] = &[
    ("", "--log", false),
    ("", "--log-failed", false),
    ("-j", "--job", true),
    ("-a", "--attempt", true),
    ("-v", "--verbose", false),
    ("", "--json", true),
];
const RUN_LIST_FLAGS: &[(&str, &str, bool)] = &[
    ("-b", "--branch", true),
    ("-w", "--workflow", true),
    ("-L", "--limit", true),
    ("-s", "--status", true),
    ("-e", "--event", true),
    ("-c", "--commit", true),
    ("", "--json", true),
];
const ISSUE_VIEW_FLAGS: &[(&str, &str, bool)] =
    &[("-c", "--comments", false), ("", "--json", true)];
const PR_LIST_FLAGS: &[(&str, &str, bool)] = &[
    ("-s", "--state", true),
    ("-L", "--limit", true),
    ("-l", "--label", true),
    ("-A", "--author", true),
    ("-B", "--base", true),
    ("-H", "--head", true),
    ("", "--json", true),
];
const ISSUE_LIST_FLAGS: &[(&str, &str, bool)] = &[
    ("-s", "--state", true),
    ("-L", "--limit", true),
    ("-l", "--label", true),
    ("-A", "--author", true),
    ("-a", "--assignee", true),
    ("", "--json", true),
];
const SEARCH_CODE_FLAGS: &[(&str, &str, bool)] = &[
    ("", "--filename", true),
    ("", "--extension", true),
    ("", "--language", true),
    ("-L", "--limit", true),
    ("", "--json", true),
];
const SEARCH_ISSUES_FLAGS: &[(&str, &str, bool)] = &[
    ("", "--state", true),
    ("", "--label", true),
    ("", "--author", true),
    ("-L", "--limit", true),
    ("", "--json", true),
];
const API_FLAGS: &[(&str, &str, bool)] = &[("-X", "--method", true), ("", "--paginate", false)];
/// Accepted on every command.
const REPO_FLAG: (&str, &str, bool) = ("-R", "--repo", true);

/// Flags and positionals, split by the command's flag table.
struct Parsed {
    flags: Vec<(&'static str, Option<String>)>,
    positionals: Vec<String>,
}

impl Parsed {
    fn has(&self, long: &str) -> bool {
        self.flags.iter().any(|(name, _)| *name == long)
    }

    fn value(&self, long: &str) -> Option<String> {
        self.flags
            .iter()
            .rev()
            .find(|(name, _)| *name == long)
            .and_then(|(_, value)| value.clone())
    }
}

const EXPRESSION_REFUSAL: &str = "--jq and --template don't work here: pipe the --json or gh \
     api output to your own jq instead";

/// `--jq` and `--template` in any form: `--jq x`, `--jq=x`, `-q x`, `-qx`,
/// `-q=x`. The server's gh evaluates them with its own environment, which
/// holds the installation token (`env.GH_TOKEN` in jq prints it).
fn evaluates_expression(arg: &str) -> bool {
    let name = arg.split_once('=').map_or(arg, |(name, _)| name);
    name == "--jq"
        || name == "--template"
        || (!arg.starts_with("--") && (arg.starts_with("-q") || arg.starts_with("-t")))
}

fn split(args: &[String], table: &[(&str, &'static str, bool)]) -> Result<Parsed, String> {
    let lookup = |arg: &str| {
        table
            .iter()
            .chain(std::iter::once(&REPO_FLAG))
            .find(|(short, long, _)| arg == *long || (!short.is_empty() && arg == *short))
            .map(|(_, long, takes)| (*long, *takes))
    };
    let mut parsed = Parsed {
        flags: Vec::new(),
        positionals: Vec::new(),
    };
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        if arg == "--" {
            parsed.positionals.extend(rest.by_ref().cloned());
            break;
        }
        if !arg.starts_with('-') || arg == "-" {
            parsed.positionals.push(arg.clone());
            continue;
        }
        if evaluates_expression(arg) {
            return Err(EXPRESSION_REFUSAL.to_string());
        }
        let (name, inline) = match arg.split_once('=') {
            Some((name, value)) if name.starts_with("--") => (name, Some(value.to_string())),
            _ => (arg.as_str(), None),
        };
        let (long, takes) = lookup(name).ok_or_else(|| format!("the flag {name} isn't allowed"))?;
        let value = if takes {
            match inline {
                Some(value) => Some(value),
                None => Some(
                    rest.next()
                        .cloned()
                        .ok_or_else(|| format!("{long} needs a value"))?,
                ),
            }
        } else if inline.is_some() {
            return Err(format!("{long} takes no value"));
        } else {
            None
        };
        parsed.flags.push((long, value));
    }
    Ok(parsed)
}

fn number(value: &str, what: &str) -> Result<u64, String> {
    value
        .parse::<u64>()
        .ok()
        .filter(|n| *n > 0)
        .ok_or_else(|| format!("{what} must be a number, not {value:?}"))
}

/// A branch name, held to what git allows and nothing that reads as a flag.
fn branch(value: &str) -> Result<String, String> {
    let ok = !value.is_empty()
        && value.len() <= 255
        && !value.starts_with('-')
        && !value.contains("..")
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._/-".contains(&b));
    ok.then(|| value.to_string())
        .ok_or_else(|| format!("{value:?} isn't a branch name this gh accepts"))
}

fn pr_ref(positionals: &[String]) -> Result<Option<PrRef>, String> {
    match positionals {
        [] => Ok(None),
        [one] if one.bytes().all(|b| b.is_ascii_digit()) => {
            Ok(Some(PrRef::Number(number(one, "the PR")?)))
        }
        [one] if one.contains("://") => {
            Err("name the PR by number or branch, not by URL".to_string())
        }
        [one] => Ok(Some(PrRef::Branch(branch(one)?))),
        _ => Err("give at most one PR".to_string()),
    }
}

/// `--json` takes a comma-separated list of field names.
fn json_fields(value: &str) -> Result<String, String> {
    let ok = !value.is_empty()
        && value.len() <= 1000
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b',');
    ok.then(|| value.to_string())
        .ok_or_else(|| "--json takes field names separated by commas".to_string())
}

/// A word-like value: a status, an event, a workflow file or name, a SHA.
fn plain_value(value: &str, flag: &str) -> Result<String, String> {
    let ok = !value.is_empty()
        && value.len() <= 200
        && !value.starts_with('-')
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._/- ".contains(&b));
    ok.then(|| value.to_string())
        .ok_or_else(|| format!("{flag} doesn't take {value:?}"))
}

/// The filter flags a list or search was given, each value checked as a
/// [`plain_value`]. `--limit`, `--json` and `--repo` are handled on
/// their own.
fn filters(parsed: &Parsed) -> Result<Vec<(&'static str, String)>, String> {
    parsed
        .flags
        .iter()
        .filter(|(name, _)| !["--limit", "--json", "--repo"].contains(name))
        .filter_map(|(name, value)| value.as_ref().map(|v| (*name, v)))
        .map(|(name, value)| Ok((name, plain_value(value, name)?)))
        .collect()
}

fn limit(parsed: &Parsed) -> Result<Option<u64>, String> {
    parsed
        .value("--limit")
        .map(|l| number(&l, "--limit").map(|n| n.min(MAX_LIMIT)))
        .transpose()
}

/// A search's words. A qualifier (`repo:`, `org:`, anything with a colon)
/// is refused rather than escaped: GitHub ORs `repo:` qualifiers, so one in
/// the words would widen the search past the run's repo.
fn search_words(positionals: &[String]) -> Result<Vec<String>, String> {
    if positionals.is_empty() || positionals.len() > 20 {
        return Err("gh search needs between 1 and 20 words".to_string());
    }
    positionals
        .iter()
        .map(|word| {
            let ok = !word.is_empty()
                && word.len() <= 200
                && !word.starts_with('-')
                && !word.contains([':', '"', '\\'])
                && !word.chars().any(char::is_control);
            ok.then(|| word.clone()).ok_or_else(|| {
                format!("{word:?} can't be searched for here: plain words only, no qualifiers")
            })
        })
        .collect()
}

fn no_positionals(parsed: &Parsed, what: &str) -> Result<(), String> {
    if parsed.positionals.is_empty() {
        Ok(())
    } else {
        Err(format!("{what} takes no arguments"))
    }
}

/// Parses `gh`'s arguments (without the program name).
pub fn parse(args: &[String]) -> Result<ReadRequest, String> {
    let words: Vec<&str> = args.iter().take(2).map(String::as_str).collect();
    let (table, rest) = match words.as_slice() {
        ["pr", "view", ..] => (PR_VIEW_FLAGS, &args[2..]),
        ["pr", "diff", ..] => (PR_DIFF_FLAGS, &args[2..]),
        ["pr", "checks", ..] => (PR_CHECKS_FLAGS, &args[2..]),
        ["run", "view", ..] => (RUN_VIEW_FLAGS, &args[2..]),
        ["run", "list", ..] => (RUN_LIST_FLAGS, &args[2..]),
        ["issue", "view", ..] => (ISSUE_VIEW_FLAGS, &args[2..]),
        ["pr", "list", ..] => (PR_LIST_FLAGS, &args[2..]),
        ["issue", "list", ..] => (ISSUE_LIST_FLAGS, &args[2..]),
        ["search", "code", ..] => (SEARCH_CODE_FLAGS, &args[2..]),
        ["search", "issues" | "prs", ..] => (SEARCH_ISSUES_FLAGS, &args[2..]),
        ["api", ..] => (API_FLAGS, &args[1..]),
        _ => return Err(format!("only these work here: {ALLOWED_COMMANDS}")),
    };
    let parsed = split(rest, table)?;
    let command = match words.as_slice() {
        ["pr" | "issue", "list", ..] => {
            no_positionals(&parsed, "gh pr list and gh issue list")?;
            Command::List {
                kind: if words[0] == "pr" {
                    ListKind::Prs
                } else {
                    ListKind::Issues
                },
                filters: filters(&parsed)?,
                limit: limit(&parsed)?,
            }
        }
        ["search", kind, ..] => Command::Search {
            kind: match *kind {
                "code" => SearchKind::Code,
                "issues" => SearchKind::Issues,
                _ => SearchKind::Prs,
            },
            words: search_words(&parsed.positionals)?,
            filters: filters(&parsed)?,
            limit: limit(&parsed)?,
        },
        ["pr", "view", ..] => Command::PrView {
            pr: pr_ref(&parsed.positionals)?,
            comments: parsed.has("--comments"),
        },
        ["pr", "diff", ..] => Command::PrDiff {
            pr: pr_ref(&parsed.positionals)?,
            name_only: parsed.has("--name-only"),
            patch: parsed.has("--patch"),
        },
        ["pr", "checks", ..] => Command::PrChecks {
            pr: pr_ref(&parsed.positionals)?,
            required: parsed.has("--required"),
        },
        ["run", "view", ..] => {
            let [run] = parsed.positionals.as_slice() else {
                return Err("gh run view needs one run id".to_string());
            };
            Command::RunView {
                run: number(run, "the run id")?,
                log: parsed.has("--log"),
                log_failed: parsed.has("--log-failed"),
                job: parsed
                    .value("--job")
                    .map(|j| number(&j, "--job"))
                    .transpose()?,
                attempt: parsed
                    .value("--attempt")
                    .map(|a| number(&a, "--attempt"))
                    .transpose()?,
                verbose: parsed.has("--verbose"),
            }
        }
        ["run", "list", ..] => {
            no_positionals(&parsed, "gh run list")?;
            Command::RunList {
                branch: parsed.value("--branch").map(|b| branch(&b)).transpose()?,
                workflow: parsed
                    .value("--workflow")
                    .map(|w| plain_value(&w, "--workflow"))
                    .transpose()?,
                limit: parsed
                    .value("--limit")
                    .map(|l| number(&l, "--limit"))
                    .transpose()?,
                status: parsed
                    .value("--status")
                    .map(|s| plain_value(&s, "--status"))
                    .transpose()?,
                event: parsed
                    .value("--event")
                    .map(|e| plain_value(&e, "--event"))
                    .transpose()?,
                commit: parsed
                    .value("--commit")
                    .map(|c| plain_value(&c, "--commit"))
                    .transpose()?,
            }
        }
        ["issue", "view", ..] => {
            let [issue] = parsed.positionals.as_slice() else {
                return Err("gh issue view needs one issue number".to_string());
            };
            Command::IssueView {
                issue: number(issue, "the issue")?,
                comments: parsed.has("--comments"),
            }
        }
        ["api", ..] => {
            if let Some(method) = parsed.value("--method")
                && !method.eq_ignore_ascii_case("GET")
            {
                return Err("gh api works here with GET only".to_string());
            }
            let [path] = parsed.positionals.as_slice() else {
                return Err("gh api needs one path".to_string());
            };
            Command::Api {
                path: path.trim_start_matches('/').to_string(),
                paginate: parsed.has("--paginate"),
            }
        }
        _ => unreachable!("matched above"),
    };
    Ok(ReadRequest {
        command,
        json: parsed
            .value("--json")
            .map(|j| json_fields(&j))
            .transpose()?,
        repo: parsed.value("--repo"),
    })
}

fn filter_args(filters: &[(&'static str, String)], limit: Option<u64>) -> Vec<String> {
    let mut args = Vec::new();
    for (flag, value) in filters {
        args.push((*flag).to_string());
        args.push(value.clone());
    }
    if let Some(limit) = limit {
        args.push("--limit".to_string());
        args.push(limit.to_string());
    }
    args
}

/// Refuses an `api` path outside the run's repo. `repo` is `owner/name`.
/// No `..` and no query string: a query on a list endpoint is how a search
/// would reach other repos, and the reviewer tools refuse qualifiers for the
/// same reason.
pub fn check_api_path(path: &str, repo: &str) -> Result<(), String> {
    let prefix = format!("repos/{repo}/");
    let lower = path.to_ascii_lowercase();
    if !lower.starts_with(&prefix.to_ascii_lowercase()) {
        return Err(format!("gh api works here only on paths under {prefix}"));
    }
    if path.contains("..") || path.contains('?') || path.contains('#') || path.contains('%') {
        return Err("gh api paths here can't hold .., ?, # or %".to_string());
    }
    let ok = path
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"._/-".contains(&b));
    if !ok {
        return Err("gh api paths here hold only letters, digits and . _ / -".to_string());
    }
    Ok(())
}

impl ReadRequest {
    /// The `gh` arguments the server runs, for the run's repo `owner/name`,
    /// built only from the parsed request.
    pub fn gh_args(&self, repo: &str, default_pr: Option<&PrRef>) -> Result<Vec<String>, String> {
        if let Some(asked) = &self.repo
            && !asked.eq_ignore_ascii_case(repo)
        {
            return Err(format!("this gh reads only {repo}"));
        }
        let mut args: Vec<String> = Vec::new();
        let mut push = |s: &str| args.push(s.to_string());
        let pr_arg = |pr: &Option<PrRef>| -> Result<String, String> {
            match pr.as_ref().or(default_pr) {
                Some(PrRef::Number(n)) => Ok(n.to_string()),
                Some(PrRef::Branch(b)) => Ok(b.clone()),
                None => Err("name the PR: this build has none yet".to_string()),
            }
        };
        let repo_flag = matches!(self.command, Command::Api { .. }).then_some(());
        match &self.command {
            Command::PrView { pr, comments } => {
                push("pr");
                push("view");
                push(&pr_arg(pr)?);
                if *comments {
                    push("--comments");
                }
            }
            Command::PrDiff {
                pr,
                name_only,
                patch,
            } => {
                push("pr");
                push("diff");
                push(&pr_arg(pr)?);
                if *name_only {
                    push("--name-only");
                }
                if *patch {
                    push("--patch");
                }
            }
            Command::PrChecks { pr, required } => {
                push("pr");
                push("checks");
                push(&pr_arg(pr)?);
                if *required {
                    push("--required");
                }
            }
            Command::RunView {
                run,
                log,
                log_failed,
                job,
                attempt,
                verbose,
            } => {
                push("run");
                push("view");
                push(&run.to_string());
                if *log {
                    push("--log");
                }
                if *log_failed {
                    push("--log-failed");
                }
                if let Some(job) = job {
                    push("--job");
                    push(&job.to_string());
                }
                if let Some(attempt) = attempt {
                    push("--attempt");
                    push(&attempt.to_string());
                }
                if *verbose {
                    push("--verbose");
                }
            }
            Command::RunList {
                branch,
                workflow,
                limit,
                status,
                event,
                commit,
            } => {
                push("run");
                push("list");
                for (flag, value) in [
                    ("--branch", branch),
                    ("--workflow", workflow),
                    ("--status", status),
                    ("--event", event),
                    ("--commit", commit),
                ] {
                    if let Some(value) = value {
                        push(flag);
                        push(value);
                    }
                }
                if let Some(limit) = limit {
                    push("--limit");
                    push(&limit.min(&200).to_string());
                }
            }
            Command::IssueView { issue, comments } => {
                push("issue");
                push("view");
                push(&issue.to_string());
                if *comments {
                    push("--comments");
                }
            }
            Command::List {
                kind,
                filters,
                limit,
            } => {
                push(match kind {
                    ListKind::Prs => "pr",
                    ListKind::Issues => "issue",
                });
                push("list");
                for arg in filter_args(filters, *limit) {
                    push(&arg);
                }
            }
            Command::Search {
                kind,
                words,
                filters,
                limit,
            } => {
                push("search");
                push(match kind {
                    SearchKind::Code => "code",
                    SearchKind::Issues => "issues",
                    SearchKind::Prs => "prs",
                });
                for word in words {
                    push(word);
                }
                for arg in filter_args(filters, *limit) {
                    push(&arg);
                }
            }
            Command::Api { path, paginate } => {
                check_api_path(path, repo)?;
                push("api");
                push("--method");
                push("GET");
                if *paginate {
                    push("--paginate");
                }
                push(path);
            }
        }
        if let Some(json) = &self.json {
            push("--json");
            push(json);
        }
        if repo_flag.is_none() {
            push("--repo");
            push(repo);
        }
        Ok(args)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(s: &str) -> Vec<String> {
        s.split_whitespace().map(String::from).collect()
    }

    fn built(s: &str) -> Result<Vec<String>, String> {
        parse(&argv(s))?.gh_args("acme/widget", Some(&PrRef::Number(7)))
    }

    #[test]
    fn allowed_reads_are_rebuilt_for_the_run_s_repo() {
        assert_eq!(
            built("pr view 12 --json title,body").unwrap(),
            argv("pr view 12 --json title,body --repo acme/widget")
        );
        assert_eq!(
            built("pr checks").unwrap(),
            argv("pr checks 7 --repo acme/widget")
        );
        assert_eq!(
            built("pr diff my-branch --name-only").unwrap(),
            argv("pr diff my-branch --name-only --repo acme/widget")
        );
        assert_eq!(
            built("run view 99 --log-failed").unwrap(),
            argv("run view 99 --log-failed --repo acme/widget")
        );
        assert_eq!(
            built("run view 99 --log --job=5").unwrap(),
            argv("run view 99 --log --job 5 --repo acme/widget")
        );
        assert_eq!(
            built("run list -b feature/x -L 500 --json status").unwrap(),
            argv("run list --branch feature/x --limit 200 --json status --repo acme/widget")
        );
        assert_eq!(
            built("issue view 3 -c").unwrap(),
            argv("issue view 3 --comments --repo acme/widget")
        );
        assert_eq!(
            built("api /repos/acme/widget/pulls/7/comments --paginate").unwrap(),
            argv("api --method GET --paginate repos/acme/widget/pulls/7/comments")
        );
        assert_eq!(
            built("pr view 12 -R acme/widget").unwrap(),
            argv("pr view 12 --repo acme/widget")
        );
        assert_eq!(
            built("pr list -s open -A someone -L 999").unwrap(),
            argv("pr list --state open --author someone --limit 200 --repo acme/widget")
        );
        assert_eq!(
            built("issue list --label bug --json number,title").unwrap(),
            argv("issue list --label bug --json number,title --repo acme/widget")
        );
        assert_eq!(
            built("search code parse_args --extension rs").unwrap(),
            argv("search code parse_args --extension rs --repo acme/widget")
        );
        assert_eq!(
            built("search prs flaky test --state closed").unwrap(),
            argv("search prs flaky test --state closed --repo acme/widget")
        );
    }

    const EXPRESSION_FLAGS: [&str; 4] = ["--jq", "-q", "--template", "-t"];

    #[test]
    fn jq_and_templates_are_refused_in_every_form() {
        for command in [
            "pr view 1 --json title",
            "pr checks --json name",
            "run view 9 --json jobs",
            "run list --json status",
            "issue view 3 --json body",
            "pr list --json number",
            "issue list --json number",
            "search code word --json path",
            "search prs word --json number",
            "api repos/acme/widget/pulls",
        ] {
            for flag in EXPRESSION_FLAGS {
                let mut forms = vec![format!("{flag} .x"), format!("{flag}=.x")];
                if !flag.starts_with("--") {
                    forms.push(format!("{flag}.x"));
                }
                for form in forms {
                    let err = built(&format!("{command} {form}")).unwrap_err();
                    assert!(err.contains("own jq"), "{command} {form}: {err}");
                }
            }
        }
        // The expression is the flag's value even when it holds spaces.
        let err = parse(&[
            "pr".into(),
            "view".into(),
            "--json".into(),
            "title".into(),
            "--jq".into(),
            "env.GH_TOKEN".into(),
        ])
        .unwrap_err();
        assert!(err.contains("own jq"), "{err}");
    }

    #[test]
    fn no_rebuilt_command_carries_an_expression_flag() {
        for allowed in [
            "pr view 12 --json title,body",
            "pr checks --json name",
            "run view 99 --log --json jobs",
            "run list --json status",
            "issue view 3 -c --json body",
            "pr list -s open --json number",
            "issue list --json number,title",
            "search code word --json path",
            "search issues word --json number",
            "api repos/acme/widget/pulls --paginate",
        ] {
            let args = built(allowed).unwrap();
            for flag in EXPRESSION_FLAGS {
                assert!(
                    !args
                        .iter()
                        .any(|a| a == flag || a.starts_with(&format!("{flag}="))),
                    "{allowed} -> {args:?}"
                );
            }
        }
    }

    #[test]
    fn anything_else_is_refused() {
        for bad in [
            "pr create --fill",
            "pr merge 7",
            "pr list --search repo:other/x",
            "pr list extra",
            "issue list --label a:b",
            "search repos widget",
            "search code",
            "search code token repo:acme/other",
            "search issues ORG:acme",
            "search prs a --owner acme",
            "auth token",
            "repo clone acme/widget",
            "run rerun 99",
            "pr view 12 --web",
            "pr checks --watch",
            "api -X POST repos/acme/widget/issues",
            "api repos/acme/widget/issues -f title=x",
            "api repos/acme/widget/issues --input body.json",
            "api repos/acme/widget/issues -H Accept:x",
            "pr view https://github.com/other/repo/pull/1",
            "pr view 12 13",
            "pr view --repo",
            "pr view 12 --comments=yes",
            "run view",
            "run view abc",
            "run list extra",
            "run list --branch -x",
            "run list --branch a..b",
            "issue view",
            "pr view --json title;rm",
            "pr view 0",
            "api",
        ] {
            assert!(built(bad).is_err(), "{bad} was allowed");
        }
    }

    #[test]
    fn a_get_is_the_only_api_method() {
        assert!(built("api -X get repos/acme/widget/pulls").is_ok());
        assert!(built("api --method=GET repos/acme/widget/pulls").is_ok());
        assert!(built("api --method DELETE repos/acme/widget/git/refs/x").is_err());
    }

    #[test]
    fn api_paths_stay_in_the_run_s_repo() {
        for bad in [
            "api repos/acme/other/pulls",
            "api repos/acme/widget/../other/pulls",
            "api repos/acme/widget/issues?q=x",
            "api search/issues",
            "api user",
            "api repos/acme/widget/pulls%2F..%2F",
            "api repos/acme/widgetx/pulls",
        ] {
            assert!(built(bad).is_err(), "{bad} was allowed");
        }
        assert!(built("api repos/ACME/Widget/pulls").is_ok());
    }

    #[test]
    fn another_repo_is_refused() {
        assert!(built("pr view 1 -R acme/other").is_err());
        assert!(built("pr view 1 --repo=other/widget").is_err());
    }

    #[test]
    fn a_pr_command_without_a_pr_needs_the_build_s_own() {
        let request = parse(&argv("pr checks")).unwrap();
        assert!(request.gh_args("acme/widget", None).is_err());
    }
}
