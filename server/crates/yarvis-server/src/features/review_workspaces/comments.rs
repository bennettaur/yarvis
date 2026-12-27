//! Replaces the comments in a file with spaces, for a reader who should judge
//! what code does without being told: every line keeps its number and its code.
//!
//! There is no parser here, only a scanner that knows where each language's
//! comments, strings and (for JavaScript) regular expressions and JSX start and
//! end. A mistake has to leave a comment in, never take code out, so anything it
//! can't place with certainty (an unclosed string, brackets that don't match)
//! makes it give up on the whole file. An author set on it can still find code it
//! blanks. The blind copy is there to avoid bias and isn't a security boundary:
//! the malicious-code check reads the real files.

use std::ops::Range;
use std::panic::catch_unwind;
use std::sync::LazyLock;

use regex::Regex;

/// Deepest nesting of brackets in strings in brackets that is followed. The
/// scanner recurses there, and the text is the PR author's.
const MAX_NESTING: usize = 100;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Lang {
    C,
    Css,
    Go,
    Java,
    JavaScript,
    /// JavaScript or TypeScript that may hold JSX, where `<` can open an element.
    Jsx,
    Kotlin,
    Python,
    Rust,
    Scss,
    Swift,
}

fn lang_of(path: &str) -> Option<Lang> {
    let name = path.rsplit('/').next().unwrap_or(path);
    let (_, extension) = name.rsplit_once('.')?;
    Some(match extension.to_ascii_lowercase().as_str() {
        "c" | "h" | "cc" | "cpp" | "cxx" | "hh" | "hpp" => Lang::C,
        "css" => Lang::Css,
        "go" => Lang::Go,
        "java" => Lang::Java,
        "ts" | "mts" | "cts" => Lang::JavaScript,
        "js" | "mjs" | "cjs" | "jsx" | "tsx" => Lang::Jsx,
        "kt" | "kts" => Lang::Kotlin,
        "py" | "pyi" => Lang::Python,
        "rs" => Lang::Rust,
        "scss" | "less" => Lang::Scss,
        "swift" => Lang::Swift,
        _ => return None,
    })
}

/// Whether `path` is in a language this can blank.
pub fn is_known(path: &str) -> bool {
    lang_of(path).is_some()
}

/// `text` with its comments as spaces, or `None` when `path` is in a language
/// this doesn't know or the text can't be scanned with certainty.
pub fn blank_comments(path: &str, text: &str) -> Option<String> {
    let lang = lang_of(path)?;
    unless_it_panics(|| blanked(lang, text))
}

/// A bug the text sets off costs that file its blanking, not the run.
fn unless_it_panics(
    scan: impl FnOnce() -> Option<String> + std::panic::UnwindSafe,
) -> Option<String> {
    catch_unwind(scan).ok().flatten()
}

fn blanked(lang: Lang, text: &str) -> Option<String> {
    if hides_code(lang, text) {
        return None;
    }
    let mut scanner = Scanner {
        text,
        bytes: text.as_bytes(),
        at: 0,
        lang,
        depth: 0,
        keeps_docs: lang == Lang::Rust && USES_DOCS.is_match(text),
        comments: Vec::new(),
    };
    scanner.skip_start();
    scanner.code(None)?;
    Some(with_blanks(text, &scanner.comments))
}

/// Rust crates that show a type's doc comments to the program's user or a model.
static USES_DOCS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b(clap|schemars|JsonSchema|Parser|Args|Subcommand|ValueEnum)\b")
        .expect("valid pattern")
});

