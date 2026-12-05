//! Go-to-definition and find-references for every language, without running
//! anything from the pull request: a `git grep` over the head commit's
//! objects for the symbol as a whole word, then per-language patterns that
//! pick out the lines declaring it. No language server, no checkout reads, no
//! network: the blobs are already local once the PR's checkout is done.
//! Ported from `sidecar/src/reviewWorkspaces/definitions.ts`.
//!
//! Answers are guesses ranked by proximity (the file itself, its directory,
//! what it imports, everything else), which is what a reviewer clicking
//! through wants first; they are not resolved the way a compiler would.
//!
//! The patterns are linear-time `regex` patterns. The sidecar's used three
//! lookarounds, which are checked in code here instead: the word boundary
//! after the symbol, the words that can't start a type (`NOT_A_TYPE`), and
//! `import type` in front of a TypeScript `type`.

use std::collections::HashMap;
use std::path::Path;
use std::sync::LazyLock;
use std::time::Duration;

use regex::Regex;
use serde::Serialize;

use super::git::CappedGitRunner;
use yarvis_git::exec::Stopped;

const MAX_SYMBOL_LENGTH: usize = 200;

/// Identifier characters only, plus the trailing `?` or `!` a Ruby method
/// name may end in: what reaches git is a fixed string and nothing more.
pub fn is_valid_symbol(symbol: &str) -> bool {
    static SYMBOL: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^[A-Za-z_$][A-Za-z0-9_$]*[?!]?$").expect("valid pattern"));
    symbol.len() <= MAX_SYMBOL_LENGTH && SYMBOL.is_match(symbol)
}

/// Language families, each with the extensions it is searched in. A family
/// groups languages that call into each other (Java and Kotlin, C and C++,
/// TypeScript and JavaScript), so a definition across that line is found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum LanguageFamily {
    Python,
    Go,
    Rust,
    Jvm,
    Csharp,
    Ruby,
    Php,
    Swift,
    Js,
    C,
}

impl LanguageFamily {
    /// The family's name as it serializes, for a cache key.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Python => "python",
            Self::Go => "go",
            Self::Rust => "rust",
            Self::Jvm => "jvm",
            Self::Csharp => "csharp",
            Self::Ruby => "ruby",
            Self::Php => "php",
            Self::Swift => "swift",
            Self::Js => "js",
            Self::C => "c",
        }
    }

    fn extensions(self) -> &'static [&'static str] {
        match self {
            Self::Python => &["py", "pyi"],
            Self::Go => &["go"],
            Self::Rust => &["rs"],
            Self::Jvm => &["java", "kt", "kts", "scala"],
            Self::Csharp => &["cs"],
            Self::Ruby => &["rb", "rake"],
            Self::Php => &["php"],
            Self::Swift => &["swift"],
            Self::Js => &["ts", "tsx", "mts", "cts", "js", "jsx", "mjs", "cjs"],
            Self::C => &["c", "h", "cc", "cpp", "cxx", "hpp", "hh", "hxx", "m", "mm"],
        }
    }

    const ALL: [Self; 10] = [
        Self::Python,
        Self::Go,
        Self::Rust,
        Self::Jvm,
        Self::Csharp,
        Self::Ruby,
        Self::Php,
        Self::Swift,
        Self::Js,
        Self::C,
    ];
}

static FAMILY_BY_EXTENSION: LazyLock<HashMap<&'static str, LanguageFamily>> = LazyLock::new(|| {
    LanguageFamily::ALL
        .iter()
        .flat_map(|f| f.extensions().iter().map(move |ext| (*ext, *f)))
        .collect()
});

fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn extension_of(path: &str) -> String {
    let name = basename(path);
    match name.rfind('.') {
        Some(dot) if dot > 0 => name[dot + 1..].to_lowercase(),
        _ => String::new(),
    }
}

/// The family a file is searched as, or `None` for one the patterns don't
/// know.
pub fn language_family_for_path(path: &str) -> Option<LanguageFamily> {
    FAMILY_BY_EXTENSION
        .get(extension_of(path).as_str())
        .copied()
}

/// Generated and installed code a reviewer never means: minified bundles,
/// source maps and build output. Its matches would bury the real ones and,
/// being huge, eat the output cap.
fn excluded_pathspecs() -> Vec<String> {
    let mut specs = vec![
        ":(exclude)*.min.*".to_string(),
        ":(exclude)*.map".to_string(),
    ];
    for dir in [
        "node_modules",
        "dist",
        "build",
        "out",
        "target",
        ".next",
        "coverage",
    ] {
        specs.push(format!(":(exclude,glob)**/{dir}/**"));
    }
    specs
}

