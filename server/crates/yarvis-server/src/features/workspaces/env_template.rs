//! A repo's env template: `KEY=op://vault/item/field` and `KEY=plain value`
//! lines, and the env file they become once 1Password has answered.
//!
//! Only the references are ever given to `op`, so nothing in a plain value can
//! be read as one. A template is stored in Postgres and sent to clients, so a
//! plain value that looks like a credential gets a warning. No error or
//! warning quotes a value.

use serde::Serialize;

use crate::features::clipboard::screening::{SecretFinding, detect_secret};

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
        value: Value,
        /// A `# …` after the value.
        comment: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Value {
    Reference(String),
    /// As it goes in the file, quotes included.
    Plain(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvTemplate {
    lines: Vec<Line>,
}

/// Something to point out about a template that can still be saved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TemplateWarning {
    /// Counted from 1.
    pub line: usize,
    pub message: String,
}

impl EnvTemplate {
    pub fn parse(text: &str) -> Result<Self, String> {
        if text.len() > MAX_TEMPLATE_BYTES {
            return Err(format!(
                "the env template must be at most {MAX_TEMPLATE_BYTES} bytes"
            ));
        }
        if text.contains('\0') {
            return Err("the env template can't hold a NUL character".into());
        }
        let lines = text
            .lines()
            .enumerate()
            .map(|(i, line)| {
                parse_line(line).map_err(|e| format!("env template line {}{e}", i + 1))
            })
            .collect::<Result<Vec<_>, _>>()?;
        if !lines.iter().any(|l| matches!(l, Line::Variable { .. })) {
            return Err("the env template has no KEY=value line".into());
        }
        let template = Self { lines };
        if template.references().len() > MAX_REFERENCES {
            return Err(format!(
                "the env template must have at most {MAX_REFERENCES} 1Password references"
            ));
        }
        Ok(template)
    }

    /// The secret references in order, one per variable that has one.
    pub fn references(&self) -> Vec<&str> {
        self.lines
            .iter()
            .filter_map(|line| match line {
                Line::Variable {
                    value: Value::Reference(reference),
                    ..
                } => Some(reference.as_str()),
                _ => None,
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
                Line::Variable {
                    name,
                    value,
                    comment,
                } => {
                    let value = match value {
                        Value::Plain(written) => written.clone(),
                        Value::Reference(_) => {
                            values.next().and_then(|v| quote(v)).ok_or_else(|| {
                                format!(
                                    "the value for {name} can't be written safely in an env file"
                                )
                            })?
                        }
                    };
                    out.push_str(name);
                    out.push('=');
                    // Some dotenv libraries take the comment as the value of
                    // an empty variable.
                    out.push_str(if value.is_empty() && comment.is_some() {
                        "''"
                    } else {
                        &value
                    });
                    if let Some(comment) = comment {
                        out.push(' ');
                        out.push_str(comment);
                    }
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
    if line.is_empty() || line.starts_with('#') {
        return Ok(Line::Text(line.to_string()));
    }
    let Some((name, value)) = split_assignment(line) else {
        return Err(" isn't KEY=value or KEY=op://vault/item/field".into());
    };
    let refused = |why: &str| match shown_name(name) {
        Some(name) => format!(" ({name}): {why}"),
        None => format!(": {why}"),
    };
    let (value, comment) = split_comment(value).ok_or_else(|| {
        refused("a quoted value needs its closing quote, with only a # comment after it")
    })?;
    if value.starts_with(['“', '”', '‘', '’']) {
        return Err(refused(
            "use straight quotes, since curly ones become part of the value",
        ));
    }
    // Some dotenv libraries read `\'` and `\"` as escapes, and so would read
    // past the closing quote into the next line.
    if unquoted(value).ends_with('\\') {
        return Err(refused(
            "a value can't end in a backslash, since programs don't agree on how to read it",
        ));
    }
    let value = match secret_reference(value) {
        Some(reference) => Value::Reference(reference.to_string()),
        // Written out as it is, a mistyped reference would only show up as a
        // broken app.
        None if is_mistyped_reference(value) => {
            return Err(refused(
                "the 1Password reference isn't op://vault/item/field",
            ));
        }
        None if is_quoted(value) => Value::Plain(value.to_string()),
        None => Value::Plain(quote(value).ok_or_else(|| {
            refused("put quotes around this value, so every program reads it the same")
        })?),
    };
    Ok(Line::Variable {
        name: name.to_string(),
        value,
        comment: comment.map(String::from),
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
    valid.then_some((name, value))
}

/// The name to use in a message, or `None` for one that may itself be a key
/// pasted on a line that ends in `=`.
fn shown_name(name: &str) -> Option<&str> {
    (!name.is_empty() && name.len() <= 64 && detect_secret(name).is_none()).then_some(name)
}

fn is_quoted(value: &str) -> bool {
    value.starts_with(['"', '\''])
}

/// A value and the comment after it. As in a shell, an unquoted `#` starts a
/// comment only after a space. `None` when a quoted value doesn't end where
/// its line does: the rest of the file would be read as part of it.
fn split_comment(text: &str) -> Option<(&str, Option<&str>)> {
    let value = text.trim_start();
    if !is_quoted(value) {
        let start = text
            .char_indices()
            .zip(text.chars().skip(1))
            .find(|((_, before), c)| before.is_whitespace() && *c == '#')
            .map(|((i, before), _)| i + before.len_utf8());
        return Some(match start {
            Some(i) => (text[..i].trim(), Some(&text[i..])),
            None => (text.trim(), None),
        });
    }
    let quote = value.chars().next()?;
    let mut escaped = false;
    let end = value.char_indices().skip(1).find_map(|(i, c)| {
        let closes = c == quote && !escaped;
        escaped = quote == '"' && c == '\\' && !escaped;
        closes.then_some(i + 1)
    })?;
    let rest = &value[end..];
    let comment = rest.trim_start();
    if comment.is_empty() {
        Some((&value[..end], None))
    } else {
        (comment.starts_with('#') && comment.len() < rest.len())
            .then_some((&value[..end], Some(comment)))
    }
}

/// A value without its quotes.
fn unquoted(value: &str) -> &str {
    ['"', '\'']
        .iter()
        .find_map(|q| value.strip_prefix(*q)?.strip_suffix(*q))
        .unwrap_or(value)
}

/// A value without its quotes and `{{ }}`.
fn bare(value: &str) -> &str {
    let unquoted = unquoted(value).trim();
    unquoted
        .strip_prefix("{{")
        .and_then(|v| v.strip_suffix("}}"))
        .unwrap_or(unquoted)
        .trim()
}

fn is_mistyped_reference(value: &str) -> bool {
    bare(value).starts_with("op://") && secret_reference(value).is_none()
}

/// The `op://` reference a value is, with its quotes and `{{ }}` taken off.
fn secret_reference(value: &str) -> Option<&str> {
    let reference = bare(value);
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

/// The lines worth a second look: a plain value that looks like a credential,
/// commented out or not, and a reference that won't be filled in because
/// there is other text around it.
pub fn warnings(text: &str) -> Vec<TemplateWarning> {
    if text.len() > MAX_TEMPLATE_BYTES {
        return Vec::new();
    }
    text.lines()
        .enumerate()
        .filter_map(|(i, line)| {
            line_warning(line).map(|message| TemplateWarning {
                line: i + 1,
                message,
            })
        })
        .collect()
}

fn line_warning(line: &str) -> Option<String> {
    let line = line.trim();
    let body = line.trim_start_matches('#').trim();
    let assignment = split_assignment(body)
        .and_then(|(name, value)| Some((name, split_comment(value)?)))
        .map(|(name, (value, comment))| (name, value, comment.unwrap_or_default()));
    let (name, value, comment) = assignment.unwrap_or(("", "", body));
    let subject = shown_name(name).map_or(String::new(), |name| format!("{name}: "));
    // Often a reference still being typed. Saving says what is wrong with it.
    if is_mistyped_reference(value) {
        return None;
    }
    let reference = secret_reference(value).is_some();
    let found = [name, comment].into_iter().find_map(screen).or_else(|| {
        (!reference)
            .then(|| screen(unquoted(value)).or_else(|| named_secret(name, value)))
            .flatten()
    });
    if let Some(found) = found {
        return Some(format!(
            "{subject}this line {}. It is saved and shown like any other setting. Keep a secret in 1Password and put its op:// reference here",
            found.reason
        ));
    }
    (!line.starts_with('#') && !reference && value.contains("op://")).then(|| {
        format!(
            "{subject}this op:// reference has other text around it, so it is written as it is and not filled in from 1Password"
        )
    })
}

/// The rules look for whole words, and `_` counts as part of one, so names
/// like `DB_PASSWORD` need it taken out.
fn screen(text: &str) -> Option<SecretFinding> {
    detect_secret(text).or_else(|| {
        detect_secret(&text.replace('_', "-")).filter(|found| found.kind == "credential-assignment")
    })
}

/// Screens a value as a password when its name says it is one.
fn named_secret(name: &str, value: &str) -> Option<SecretFinding> {
    let name = name.to_ascii_uppercase();
    let secret = name.contains("PASSWORD")
        || name
            .split('_')
            .any(|word| matches!(word, "SECRET" | "TOKEN" | "PASS" | "PASSWD" | "PWD"));
    let key = if secret { "secret" } else { &name };
    // The rules stop at a space, which a passphrase can have.
    screen(&format!("{key}={}", unquoted(value).replace(' ', "-")))
        // Name and value together can pass for one long random token.
        .filter(|found| found.kind == "credential-assignment")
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

    /// The file a template of plain values makes.
    fn written(text: &str) -> String {
        let template = EnvTemplate::parse(text).unwrap();
        assert!(template.references().is_empty(), "{text}");
        template.render(&[]).unwrap()
    }

    #[test]
    fn writes_a_plain_value_so_it_reads_back_the_same() {
        for (line, expected) in [
            ("PORT=3000", "PORT=3000"),
            ("export HOST = localhost", "export HOST=localhost"),
            ("EMPTY=", "EMPTY="),
            ("ARGS=a=b==", "ARGS=a=b=="),
            ("COLOR=#fff", "COLOR='#fff'"),
            ("URL=http://x/#top", "URL='http://x/#top'"),
            ("NAME=two words", "NAME='two words'"),
            ("NAME=it's", "NAME=\"it's\""),
            ("HOME_DIR=$HOME", "HOME_DIR='$HOME'"),
            ("PORT=3000 # web", "PORT=3000 # web"),
            ("EMPTY= # none", "EMPTY='' # none"),
            // Quoted values are kept as typed.
            ("A='a # b' # c", "A='a # b' # c"),
            (r#"A="say \"hi\" $HOME""#, r#"A="say \"hi\" $HOME""#),
            (r"A='C:\x y'", r"A='C:\x y'"),
            // Not references, so they are never sent to 1Password.
            ("A=see op://a/b/c", "A='see op://a/b/c'"),
            ("A={{ name }}", "A='{{ name }}'"),
            ("A={{ op://a/b/c }}x", "A='{{ op://a/b/c }}x'"),
            ("# api-key: old", "# api-key: old"),
        ] {
            let text = format!("OK=1\n{line}");
            assert_eq!(written(&text), format!("OK=1\n{expected}\n"), "{line}");
        }
    }

    #[test]
    fn a_shell_reads_a_plain_value_back_as_typed() {
        let values = [
            ("two  words", "two  words"),
            ("a#b", "a#b"),
            ("a=b==", "a=b=="),
            ("$HOME `id` $(id)", "$HOME `id` $(id)"),
            ("it's", "it's"),
            (r#"say "hi""#, r#"say "hi""#),
            (r"C:\x y", r"C:\x y"),
            ("x {{ op://a/b/c }}", "x {{ op://a/b/c }}"),
            ("a & b; c | d", "a & b; c | d"),
            ("'a # b' # note", "a # b"),
            (r#""say \"hi\"" # note"#, r#"say "hi""#),
        ];
        let template: String = values
            .iter()
            .enumerate()
            .map(|(i, (typed, _))| format!("export V{i}={typed}\n"))
            .collect();
        let mut script = written(&template);
        for i in 0..values.len() {
            script.push_str(&format!("printf '%s\\n' \"$V{i}\"\n"));
        }
        let out = std::process::Command::new("/bin/sh")
            .args(["-c", &script])
            .output()
            .unwrap();
        let read = String::from_utf8(out.stdout).unwrap();
        let expected: Vec<&str> = values.iter().map(|(_, value)| *value).collect();
        assert_eq!(read.lines().collect::<Vec<_>>(), expected);
    }

    #[test]
    fn mixes_plain_values_with_references() {
        let template =
            EnvTemplate::parse("PORT=3000\nA=op://Dev/a/b # key\nNAME=\"x\"\nB=op://Dev/c/d")
                .unwrap();
        assert_eq!(template.references(), ["op://Dev/a/b", "op://Dev/c/d"]);
        // A filled value that looks like a reference is still only a value.
        let values = ["{{ op://x/y/z }}".into(), "two".into()];
        assert_eq!(
            template.render(&values).unwrap(),
            "PORT=3000\nA='{{ op://x/y/z }}' # key\nNAME=\"x\"\nB=two\n"
        );
    }

    #[test]
    fn refuses_a_line_it_cannot_write_without_repeating_it() {
        for line in [
            "API_KEY=op://$hunter2/x/y",
            "API_KEY=op://hunter2/x",
            "API_KEY=op://Dev/x/y hunter2=",
            "API_KEY=\"{{ op://hunter2 }}\"",
            "API_KEY=\"hunter2",
            "API_KEY='hunter2'x",
            "API_KEY=\"hunter2\"#x",
            "API_KEY=\"hunter2\\\"",
            "API_KEY=it's $hunter2",
            r"API_KEY=hunter2\",
            r"API_KEY='hunter2\'",
            r#"API_KEY="hunter2\\""#,
            "API_KEY=“hunter2 # x”",
        ] {
            let error = EnvTemplate::parse(&format!("OK=op://a/b/c\n{line}")).unwrap_err();
            assert!(error.contains("line 2 (API_KEY)"), "{line}: {error}");
            assert!(!error.contains("hunter2"), "{error}");
        }
        let error = EnvTemplate::parse("sk_live_abcdefghijklmnopqrst=\"x").unwrap_err();
        assert!(!error.contains("sk_live"), "{error}");
        for line in ["hunter2", "api-key=hunter2"] {
            let error = EnvTemplate::parse(&format!("OK=op://a/b/c\n{line}")).unwrap_err();
            assert!(!error.contains("hunter2"), "{error}");
        }
        assert!(EnvTemplate::parse("# nothing here").is_err());
        assert!(EnvTemplate::parse("A=a\0b").is_err());
    }

    #[test]
    fn warns_about_a_plain_value_that_looks_like_a_secret() {
        let text = [
            "PORT=3000",
            "DB_PASSWORD=hunter2hunter2",
            "A='sk_live_abcdefghijklmnopqrst'",
            "# OLD_API_KEY=hunter2hunter2",
            "# ghp_abcdefghijklmnopqrstuvwxyz0123456789",
            "B=1 # ghp_abcdefghijklmnopqrstuvwxyz0123456789",
            "DB=postgres://u:hunter2@localhost/db",
            // References and variables aren't secrets.
            "PASSWORD=op://Dev/db/password",
            "PASSWORD=$DB_PASSWORD",
            "# PASSWORD=op://Dev/db/password",
            // Name and value together look random; the value alone doesn't.
            "NEXT_PUBLIC_FEATURE_FLAG_SOURCE=abcdef0123456789",
            "C=x{{ op://a/b/c }}",
            "GITHUB_TOKEN=a94a8fe5ccb19ba61c4c0873d391e987982fbbd3",
            "SECRET_KEY_BASE=hunter2hunter2",
            "PASS='hunter2 two word'",
            "B=1 # was DB_PASSWORD=hunter2hunter2",
            "sk_live_abcdefghijklmnopqrst=",
            // Still being typed.
            "PASSWORD=op://Dev/key",
        ]
        .join("\n");
        let found = warnings(&text);
        let lines: Vec<usize> = found.iter().map(|w| w.line).collect();
        assert_eq!(
            lines,
            [2, 3, 4, 5, 6, 7, 12, 13, 14, 15, 16, 17],
            "{found:?}"
        );
        assert!(found[0].message.starts_with("DB_PASSWORD: "), "{found:?}");
        assert!(found[6].message.contains("not filled in"), "{found:?}");
        for w in &found {
            assert!(
                !["hunter2", "sk_live", "ghp_"]
                    .iter()
                    .any(|v| w.message.contains(v)),
                "{w:?}"
            );
        }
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