/// Whether `text` has something, anywhere, that can end a comment or start code
/// where the scanner wouldn't see it.
fn hides_code(lang: Lang, text: &str) -> bool {
    // Line ends to some languages and not to others.
    static LINE_END: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\r([^\n]|$)|\x{2028}|\x{2029}").expect("valid pattern"));
    // A line joined to the next in the middle of a comment's mark, a trigraph
    // for the backslash that does it, and a header's name with a mark in it.
    // Joined after an R, the next line can open a raw string.
    static C: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"[/*R]\\[ \t]*\r?\n|\?\?/|include[^\n]*<[^>\n]*/[/*]").expect("valid pattern")
    });
    // cgo's C source, and the output a test compares an example's with.
    static GO: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"["`]C["`]|(?i)//\s*(unordered )?output:"#).expect("valid pattern")
    });
    // Python reads the file in the encoding a comment on its first two lines names.
    static CODING: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"coding[:=][ \t]*([-\w.]+)").expect("valid pattern"));
    let other_encoding = |line: &str| {
        CODING
            .captures(line)
            .is_some_and(|c| !matches!(&*c[1].to_ascii_lowercase(), "utf-8" | "utf8" | "utf_8"))
    };
    LINE_END.is_match(text)
        || match lang {
            Lang::C => C.is_match(text),
            Lang::Go => GO.is_match(text),
            Lang::Java => text.contains("\\u"),
            Lang::Python => text.lines().take(2).any(other_encoding),
            Lang::JavaScript | Lang::Jsx => {
                let first = text.trim_start_matches('\u{feff}');
                // Comments to a browser's script, but not to a module.
                text.contains("<!--")
                    || text.contains("-->")
                    || first.starts_with("#!") && !first.starts_with("#!/")
            }
            _ => false,
        }
}

fn with_blanks(text: &str, comments: &[Range<usize>]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut from = 0;
    for comment in comments {
        out.push_str(&text[from..comment.start]);
        out.extend(text[comment.clone()].chars().map(|c| match c {
            '\n' | '\r' => c,
            _ => ' ',
        }));
        from = comment.end;
    }
    out.push_str(&text[from..]);
    out
}

fn is_word(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'$') || byte >= 0x80
}

/// Words a value can follow, so `/` after one opens a regular expression.
const BEFORE_VALUE: [&str; 17] = [
    "break",
    "case",
    "continue",
    "debugger",
    "default",
    "delete",
    "do",
    "else",
    "export",
    "extends",
    "in",
    "instanceof",
    "new",
    "return",
    "throw",
    "typeof",
    "void",
];

/// JavaScript's words that are names in some places.
const MAYBE_NAMES: [&str; 3] = ["await", "of", "yield"];

/// How a string ends and what it can hold.
struct Text<'a> {
    close: &'a str,
    /// What escapes the character after it, or `""` when nothing does.
    escape: &'a str,
    multiline: bool,
    /// What opens code inside it, and the bracket that closes that.
    code: Option<(&'a str, u8)>,
}

impl<'a> Text<'a> {
    fn plain(close: &'a str) -> Self {
        Self {
            close,
            escape: "\\",
            multiline: false,
            code: None,
        }
    }
}

/// Walks a file, noting where its comments are. Every method that answers
/// `None` means it can't be sure of the rest of the file.
struct Scanner<'a> {
    text: &'a str,
    bytes: &'a [u8],
    at: usize,
    lang: Lang,
    depth: usize,
    /// The program reads its doc comments.
    keeps_docs: bool,
    comments: Vec<Range<usize>>,
}

impl<'a> Scanner<'a> {
    fn peek(&self, ahead: usize) -> Option<u8> {
        self.bytes.get(self.at + ahead).copied()
    }

    fn sees(&self, what: &str) -> bool {
        let rest = self.bytes.get(self.at..);
        rest.is_some_and(|rest| rest.starts_with(what.as_bytes()))
    }

    fn is_js(&self) -> bool {
        matches!(self.lang, Lang::JavaScript | Lang::Jsx)
    }

    /// The end of the line `from` is on, its line break left out.
    fn line_end(&self, from: usize) -> usize {
        let rest = &self.bytes[from..];
        from + rest.iter().position(|b| *b == b'\n').unwrap_or(rest.len())
    }