/// git pathspecs for a family's files (`*.py` matches at any depth), less
/// generated code.
pub fn search_pathspecs(family: Option<LanguageFamily>) -> Vec<String> {
    let mut specs: Vec<String> = family
        .map(|f| {
            f.extensions()
                .iter()
                .map(|ext| format!("*.{ext}"))
                .collect()
        })
        .unwrap_or_default();
    specs.extend(excluded_pathspecs());
    specs
}

/// One declaration pattern, with the checks the sidecar wrote as lookarounds.
#[derive(Debug, Clone)]
pub struct DefinitionPattern {
    re: Regex,
    /// The pattern has an empty `nt` group where a type starts, and a match
    /// whose type is one of [`NOT_A_TYPE_WORDS`] doesn't count.
    not_a_type: bool,
    /// A match preceded by `import` and whitespace doesn't count: `import
    /// type { S }` names a type, it doesn't declare one.
    not_after_import: bool,
}

impl DefinitionPattern {
    pub fn is_match(&self, text: &str) -> bool {
        if !self.not_a_type && !self.not_after_import {
            return self.re.is_match(text);
        }
        if self.not_a_type {
            return self.re.captures(text).is_some_and(|caps| {
                caps.name("nt")
                    .is_none_or(|nt| !starts_with_word(&text[nt.start()..], NOT_A_TYPE_WORDS))
            });
        }
        static IMPORT_BEFORE: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(&ascii(r"\bimport\s+$")).expect("valid pattern"));
        self.re
            .find_iter(text)
            .any(|m| !IMPORT_BEFORE.is_match(&text[..m.start()]))
    }
}

/// Declaration patterns for one symbol; a weak match ranks below every strong
/// one.
#[derive(Debug, Clone)]
pub struct DefinitionPatterns {
    pub strong: Vec<DefinitionPattern>,
    pub weak: Vec<DefinitionPattern>,
}

/// Words that read like a return type in front of a call but never start a
/// declaration.
const NOT_A_TYPE_WORDS: &[&str] = &[
    "return", "new", "throw", "else", "await", "yield", "case", "in", "is", "as", "not", "and",
    "or",
];

fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Whether `text` starts with one of `words` as a whole word.
fn starts_with_word(text: &str, words: &[&str]) -> bool {
    words.iter().any(|w| {
        text.starts_with(w)
            && text
                .as_bytes()
                .get(w.len())
                .is_none_or(|b| !is_word_byte(*b))
    })
}

/// A JavaScript regex source as `regex` reads it: `\w`, `\d` and `\b` are
/// ASCII-only there, as they were in the sidecar.
fn ascii(source: &str) -> String {
    source
        .replace(r"\w", "[0-9A-Za-z_]")
        .replace(r"\d", "[0-9]")
        .replace(r"\b", r"(?-u:\b)")
}

/// Where `NOT_A_TYPE` sat; see [`DefinitionPattern::not_a_type`].
const NT: &str = "(?P<nt>)";
/// Marks a pattern a preceding `import` cancels; see
/// [`DefinitionPattern::not_after_import`].
const NOT_AFTER_IMPORT: &str = "(?P<ni>)";
const C_LIKE_MODIFIERS: &str = r"(?:(?:public|private|protected|internal|static|final|abstract|synchronized|native|override|virtual|async|sealed|partial|extern|unsafe|new|default|open|inline|const|constexpr|explicit|friend|suspend|operator|data)\s+)*";
/// Type parameters, nested up to three deep: `<T: Into<Vec<u8>>>`.
const GENERICS: &str = r"<(?:[^<>]|<(?:[^<>]|<[^<>]*>)*>)*>";
const JS_MODIFIERS: &str = r"(?:(?:public|private|protected|static|async|readonly|abstract|override|declare|get|set|export|default)\s+)*";

/// A type as written before a member name: `Map<K, V>`, `int[]`, `Foo.Bar?`.
fn type_source() -> String {
    format!(r"[\w.?]+(?:{GENERICS})?(?:\[\])*")
}

