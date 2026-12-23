//! A repo's env template: `KEY=op://vault/item/field` lines, and the env file
//! they become once 1Password has answered.
//!
//! Every value has to be one secret reference. A template is stored in
//! Postgres and sent to clients, so a pasted secret is refused rather than
//! saved, and an error names the line and key but never quotes the value.

const MAX_TEMPLATE_BYTES: usize = 20_000;
const MAX_REFERENCES: usize = 100;
const MAX_PATH_BYTES: usize = 200;

pub const DEFAULT_ENV_PATH: &str = ".env";
/// A week.
const MAX_TTL_MINUTES: i32 = 7 * 24 * 60;

#[derive(Debug, Clone, PartialEq, Eq)]
enum Line {
    /// A comment or a blank line, kept as written.
    Text(String),
    Variable {
        /// `KEY`, or `export KEY`.
        name: String,
        reference: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvTemplate {
    lines: Vec<Line>,
}

impl EnvTemplate {
    pub fn parse(text: &str) -> Result<Self, String> {
        if text.len() > MAX_TEMPLATE_BYTES {
            return Err(format!(
                "the env template must be at most {MAX_TEMPLATE_BYTES} bytes"
            ));
        }
        let lines = text
            .lines()
            .enumerate()
            .map(|(i, line)| {
                parse_line(line).map_err(|e| format!("env template line {}{e}", i + 1))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let template = Self { lines };
        match template.references().len() {
            0 => Err("the env template has no KEY=op://vault/item/field line".into()),
            n if n > MAX_REFERENCES => Err(format!(
                "the env template must have at most {MAX_REFERENCES} variables"
            )),
            _ => Ok(template),
        }
    }

    /// The secret references in order, one per variable.
    pub fn references(&self) -> Vec<&str> {
        self.lines
            .iter()
            .filter_map(|line| match line {
                Line::Variable { reference, .. } => Some(reference.as_str()),
                Line::Text(_) => None,
            })
            .collect()
    }

    /// The env file's text, given a value per reference in the same order.
    pub fn render(&self, values: &[String]) -> Result<String, String> {
        let mut values = values.iter();
        let mut out = String::new();
        for line in &self.lines {
            match line {
                Line::Text(text) => out.push_str(text),
                Line::Variable { name, .. } => {
                    let value = values.next().and_then(|v| quote(v)).ok_or_else(|| {
                        format!("the value for {name} can't be written safely in an env file")
                    })?;
                    out.push_str(name);
                    out.push('=');
                    out.push_str(&value);
                }
            }
            out.push('\n');
        }
        Ok(out)
    }
}

/// The caller puts "env template line N" right before an error, so each starts
/// with a space.
fn parse_line(line: &str) -> Result<Line, String> {
    let line = line.trim();
    if line.is_empty() {
        return Ok(Line::Text(String::new()));
    }
    let commented = line.starts_with('#');
    let body = line.trim_start_matches('#').trim();
    let Some((name, value)) = split_assignment(body) else {
        // `# api-key=…` isn't a variable, but the text after `=` can still be
        // a secret.
        return if commented && !body.contains('=') {
            Ok(Line::Text(line.to_string()))
        } else {
            Err(" isn't KEY=op://vault/item/field".into())
        };
    };
    let reference = secret_reference(value).ok_or_else(|| {
        // A commented-out variable is held to the same rule: it is the
        // likeliest place for a real value to be left.
        format!(
            " ({name}): the value must be one op://vault/item/field reference. Yarvis doesn't save values in a template"
        )
    })?;
    if commented {
        return Ok(Line::Text(line.to_string()));
    }
    Ok(Line::Variable {
        name: name.to_string(),
        reference: reference.to_string(),
    })
}

/// `KEY` or `export KEY`, and the text after its `=`.
fn split_assignment(text: &str) -> Option<(&str, &str)> {
    let (name, value) = text.split_once('=')?;
    let name = name.trim();
    let key = name.strip_prefix("export ").unwrap_or(name).trim();
    let mut chars = key.chars();
    let valid = chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_');
    valid.then_some((name, value.trim()))
}

/// The `op://` reference a value is, with its quotes and `{{ }}` taken off.
fn secret_reference(value: &str) -> Option<&str> {
    let unquoted = ['"', '\'']
        .iter()
        .find_map(|q| value.strip_prefix(*q)?.strip_suffix(*q))
        .unwrap_or(value)
        .trim();
    let reference = unquoted
        .strip_prefix("{{")
        .and_then(|v| v.strip_suffix("}}"))
        .unwrap_or(unquoted)
        .trim();
    let path = reference.strip_prefix("op://")?;
    let (path, query) = path.split_once('?').unwrap_or((path, ""));
    // No `$`: `op` would fill it from the server's own environment.
    let segments: Vec<&str> = path.split('/').collect();
    let valid = (3..=4).contains(&segments.len())
        && segments.iter().all(|s| {
            !s.trim().is_empty()
                && s.chars()
                    .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.' | ' '))
        })
        && query
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '=' | '&' | '-' | '_'));
    valid.then_some(reference)
}

/// A value written so dotenv libraries and a shell's `source` read it back
/// unchanged, or `None` when no quoting they share can carry it.
fn quote(value: &str) -> Option<String> {
    let plain = |c: char| c.is_ascii_alphanumeric() || "_-./:@%+,=".contains(c);
    if value.chars().all(plain) {
        return Some(value.to_string());
    }
    if value.contains('\0') {
        return None;
    }
    // Some dotenv libraries read `\\` and `\'` as escapes inside single quotes.
    let escapes = value.contains(r"\\") || value.ends_with('\\');
    if !value.contains('\'') && !escapes {
        return Some(format!("'{value}'"));
    }
    (!value.contains(['"', '\\', '$', '`'])).then(|| format!("\"{value}\""))
}

/// Checks where a filled file goes. `files::resolve_new_in_worktree` is what
/// keeps the write inside the worktree. This only keeps the saved path plain
/// enough to hand to git.
pub fn check_env_path(path: &str) -> Result<(), String> {
    let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/');
    let valid = path.len() <= MAX_PATH_BYTES
        && path.chars().all(plain)
        && !path.starts_with('-')
        && path
            .split('/')
            .all(|s| !matches!(s, "" | "." | "..") && !s.eq_ignore_ascii_case(".git"));
    if valid {
        Ok(())
    } else {
        Err("the env file path must be a plain path inside the repo, like .env or apps/web/.env.local".into())
    }
}

pub fn check_ttl(minutes: i32) -> Result<(), String> {
    if (1..=MAX_TTL_MINUTES).contains(&minutes) {
        Ok(())
    } else {
        Err(format!(
            "the env file's time limit must be 1 to {MAX_TTL_MINUTES} minutes"
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_reference_forms_op_inject_takes() {
        let template = EnvTemplate::parse(
            "# app\nA=op://Dev/api/key\nexport B=\"op://Dev/my item/db.main/pass_word\"\n\nC='{{ op://Dev/x/otp?attribute=otp }}'\n#D=op://Dev/d/e\n",
        )
        .unwrap();
        assert_eq!(
            template.references(),
            [
                "op://Dev/api/key",
                "op://Dev/my item/db.main/pass_word",
                "op://Dev/x/otp?attribute=otp"
            ]
        );
        let values = ["one".into(), "two words".into(), "123".into()];
        assert_eq!(
            template.render(&values).unwrap(),
            "# app\nA=one\nexport B='two words'\n\nC=123\n#D=op://Dev/d/e\n"
        );
    }

    #[test]
    fn refuses_a_value_without_repeating_it() {
        for line in [
            "API_KEY=sk-live-hunter2",
            "# API_KEY=sk-live-hunter2",
            "API_KEY=postgres://u:hunter2@op://a/b/c",
            "API_KEY=op://Dev/x/y hunter2=",
            "API_KEY=op://$hunter2/x/y",
            "API_KEY=op://hunter2/x",
            "API_KEY={{ op://a/b/c }}hunter2",
        ] {
            let error = EnvTemplate::parse(&format!("OK=op://a/b/c\n{line}")).unwrap_err();
            assert!(error.contains("line 2 (API_KEY)"), "{line}: {error}");
            assert!(!error.contains("hunter2"), "{error}");
        }
        for line in ["hunter2", "# api-key=hunter2"] {
            let error = EnvTemplate::parse(&format!("OK=op://a/b/c\n{line}")).unwrap_err();
            assert!(!error.contains("hunter2"), "{error}");
        }
        assert!(EnvTemplate::parse("# nothing here").is_err());
    }

    #[test]
    fn quotes_a_value_that_would_change_the_file() {
        assert_eq!(quote("").unwrap(), "");
        assert_eq!(quote("a\nB=evil").unwrap(), "'a\nB=evil'");
        assert_eq!(quote("$(id) # x").unwrap(), "'$(id) # x'");
        assert_eq!(quote("it's").unwrap(), "\"it's\"");
        assert_eq!(quote("it's $HOME"), None);
        assert_eq!(quote("a\0b"), None);
        assert_eq!(quote(r"a\b").unwrap(), r"'a\b'");
        assert_eq!(quote(r"a\\b"), None);
        assert_eq!(quote("ab\\"), None);
    }

    #[test]
    fn an_env_path_stays_a_plain_relative_path() {
        for ok in [".env", "apps/web/.env.local"] {
            assert!(check_env_path(ok).is_ok(), "{ok}");
        }
        for bad in [
            "", "/etc/x", "../x", "a//b", "./x", ".git", "a/.GIT/x", "a*", "-x", ":x",
        ] {
            assert!(check_env_path(bad).is_err(), "{bad}");
        }
    }
}