    fn skip_start(&mut self) {
        if self.sees("\u{feff}") {
            self.at = "\u{feff}".len();
        }
        if self.sees("#!/") {
            self.at = self.line_end(self.at);
        }
    }

    fn deeper(&mut self) -> Option<()> {
        self.depth += 1;
        (self.depth <= MAX_NESTING).then_some(())
    }

    /// Goes past a comment, if one starts here.
    fn comment(&mut self) -> Option<bool> {
        let start = self.at;
        let line = match self.lang {
            Lang::Python => "#",
            Lang::Css => "",
            _ => "//",
        };
        if !line.is_empty() && self.sees(line) {
            self.at = self.line_end(start);
            // It goes on onto the next line.
            let joined = self.text[start..self.at].trim_end().ends_with('\\');
            // An address outside quotes.
            let address = self.lang == Lang::Scss && self.text[..start].ends_with(':');
            if self.lang == Lang::C && joined || address {
                return None;
            }
            self.note(start);
            return Some(true);
        }
        if self.lang == Lang::Python || !self.sees("/*") {
            return Some(false);
        }
        let nests = matches!(self.lang, Lang::Kotlin | Lang::Rust | Lang::Swift);
        let mut open = 1;
        self.at += 2;
        while open > 0 {
            if self.sees("*/") {
                open -= 1;
                self.at += 2;
            } else if nests && self.sees("/*") {
                open += 1;
                self.at += 2;
            } else if self.at < self.bytes.len() {
                self.at += 1;
            } else {
                return None;
            }
        }
        self.note(start);
        Some(true)
    }

    /// Notes the comment from `start`, unless the compiler or the program acts on it.
    fn note(&mut self, start: usize) {
        let acted_on: &[&str] = match self.lang {
            Lang::Go => &[
                "//go:",
                "//export ",
                "//line ",
                "/*line ",
                "// +build",
                "//+build",
            ],
            Lang::Rust if self.keeps_docs => &["///", "//!", "/**", "/*!"],
            _ => &[],
        };
        let comment = &self.text[start..self.at];
        if !acted_on.iter().any(|mark| comment.starts_with(mark)) {
            self.comments.push(start..self.at);
        }
    }

    /// Goes past the rest of a string whose opening quote was just passed.
    fn string(&mut self, kind: &Text<'_>) -> Option<()> {
        loop {
            let byte = self.peek(0)?;
            if let Some((open, close)) = kind.code
                && self.sees(open)
            {
                self.at += open.len();
                self.code(Some(close))?;
            } else if !kind.escape.is_empty() && self.sees(kind.escape) {
                self.at += kind.escape.len() + 1;
            } else if self.sees(kind.close) {
                self.at += kind.close.len();
                // Kotlin's raw string takes in every quote but the last three.
                let raw = self.lang == Lang::Kotlin && kind.close.len() == 3;
                while raw && self.peek(0) == Some(b'"') {
                    self.at += 1;
                }
                return Some(());
            } else if byte == b'\n' && !kind.multiline {
                return None;
            } else {
                self.at += 1;
            }
        }
    }