/// The start of an arrow function: `(a, b) =>`, `x =>`, `async () =>`,
/// `<T>(x: T) =>`.
fn arrow() -> String {
    format!(r"(?:async\s+)?(?:{GENERICS})?(?:\([^)]*\)|[\w$]+)\s*(?::[^=]+)?=>")
}

struct Sources {
    strong: Vec<String>,
    weak: Vec<String>,
}

/// The patterns for one family. `s` is the symbol where something must
/// follow it; `e` is the symbol at the end of a pattern, with the boundary
/// the sidecar's `(?![\w$])` gave it. `=(?!=)` is written `=(?:[^=]|$)`, the
/// same test at the end of a pattern.
fn family_sources(family: Option<LanguageFamily>, s: &str, e: &str) -> Sources {
    let ty = type_source();
    let arrow = arrow();
    let eq = "=(?:[^=]|$)";
    let strong = |v: Vec<String>| Sources {
        strong: v,
        weak: Vec::new(),
    };
    match family {
        Some(LanguageFamily::Python) => Sources {
            strong: vec![
                format!(r"^\s*(?:async\s+)?def\s+{e}"),
                format!(r"^\s*class\s+{e}"),
                format!(r"^{s}\s*(?::[^=]+)?{eq}"),
            ],
            // A class attribute or a dataclass field, or a local assignment.
            weak: vec![
                format!(r#"^\s+{s}\s*:\s*[\w\[."']"#),
                format!(r"^\s+{s}\s*{eq}"),
            ],
        },
        Some(LanguageFamily::Go) => strong(vec![
            format!(r"^func\s+(?:\([^)]*\)\s*)?{e}"),
            format!(r"^\s*type\s+{e}"),
            format!(r"^\s*(?:var|const)\s+{e}"),
            // One indent inside a `type ( … )`, `const ( … )` or `var ( … )`
            // block. An untyped entry looks like a reassignment in a function
            // body, so only a typed one, or an `iota`, counts.
            format!(r"^(?:\t| {{2,4}}){s}\s+(?:struct|interface)\b"),
            format!(r"^(?:\t| {{2,4}}){s}\s+[\w.*\[\]]+\s*{eq}"),
            format!(r"^(?:\t| {{2,4}}){s}\s*=\s*iota\b"),
        ]),
        Some(LanguageFamily::Rust) => strong(vec![
            format!(
                r#"^\s*(?:pub(?:\([^)]*\))?\s+)?(?:(?:async|const|unsafe|extern(?:\s+"[^"]*")?)\s+)*fn\s+{e}"#
            ),
            format!(
                r"^\s*(?:pub(?:\([^)]*\))?\s+)?(?:struct|enum|trait|type|union|mod|const|static(?:\s+mut)?)\s+{e}"
            ),
            format!(r"^\s*macro_rules!\s*{e}"),
            format!(
                r"^\s*(?:unsafe\s+)?impl(?:{GENERICS})?\s+(?:[\w:]+(?:{GENERICS})?\s+for\s+)?{e}"
            ),
        ]),
        Some(LanguageFamily::Jvm) => strong(vec![
            format!(r"\b(?:class|interface|enum|record|object|trait)\s+{e}"),
            format!(r"\bfun\s+(?:{GENERICS}\s*)?(?:[\w.]+(?:{GENERICS})?\.)?{s}\s*\("),
            format!(r"\b(?:val|var|def)\s+{e}"),
            format!(
                r"^\s*(?:@\w+(?:\([^)]*\))?\s+)*{C_LIKE_MODIFIERS}(?:{GENERICS}\s+)?{NT}{ty}\s+{s}\s*\("
            ),
        ]),
        Some(LanguageFamily::Csharp) => strong(vec![
            format!(r"\b(?:class|interface|enum|record|struct)\s+{e}"),
            format!(
                r"^\s*(?:\[[^\]]*\]\s*)*{C_LIKE_MODIFIERS}{NT}{ty}\s+{s}\s*(?:{GENERICS})?\s*(?:\(|\{{|=>)"
            ),
        ]),
        Some(LanguageFamily::Ruby) => strong(vec![
            format!(r"^\s*def\s+(?:self\.)?{e}"),
            format!(r"^\s*(?:class|module)\s+(?:[\w:]+::)?{e}"),
            format!(r"^\s*{s}\s*{eq}"),
            format!(r"^\s*(?:attr_reader|attr_writer|attr_accessor)\s+.*:{e}"),
        ]),
        Some(LanguageFamily::Php) => strong(vec![
            format!(r"\bfunction\s+&?{s}\s*\("),
            format!(r"\b(?:class|interface|trait|enum)\s+{e}"),
            format!(r"\bconst\s+{e}"),
        ]),
        Some(LanguageFamily::Swift) => strong(vec![
            format!(r"\b(?:func|class|struct|enum|protocol|extension|typealias|actor)\s+{e}"),
            format!(
                r"^\s*(?:(?:public|private|fileprivate|internal|open|static|final)\s+)*(?:let|var)\s+{e}"
            ),
        ]),
        Some(LanguageFamily::Js) => strong(vec![
            format!(
                r"{NOT_AFTER_IMPORT}\b(?:function\*?|class|interface|type|enum|namespace|module)\s+{e}"
            ),
            format!(r"\b(?:const|let|var)\s+{s}\s*[=:]"),
            // A method: `name(…) {{`, `async name<T>(…): X {{`.
            format!(r"^\s*{JS_MODIFIERS}\*?{s}\s*(?:{GENERICS})?\s*\([^)]*\)\s*(?::[^={{]+)?\{{"),
            // A class field: `private name: T`, `handleClick = () => …`.
            format!(
                r"^\s*(?:(?:public|private|protected|static|readonly|declare|override)\s+)+{s}\s*[?!]?\s*[:=]"
            ),
            format!(r"^\s*{JS_MODIFIERS}{s}\s*(?::[^=]+)?=\s*{arrow}"),
            // An object-literal member: `name: () => …`, `name: function (…)`.
            format!(r"^\s*{s}\s*:\s*(?:{arrow}|(?:async\s+)?function\b)"),
        ]),
        Some(LanguageFamily::C) => strong(vec![
            format!(
                r"\b(?:struct|class|union|enum|typedef|namespace)\s+(?:\w+\s+)?{s}\s*(?:[{{:;]|$)"
            ),
            format!(r"^\s*#\s*define\s+{e}"),
            // A function definition's first line: a return type, the name,
            // and no `;`.
            format!(
                r"^\s*{C_LIKE_MODIFIERS}{NT}(?:[\w:<>,*&][\w:<>,*&\s]*)?[\w>*&]\s*[*&]*\s*(?:\w+::)*{s}\s*\([^;]*$"
            ),
            format!(r"^\s*\}}\s*{s}\s*;"),
        ]),
        None => strong(vec![
            format!(
                r"\b(?:def|fn|func|function|fun|sub|proc|class|struct|enum|trait|interface|type|module|impl|protocol|object|record|union|typedef)\s+{e}"
            ),
            format!(r"\b(?:const|let|var|val)\s+{e}"),
            format!(r"^\s*#\s*define\s+{e}"),
        ]),
    }
}

/// Lines that declare `symbol` in a family's files. Each pattern is written
/// against one source line, so multi-line declarations are found by their
/// first line. Weak patterns are the ones that can't tell a declaration from
/// an assignment (a Python class attribute), so they are offered after
/// everything else.
pub fn definition_patterns(family: Option<LanguageFamily>, symbol: &str) -> DefinitionPatterns {
    let s = regex::escape(symbol);
    let e = format!(r"{s}(?:[^\w$]|$)");
    let sources = family_sources(family, &s, &e);
    let compile = |source: &String| DefinitionPattern {
        re: Regex::new(&ascii(source)).expect("valid definition pattern"),
        not_a_type: source.contains(NT),
        not_after_import: source.contains(NOT_AFTER_IMPORT),
    };
    DefinitionPatterns {
        strong: sources.strong.iter().map(compile).collect(),
        weak: sources.weak.iter().map(compile).collect(),
    }
}

/// A line that is a comment in some language: `//`, `/*`, a `*`
/// continuation, `--`, or `#` (but not a C preprocessor line). A name
/// mentioned in a comment is not where it is declared.
fn is_comment_line(text: &str) -> bool {
    let line = text.trim_start();
    if ["//", "/*", "*", "--"].iter().any(|p| line.starts_with(p)) {
        return true;
    }
    let Some(rest) = line.strip_prefix('#') else {
        return false;
    };
    !starts_with_word(
        rest.trim_start(),
        &["define", "if", "ifdef", "ifndef", "include"],
    )
}

/// One line a grep found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SymbolMatch {
    pub path: String,
    /// 1-based.
    pub line: u64,
    /// 1-based UTF-16 column of the symbol, as an editor counts it.
    pub column: u64,
    /// The line's text, trimmed and shortened for a list.
    pub preview: String,
}