    /// Goes past a string or character, if one starts here.
    fn literal(&mut self) -> Option<bool> {
        let byte = self.peek(0)?;
        match self.lang {
            Lang::Python => return self.python_string(),
            Lang::Swift => return self.swift_string(),
            Lang::Rust => {
                if self.rust_raw_string()? {
                    return Some(true);
                }
                if byte == b'\'' {
                    return self.rust_quote();
                }
            }
            _ => {}
        }
        if !matches!(byte, b'"' | b'\'' | b'`') {
            return Some(false);
        }
        let triple = matches!(self.lang, Lang::Java | Lang::Kotlin) && self.sees("\"\"\"");
        let interpolated = Some(("${", b'}'));
        let kind = match (self.lang, byte) {
            (Lang::Java, _) if triple => Text {
                multiline: true,
                ..Text::plain("\"\"\"")
            },
            (Lang::Kotlin, _) if triple => Text {
                close: "\"\"\"",
                escape: "",
                multiline: true,
                code: interpolated,
            },
            (Lang::Kotlin, b'"') => Text {
                code: interpolated,
                ..Text::plain("\"")
            },
            (Lang::Rust, b'"') => Text {
                multiline: true,
                ..Text::plain("\"")
            },
            (Lang::Scss, b'"' | b'\'') => Text {
                code: Some(("#{", b'}')),
                ..Text::plain(if byte == b'"' { "\"" } else { "'" })
            },
            (Lang::JavaScript | Lang::Jsx, b'`') => Text {
                multiline: true,
                code: interpolated,
                ..Text::plain("`")
            },
            (Lang::Go, b'`') => Text {
                multiline: true,
                escape: "",
                ..Text::plain("`")
            },
            // A quoted name, which can hold anything, `//` included.
            (Lang::Kotlin, b'`') => Text {
                escape: "",
                ..Text::plain("`")
            },
            (_, b'`') => return None,
            (_, b'\'') => Text::plain("'"),
            _ => Text::plain("\""),
        };
        self.at += if triple { 3 } else { 1 };
        self.string(&kind)?;
        Some(true)
    }

    /// `r"…"` and `r#"…"#`, with a `b` or `c` before them or not.
    fn rust_raw_string(&mut self) -> Option<bool> {
        let opens = |p: &&str| self.sees(p) && matches!(self.peek(p.len()), Some(b'"' | b'#'));
        let Some(prefix) = ["r", "br", "cr"].into_iter().find(opens) else {
            return Some(false);
        };
        let rest = &self.bytes[self.at + prefix.len()..];
        let hashes = rest.iter().take_while(|b| **b == b'#').count();
        // Otherwise a raw name, such as `r#type`.
        if rest.get(hashes) != Some(&b'"') {
            return Some(false);
        }
        self.at += prefix.len() + hashes + 1;
        self.string(&Text {
            close: &format!("\"{}", "#".repeat(hashes)),
            escape: "",
            multiline: true,
            code: None,
        })?;
        Some(true)
    }

    /// A character, or the quote of a lifetime.
    fn rust_quote(&mut self) -> Option<bool> {
        self.at += 1;
        let mut rest = self.text[self.at..].chars();
        let first = rest.next()?;
        if first == '\\' || rest.next() == Some('\'') {
            // Past the first character, which can be a quote.
            self.at += if first == '\\' { 2 } else { first.len_utf8() };
            self.string(&Text::plain("'"))?;
            return Some(true);
        }
        let name = self.bytes[self.at..].iter().take_while(|b| is_word(**b));
        // Its last letters would be read as a raw string's prefix.
        (!matches!(self.peek(name.count()), Some(b'"' | b'#'))).then_some(true)
    }

    fn swift_string(&mut self) -> Option<bool> {
        let rest = &self.bytes[self.at..];
        if rest.first() == Some(&b'`') {
            self.at += 1;
            self.string(&Text::plain("`"))?;
            return Some(true);
        }
        let hashes = rest.iter().take_while(|b| **b == b'#').count();
        // A regular expression between `#/` and `/#`.
        if hashes > 0 && rest.get(hashes) == Some(&b'/') {
            return None;
        }
        if rest.get(hashes) != Some(&b'"') {
            // Past the whole run, or a long one would be counted again at each `#`.
            self.at += hashes;
            return Some(hashes > 0);
        }
        let triple = rest[hashes..].starts_with(b"\"\"\"");
        let quote = if triple { "\"\"\"" } else { "\"" };
        let mark = "#".repeat(hashes);
        // One line, so it is a short string that opens with quotes.
        let line = &self.text[self.at + hashes + 1..self.line_end(self.at)];
        if hashes > 0 && triple && line.contains(&format!("\"{mark}")) {
            return None;
        }
        self.at += hashes + quote.len();
        self.string(&Text {
            close: &format!("{quote}{mark}"),
            escape: &format!("\\{mark}"),
            multiline: triple,
            code: Some((&format!("\\{mark}("), b')')),
        })?;
        Some(true)
    }

    fn python_string(&mut self) -> Option<bool> {
        let rest = &self.bytes[self.at..];
        let is_prefix = |b: &&u8| b"rbuft".contains(&b.to_ascii_lowercase());
        let prefix = rest.iter().take_while(is_prefix).count();
        let quote = match rest.get(prefix) {
            Some(b'"') if prefix <= 2 => "\"",
            Some(b'\'') if prefix <= 2 => "'",
            _ => return Some(false),
        };
        let letters = rest[..prefix].to_ascii_lowercase();
        let long = quote.repeat(3);
        let triple = rest[prefix..].starts_with(long.as_bytes());
        let close = if triple { long.as_str() } else { quote };
        self.at += prefix + close.len();
        if letters.contains(&b'f') || letters.contains(&b't') {
            self.python_format_string(close, triple)?;
        } else {
            self.string(&Text {
                multiline: triple,
                ..Text::plain(close)
            })?;
        }
        Some(true)
    }

    fn python_format_string(&mut self, close: &str, triple: bool) -> Option<()> {
        loop {
            match self.peek(0)? {
                // It doesn't escape a brace, which still opens a value.
                b'\\' if self.peek(1) == Some(b'{') => self.at += 1,
                b'\\' => self.at += 2,
                b'{' if self.peek(1) == Some(b'{') => self.at += 2,
                b'{' => {
                    self.at += 1;
                    self.python_format_value()?;
                }
                _ if self.sees(close) => {
                    self.at += close.len();
                    return Some(());
                }
                b'\n' if !triple => return None,
                _ => self.at += 1,
            }
        }
    }

    /// The value in a format string's braces.
    fn python_format_value(&mut self) -> Option<()> {
        self.deeper()?;
        let mut open = 0;
        // After the colon come only a format's own characters, quotes among them.
        let mut in_format = false;
        loop {
            let byte = self.peek(0)?;
            if in_format && byte == b'{' {
                self.at += 1;
                self.python_format_value()?;
                continue;
            }
            if !in_format && self.python_string()? {
                continue;
            }
            match byte {
                // A comment, whose own brackets and quotes would be counted.
                b'#' if !in_format => return None,
                b'}' if open == 0 => {
                    self.at += 1;
                    self.depth -= 1;
                    return Some(());
                }
                b'(' | b'[' | b'{' => open += 1,
                b')' | b']' | b'}' if open > 0 => open -= 1,
                b':' if open == 0 => in_format = true,
                _ => {}
            }
            self.at += 1;
            // A whole word, so its last letters aren't read as a string's prefix.
            while is_word(byte) && !in_format && self.peek(0).is_some_and(is_word) {
                self.at += 1;
            }
        }
    }