/// A line of `git grep -z -n` output against a tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrepLine {
    pub path: String,
    pub line: u64,
    pub text: String,
}

/// Parses `git grep -n -z <rev>` output: `<rev>:<path>\0<line>\0<text>\n`.
/// Read field by field rather than by line, since only the text ends at a
/// newline and a path may hold one.
pub fn parse_grep_output(out: &str, rev: &str) -> Vec<GrepLine> {
    let mut lines = Vec::new();
    let prefix = format!("{rev}:");
    let mut at = 0;
    while at < out.len() {
        let Some(path_end) = out[at..].find('\0').map(|i| at + i) else {
            break;
        };
        let Some(line_end) = out[path_end + 1..].find('\0').map(|i| path_end + 1 + i) else {
            break;
        };
        let text_end = out[line_end + 1..]
            .find('\n')
            .map_or(out.len(), |i| line_end + 1 + i);
        let raw_path = &out[at..path_end];
        let line = out[path_end + 1..line_end].parse::<u64>().ok();
        if let (Some(path), Some(line)) = (raw_path.strip_prefix(&prefix), line)
            && line > 0
        {
            lines.push(GrepLine {
                path: path.to_string(),
                line,
                text: out[line_end + 1..text_end].to_string(),
            });
        }
        at = text_end + 1;
    }
    lines
}

const PREVIEW_LENGTH: usize = 200;
/// A declaration's first line is short; a minified line isn't worth running
/// patterns over.
const MAX_LINE_TESTED: usize = 1_000;

/// The start of `text`, at most `units` UTF-16 code units long.
fn utf16_prefix(text: &str, units: usize) -> &str {
    let mut count = 0;
    for (i, c) in text.char_indices() {
        count += c.len_utf16();
        if count > units {
            return &text[..i];
        }
    }
    text
}

/// The byte offset of `symbol` as a whole word in `text`.
fn whole_word(text: &str, symbol: &str) -> Option<usize> {
    let is_ident = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '$';
    let mut from = 0;
    while let Some(i) = text[from..].find(symbol).map(|i| from + i) {
        let before = text[..i].chars().next_back();
        let after = text[i + symbol.len()..].chars().next();
        if !before.is_some_and(is_ident) && !after.is_some_and(is_ident) {
            return Some(i);
        }
        from = i + text[i..].chars().next().map_or(1, char::len_utf8);
    }
    None
}

/// Turns grep lines into matches, with the column of the symbol as a whole
/// word.
fn to_matches(lines: &[&GrepLine], symbol: &str) -> Vec<SymbolMatch> {
    lines
        .iter()
        .filter_map(|found| {
            let text = utf16_prefix(&found.text, MAX_LINE_TESTED);
            let at = whole_word(text, symbol)?;
            Some(SymbolMatch {
                path: found.path.clone(),
                line: found.line,
                column: text[..at].encode_utf16().count() as u64 + 1,
                preview: utf16_prefix(text.trim(), PREVIEW_LENGTH).to_string(),
            })
        })
        .collect()
}

/// Only the start of a file is read for imports; they live there, and it
/// bounds the work.
const MAX_IMPORT_SCAN: usize = 64 * 1024;

fn dirname(path: &str) -> &str {
    match path.rfind('/') {
        Some(0) => "/",
        Some(i) => &path[..i],
        None => ".",
    }
}

/// `path` with `.` and `..` segments worked out, as Node's
/// `path.posix.normalize` does for a relative path.
fn normalize(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if parts.last().is_some_and(|p| *p != "..") {
                    parts.pop();
                } else {
                    parts.push("..");
                }
            }
            other => parts.push(other),
        }
    }
    if parts.is_empty() {
        ".".into()
    } else {
        parts.join("/")
    }
}

fn strip_extension(path: &str) -> &str {
    static EXT: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\.[^/.]+$").expect("valid pattern"));
    match EXT.find(path) {
        Some(m) => &path[..m.start()],
        None => path,
    }
}

struct ImportPatterns {
    keyword: Regex,
    preprocessor: Regex,
    go: Regex,
    python_from: Regex,
    python_import: Regex,
    jvm: Regex,
    rust_use: Regex,
    rust_prefix: Regex,
    rust_separator: Regex,
}