    /// Goes past code up to the `close` that ends it, or to the end of the file.
    fn code(&mut self, close: Option<u8>) -> Option<()> {
        self.deeper()?;
        // Each open bracket, and whether it holds the condition of an `if` or a loop.
        let mut open: Vec<(u8, bool)> = Vec::new();
        // The last token ended a value, so `/` divides it and `<` compares it.
        let mut value = false;
        // Only a parser could say whether it did: a brace closes a block or an object.
        let mut unsure = false;
        let mut before_condition = false;
        let mut before_member = false;
        // Whether a space or a comment, and a line break, came before this.
        let mut gap = false;
        let mut new_line = false;
        while let Some(byte) = self.peek(0) {
            let start = self.at;
            if self.comment()? {
                gap = true;
                new_line |= self.text[start..self.at].contains('\n');
                continue;
            }
            if byte.is_ascii_whitespace() {
                self.at += 1;
                gap = true;
                new_line |= byte == b'\n';
                continue;
            }
            let after_gap = std::mem::take(&mut gap);
            let on_new_line = std::mem::take(&mut new_line);
            let was_unsure = std::mem::take(&mut unsure);
            let is_condition = std::mem::take(&mut before_condition);
            let is_member = std::mem::take(&mut before_member);
            if self.literal()? {
                value = true;
                continue;
            }
            let spaced = self.at > 0 && self.bytes[self.at - 1].is_ascii_whitespace();
            if is_word(byte) {
                let word = self.word()?;
                before_condition = !is_member
                    && (matches!(word, "if" | "while" | "for" | "with")
                        || is_condition && word == "await");
                unsure = self.is_js() && !is_member && MAYBE_NAMES.contains(&word);
                value = is_member || !(before_condition || BEFORE_VALUE.contains(&word));
                if self.lang != Lang::Css && self.lang != Lang::Scss {
                    // C++'s raw strings end at a word of the author's choosing, and
                    // Kotlin's dollars say how many open a value.
                    let raw = (self.lang == Lang::C && word.ends_with('R'))
                        || (self.lang == Lang::Kotlin && word.ends_with('$'));
                    if raw && self.peek(0) == Some(b'"') {
                        return None;
                    }
                } else if word.eq_ignore_ascii_case("url") {
                    self.css_url()?;
                }
                continue;
            }
            match byte {
                b'(' | b'[' | b'{' => {
                    open.push((byte, is_condition));
                    value = false;
                }
                b')' | b']' | b'}' => {
                    let Some((opened, held_condition)) = open.pop() else {
                        if close != Some(byte) {
                            return None;
                        }
                        self.at += 1;
                        self.depth -= 1;
                        return Some(());
                    };
                    if !matches!((opened, byte), (b'(', b')') | (b'[', b']') | (b'{', b'}')) {
                        return None;
                    }
                    value = !held_condition;
                    unsure = byte == b'}';
                }
                b'/' if self.is_js() && (was_unsure || value && on_new_line) => return None,
                b'/' if self.is_js() && !value => {
                    self.js_regex()?;
                    value = true;
                    continue;
                }
                // It may open a regular expression, which can't start with a space.
                b'/' if self.lang == Lang::Swift
                    && (!value
                        || spaced
                            && self
                                .peek(1)
                                .is_some_and(|b| !b.is_ascii_whitespace() && b != b'=')) =>
                {
                    return None;
                }
                b'<' if self.lang == Lang::Jsx
                    && (!value || was_unsure)
                    && self.may_open_element() =>
                {
                    return None;
                }
                b'<' if self.lang == Lang::Jsx
                    && (!value || was_unsure)
                    && self.opens_element() =>
                {
                    if was_unsure {
                        return None;
                    }
                    self.jsx_element()?;
                    value = true;
                    continue;
                }
                b'+' | b'-' if self.peek(1) == Some(byte) => {
                    self.at += 1;
                    unsure = true;
                }
                // Right after a value it is TypeScript's, and the value goes on.
                b'!' => {
                    unsure = was_unsure || value && after_gap;
                    value &= !after_gap;
                }
                b'.' if self.is_js() && self.sees("...") => {
                    self.at += 2;
                    value = false;
                }
                // A name comes next, whatever word it is.
                b'.' | b'#' if self.is_js() => before_member = true,
                b'\\' if self.lang == Lang::Python => {
                    self.at += 1;
                    // The statement goes on onto the next line, and nothing else follows it.
                    if !self.sees("\n") && !self.sees("\r\n") {
                        return None;
                    }
                }
                // It can spell a name another way, such as `url`.
                b'\\' if matches!(self.lang, Lang::Css | Lang::Scss) => return None,
                b'\\' if self.peek(1).is_some_and(|b| b"\"'`/*#".contains(&b)) => {
                    return None;
                }
                _ if byte.is_ascii_control() => return None,
                _ => value = false,
            }
            self.at += 1;
        }
        self.depth -= 1;
        (close.is_none() && open.is_empty()).then_some(())
    }