static IMPORTS: LazyLock<ImportPatterns> = LazyLock::new(|| {
    // Every pattern stays within a line (`[ \t]`, never `\s`).
    let quoted = r#"["'`]([^"'`\n]{1,500})["'`]"#;
    let re = |s: &str| Regex::new(&ascii(s)).expect("valid import pattern");
    ImportPatterns {
        // JS/TS, Ruby, PHP: a quoted module path after a keyword.
        keyword: re(&format!(
            r"\b(?:from|import|require|require_relative|include|include_once|require_once)[ \t]*(?:\([ \t]*)?{quoted}"
        )),
        preprocessor: re(&format!(
            r"(?m)^[ \t]*#[ \t]*(?:include|import)[ \t]*{quoted}"
        )),
        // A line of a Go import block is a bare quoted path, which in any
        // other language is just a string.
        go: re(&format!(r"(?m)^[ \t]*(?:[\w.]+[ \t]+)?{quoted}[ \t]*$")),
        python_from: re(r"(?m)^[ \t]*from[ \t]+([\w.]+)[ \t]+import[ \t]+([\w, \t]+)"),
        python_import: re(r"(?m)^[ \t]*import[ \t]+([\w.]+)[ \t]*$"),
        jvm: re(r"(?m)^[ \t]*(?:import|using)[ \t]+(?:static[ \t]+)?([\w.]+)[ \t]*;?[ \t]*$"),
        rust_use: re(r"(?m)^[ \t]*(?:pub[ \t]+)?use[ \t]+([\w:\\]+)"),
        rust_prefix: re(r"^(?:crate|super|self)::"),
        rust_separator: re(r"::|\\"),
    }
});

/// What a file imports, as repo-path fragments (`a/b/c` for Python's `from
/// a.b import c`, `pkg/x` for `"github.com/o/r/pkg/x"`). Only used to rank,
/// so it reads the common forms and lets the rest go.
pub fn import_hints(from_path: &str, full_content: &str) -> Vec<String> {
    let content = utf16_prefix(full_content, MAX_IMPORT_SCAN);
    let p = &*IMPORTS;
    let mut hints: Vec<String> = Vec::new();
    let mut add = |parts: Vec<&str>| {
        let parts: Vec<&str> = parts
            .into_iter()
            .map(str::trim)
            .filter(|part| !matches!(*part, "" | "*" | "{" | "}"))
            .collect();
        if !parts.is_empty() {
            let hint = parts.join("/");
            if !hints.contains(&hint) {
                hints.push(hint);
            }
        }
    };
    let dir = dirname(from_path);

    let mut quoted_patterns = vec![&p.keyword, &p.preprocessor];
    if from_path.ends_with(".go") {
        quoted_patterns.push(&p.go);
    }
    for pattern in quoted_patterns {
        for caps in pattern.captures_iter(content) {
            let spec = caps.get(1).map_or("", |m| m.as_str());
            if spec.starts_with('.') {
                let resolved = normalize(&format!("{dir}/{spec}"));
                if !resolved.starts_with("..") {
                    add(strip_extension(&resolved).split('/').collect());
                }
            } else {
                add(strip_extension(spec).split('/').collect());
            }
        }
    }
    // Python.
    for caps in p.python_from.captures_iter(content) {
        let module = caps[1].trim_start_matches('.');
        add(module.split('.').collect());
        for name in caps[2].split(',') {
            let full = format!("{module}.{}", name.trim());
            add(full.split('.').collect());
        }
    }
    for caps in p.python_import.captures_iter(content) {
        add(caps[1].split('.').collect());
    }
    // Java, Kotlin, Scala, C#.
    for caps in p.jvm.captures_iter(content) {
        add(caps[1].split('.').collect());
    }
    // Rust and PHP.
    for caps in p.rust_use.captures_iter(content) {
        let path = p.rust_prefix.replace(&caps[1], "");
        add(p.rust_separator.split(&path).collect());
    }
    hints
}

/// Whether `path` is plausibly the file or package a hint names.
fn matches_hint(path: &str, hint: &str) -> bool {
    let no_ext = strip_extension(path);
    let dir = dirname(path);
    let parts: Vec<&str> = hint.split('/').collect();
    let tail = parts[parts.len().saturating_sub(2)..].join("/");
    [no_ext, dir]
        .iter()
        .any(|c| *c == tail || c.ends_with(&format!("/{tail}")))
}

/// Where a result sits relative to the file asking, best first.
pub fn proximity_tier(match_path: &str, from_path: &str, hints: &[String]) -> u8 {
    if match_path == from_path {
        return 0;
    }
    if dirname(match_path) == dirname(from_path) {
        return 1;
    }
    if hints.iter().any(|hint| matches_hint(match_path, hint)) {
        return 2;
    }
    3
}

/// The file asking, and the line it asks from.
#[derive(Debug, Clone, Copy)]
pub struct Asking<'a> {
    pub path: &'a str,
    pub line: Option<u64>,
}

/// Orders matches: the asking file (nearest line first), its directory, files
/// it imports, then the rest by path. Stable for equal keys.
pub fn rank_matches(
    matches: Vec<SymbolMatch>,
    from: Asking<'_>,
    hints: &[String],
) -> Vec<SymbolMatch> {
    let mut keyed: Vec<(u8, SymbolMatch)> = matches
        .into_iter()
        .map(|m| (proximity_tier(&m.path, from.path, hints), m))
        .collect();
    keyed.sort_by(|(ta, a), (tb, b)| {
        ta.cmp(tb).then_with(|| {
            if *ta == 0
                && let Some(line) = from.line
            {
                return a.line.abs_diff(line).cmp(&b.line.abs_diff(line));
            }
            a.path.cmp(&b.path).then(a.line.cmp(&b.line))
        })
    });
    keyed.into_iter().map(|(_, m)| m).collect()
}

pub const MAX_DEFINITIONS: usize = 20;
pub const MAX_REFERENCES: usize = 100;
/// Per file, so one generated file can't crowd out the rest.
pub const MAX_MATCHES_PER_FILE: usize = 50;
/// Output read before git is stopped: far more lines than any answer shows.
pub const MAX_GREP_BYTES: usize = 2_000_000;
pub const SEARCH_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrepResult {
    pub lines: Vec<GrepLine>,
    /// Some matches were left out: the output or a file's match cap was
    /// reached.
    pub truncated: bool,
    /// The search ran out of time; `lines` is what came before.
    pub timed_out: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SymbolSearchError {
    #[error("invalid symbol")]
    InvalidSymbol,
    /// git's own message names paths in the clone, so it stays in the log.
    #[error("the search failed")]
    Failed,
}

/// Every line at `sha` holding `symbol` as a whole word, in the family's
/// files (all files for no family), less generated code. The symbol is a
/// fixed string (`-F`) passed with `-e`, and the revision is followed by
/// `--`, so nothing in a request is read as an option. Binary files are
/// skipped. Output past the byte cap, or after the timeout, is cut off and
/// reported as truncated. Definitions and references share this one search,
/// so it is what gets cached.
pub async fn grep_symbol(
    runner: &dyn CappedGitRunner,
    clone_path: &Path,
    sha: &str,
    symbol: &str,
    family: Option<LanguageFamily>,
) -> Result<GrepResult, SymbolSearchError> {
    if !is_valid_symbol(symbol) {
        return Err(SymbolSearchError::InvalidSymbol);
    }
    let mut args: Vec<String> = [
        "grep",
        "-I",
        "-n",
        "-z",
        "-w",
        "-F",
        "--no-color",
        "--max-count",
    ]
    .map(String::from)
    .to_vec();
    args.push(MAX_MATCHES_PER_FILE.to_string());
    args.extend(["-e".into(), symbol.into(), sha.into(), "--".into()]);
    args.extend(search_pathspecs(family));
    let result = runner
        .run_capped(
            args,
            clone_path.to_path_buf(),
            SEARCH_TIMEOUT,
            MAX_GREP_BYTES,
        )
        .await
        .map_err(|e| {
            tracing::error!("[review-workspaces] git grep could not run: {e}");
            SymbolSearchError::Failed
        })?;
    // 1 is git grep's "no match".
    if result.stopped.is_none() && result.exit_code == 1 {
        return Ok(GrepResult {
            lines: Vec::new(),
            truncated: false,
            timed_out: false,
        });
    }
    if result.stopped.is_none() && result.exit_code != 0 {
        tracing::error!(
            "[review-workspaces] git grep failed ({}): {}",
            result.exit_code,
            result.stderr.trim()
        );
        return Err(SymbolSearchError::Failed);
    }
    let lines = parse_grep_output(&result.stdout, sha);
    let mut per_file: HashMap<&str, usize> = HashMap::new();
    for line in &lines {
        *per_file.entry(line.path.as_str()).or_default() += 1;
    }
    let file_capped = per_file.values().any(|n| *n >= MAX_MATCHES_PER_FILE);
    let truncated = result.stopped.is_some() || file_capped;
    Ok(GrepResult {
        truncated,
        timed_out: result.stopped == Some(Stopped::Timeout),
        lines,
    })
}

#[derive(Debug, Clone)]
pub struct SymbolQuery<'a> {
    pub symbol: &'a str,
    /// The file asking; ranks results and picks the language.
    pub path: &'a str,
    pub line: Option<u64>,
    /// The asking file's content, for its imports.
    pub content: Option<&'a str>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SymbolSearchResult {
    pub matches: Vec<SymbolMatch>,
    /// More matched than were returned, or the search was cut short.
    pub truncated: bool,
}