    fn word(&mut self) -> Option<&'a str> {
        let start = self.at;
        let number = self.bytes[start].is_ascii_digit();
        while let Some(byte) = self.peek(0) {
            // C++ groups a number's digits with quotes.
            let grouped = self.lang == Lang::C
                && number
                && byte == b'\''
                && self.peek(1).is_some_and(|b| b.is_ascii_hexdigit());
            if !is_word(byte) && !grouped {
                break;
            }
            self.at += 1;
        }
        let word = &self.text[start..self.at];
        // Some languages end a word at these.
        let has_space = word.contains(|c: char| c.is_whitespace() || c == '\u{feff}');
        (!has_space).then_some(word)
    }

    /// An address without quotes, where `//` and `/*` are part of it.
    fn css_url(&mut self) -> Option<()> {
        if self.peek(0) == Some(b'(') {
            let inside = &self.text[self.at + 1..];
            if !inside.trim_start().starts_with(['"', '\'']) {
                let address = &inside[..inside.find(')')?];
                if address.contains(['"', '\'', '(', '{', '\\']) {
                    return None;
                }
                self.at += address.len() + 2;
            }
        }
        Some(())
    }

    fn js_regex(&mut self) -> Option<()> {
        self.at += 1;
        let mut in_class = false;
        loop {
            match self.peek(0)? {
                b'\n' => return None,
                b'\\' => self.at += 1,
                b'[' => in_class = true,
                b']' => in_class = false,
                b'/' if !in_class => {
                    self.at += 1;
                    return Some(());
                }
                _ => {}
            }
            self.at += 1;
        }
    }

    /// Whether the `<` here could open an element or a type parameter.
    fn may_open_element(&self) -> bool {
        static EXTENDS: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"^<[^>]*\bextends\b").expect("valid pattern"));
        self.peek(1).is_some_and(|b| b.is_ascii_whitespace())
            || EXTENDS.is_match(&self.text[self.at..])
    }

    /// Whether the `<` here opens an element, not a type parameter.
    fn opens_element(&self) -> bool {
        static TYPE_PARAMETER: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"^<\s*(const\s+)?[A-Za-z_$][\w$]*\s*(,|=)").expect("valid pattern")
        });
        let next = self.peek(1);
        next.is_some_and(|b| b == b'>' || b.is_ascii_alphabetic() || matches!(b, b'_' | b'$'))
            && !TYPE_PARAMETER.is_match(&self.text[self.at..])
    }

    fn jsx_element(&mut self) -> Option<()> {
        self.deeper()?;
        self.at += 1;
        loop {
            if self.comment()? {
                continue;
            }
            match self.peek(0)? {
                quote @ (b'"' | b'\'') => {
                    self.at += 1;
                    let rest = &self.bytes[self.at..];
                    self.at += rest.iter().position(|b| *b == quote)? + 1;
                }
                b'{' => {
                    self.at += 1;
                    self.code(Some(b'}'))?;
                }
                // A type's arguments.
                b'<' => return None,
                b'/' if self.peek(1) == Some(b'>') => {
                    self.at += 2;
                    self.depth -= 1;
                    return Some(());
                }
                b'>' => {
                    self.at += 1;
                    break;
                }
                _ => self.at += 1,
            }
        }
        // Its text, where `//` and quotes are what the page shows.
        loop {
            match self.peek(0)? {
                b'{' => {
                    self.at += 1;
                    self.code(Some(b'}'))?;
                }
                b'<' if self.peek(1) == Some(b'/') => {
                    let end = self.text[self.at..].find('>')?;
                    if self.text[self.at + 2..self.at + end].contains('/') {
                        return None;
                    }
                    self.at += end + 1;
                    self.depth -= 1;
                    return Some(());
                }
                b'<' => self.jsx_element()?,
                _ => self.at += 1,
            }
        }
    }
}

#[cfg(test)]
#[path = "comments_tests.rs"]
mod tests;