/// The lines of a [`grep_symbol`] result that look like they declare the
/// symbol, ranked; weak candidates follow the strong ones. A file of a
/// language the patterns don't know is read with the generic ones, which are
/// also the second try when a family's own find nothing.
pub fn pick_definitions(grep: &GrepResult, query: &SymbolQuery<'_>) -> SymbolSearchResult {
    let mut patterns_for: HashMap<Option<LanguageFamily>, DefinitionPatterns> = HashMap::new();
    let candidates: Vec<(&GrepLine, &str)> = grep
        .lines
        .iter()
        .map(|found| (found, utf16_prefix(&found.text, MAX_LINE_TESTED)))
        .filter(|(_, text)| !is_comment_line(text))
        .collect();
    let mut pick = |weak: bool, family_of: &dyn Fn(&GrepLine) -> Option<LanguageFamily>| {
        candidates
            .iter()
            .filter(|(found, text)| {
                let family = family_of(found);
                let patterns = patterns_for
                    .entry(family)
                    .or_insert_with(|| definition_patterns(family, query.symbol));
                let list = if weak {
                    &patterns.weak
                } else {
                    &patterns.strong
                };
                list.iter().any(|p| p.is_match(text))
            })
            .map(|(found, _)| *found)
            .collect::<Vec<&GrepLine>>()
    };
    let by_path = |found: &GrepLine| language_family_for_path(&found.path);
    let mut strong = pick(false, &by_path);
    let weak = pick(true, &by_path);
    // A family's patterns can miss a dialect (a Kotlin `typealias`, a Go
    // generic); the generic ones are the second try before giving up.
    if strong.is_empty() && weak.is_empty() {
        strong = pick(false, &|_| None);
    }

    let hints = query
        .content
        .map(|c| import_hints(query.path, c))
        .unwrap_or_default();
    let from = Asking {
        path: query.path,
        line: query.line,
    };
    let weak_only: Vec<&GrepLine> = weak
        .into_iter()
        .filter(|w| !strong.iter().any(|s| std::ptr::eq(*s, *w)))
        .collect();
    let mut ranked = rank_matches(to_matches(&strong, query.symbol), from, &hints);
    ranked.extend(rank_matches(
        to_matches(&weak_only, query.symbol),
        from,
        &hints,
    ));
    let truncated = grep.truncated || ranked.len() > MAX_DEFINITIONS;
    ranked.truncate(MAX_DEFINITIONS);
    SymbolSearchResult {
        matches: ranked,
        truncated,
    }
}

/// Every whole-word use in a [`grep_symbol`] result, ranked.
pub fn pick_references(grep: &GrepResult, query: &SymbolQuery<'_>) -> SymbolSearchResult {
    let hints = query
        .content
        .map(|c| import_hints(query.path, c))
        .unwrap_or_default();
    let lines: Vec<&GrepLine> = grep.lines.iter().collect();
    let mut ranked = rank_matches(
        to_matches(&lines, query.symbol),
        Asking {
            path: query.path,
            line: query.line,
        },
        &hints,
    );
    let truncated = grep.truncated || ranked.len() > MAX_REFERENCES;
    ranked.truncate(MAX_REFERENCES);
    SymbolSearchResult {
        matches: ranked,
        truncated,
    }
}

#[cfg(test)]
#[path = "definitions_tests.rs"]
mod tests;
