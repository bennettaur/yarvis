//! Ported from `sidecar/src/reviewWorkspaces/definitions.test.ts`.

use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use yarvis_git::GitError;
use yarvis_git::exec::CappedRunResult;

use super::super::git::fixture::{sh, write};
use super::super::git::{ReviewGitOptions, review_git};
use super::*;
use LanguageFamily::*;

fn declares(family: Option<LanguageFamily>, symbol: &str, line: &str) -> bool {
    definition_patterns(family, symbol)
        .strong
        .iter()
        .any(|p| p.is_match(line))
}

fn weakly_declares(family: LanguageFamily, symbol: &str, line: &str) -> bool {
    definition_patterns(Some(family), symbol)
        .weak
        .iter()
        .any(|p| p.is_match(line))
}

#[test]
fn is_valid_symbol_takes_identifiers_only() {
    for ok in [
        "foo",
        "_bar",
        "$el",
        "Foo123",
        "snake_case",
        "valid?",
        "save!",
    ] {
        assert!(is_valid_symbol(ok), "{ok}");
    }
    for bad in [
        "",
        "1abc",
        "a-b",
        "a.b",
        "-e",
        "--output=x",
        "a b",
        "a\nb",
        "ä",
        "a*",
        "a?b",
        "?",
        "a??",
    ] {
        assert!(!is_valid_symbol(bad), "{bad:?}");
    }
    assert!(!is_valid_symbol(&"a".repeat(201)));
}

#[test]
fn language_family_for_path_groups_languages_that_call_into_each_other() {
    assert_eq!(language_family_for_path("src/a.tsx"), Some(Js));
    assert_eq!(language_family_for_path("lib/b.mjs"), Some(Js));
    assert_eq!(language_family_for_path("A.java"), Some(Jvm));
    assert_eq!(language_family_for_path("B.kt"), Some(Jvm));
    assert_eq!(language_family_for_path("x.hpp"), Some(C));
    assert_eq!(language_family_for_path("Makefile"), None);
    assert_eq!(language_family_for_path("notes.md"), None);
}

#[test]
fn definition_patterns_find_declarations_and_skip_uses() {
    type Case<'a> = (Option<LanguageFamily>, &'a str, Vec<&'a str>, Vec<&'a str>);
    let cases: Vec<Case> = vec![
        (
            Some(Python),
            "load",
            vec![
                "def load(path):",
                "    async def load(self):",
                "class load:",
                "load = make_loader()",
            ],
            vec![
                "    load(path)",
                "x = load()",
                "from a import load",
                "loader = 1",
                "load == 2",
            ],
        ),
        (
            Some(Go),
            "Serve",
            vec![
                "func Serve(w http.ResponseWriter) {",
                "func (s *Server) Serve() error {",
                "type Serve struct {",
                "\tServe struct {",
                "var Serve = 1",
                "\tServe Mode = 3",
                "\tServe = iota",
            ],
            vec![
                "\tgo s.Serve()",
                "return Serve(x)",
                "func Served() {",
                // Reassignments in a function body, at one indent or more.
                "\tServe = Serve + 1",
                "\t\tServe = 2",
                "\t\tServe int = 2",
            ],
        ),
        (
            Some(Rust),
            "Parser",
            vec![
                "pub struct Parser {",
                "pub(crate) enum Parser<'a> {",
                "impl Parser {",
                "impl<T> Display for Parser {",
                "impl<T: Into<Vec<u8>>> From<Box<T>> for Parser {",
                "trait Parser {",
                "pub async fn Parser() {",
            ],
            vec![
                "let p = Parser::new();",
                "use crate::Parser;",
                "fn parse(p: Parser) {",
            ],
        ),
        (
            Some(Jvm),
            "render",
            vec![
                "  public String render(Model m) {",
                "  private static <T> List<T> render(int x) {",
                "  fun render(): String {",
                "  override fun render() = 1",
                "  @Override public void render() {",
                "  public <K, V extends Map<K, V>> Map<K, V> render(K k) {",
            ],
            vec![
                "    return render(m);",
                "    view.render();",
                "    String s = render(m);",
                "    new render(x);",
            ],
        ),
        (
            Some(Jvm),
            "Widget",
            vec![
                "public class Widget {",
                "data class Widget(val x: Int)",
                "object Widget {",
                "interface Widget",
            ],
            vec!["Widget w = new Widget();"],
        ),
        (
            Some(Csharp),
            "Handle",
            vec![
                "  public async Task<int> Handle(Request r) {",
                "  public int Handle { get; }",
                "  public void Handle() => Run();",
                "public class Handle {",
            ],
            vec![
                "    return Handle(r);",
                "    await Handle(r);",
                "    x.Handle();",
            ],
        ),
        (
            Some(Ruby),
            "call",
            vec![
                "  def call(env)",
                "  def self.call",
                "class call",
                "module Foo::call",
                "  attr_reader :x, :call",
            ],
            vec!["    call(env)", "    obj.call"],
        ),
        (
            Some(Php),
            "render",
            vec![
                "  public function render($x) {",
                "function &render() {",
                "class render {",
                "const render = 1;",
            ],
            vec!["    $this->render($x);", "render();"],
        ),
        (
            Some(Swift),
            "View",
            vec![
                "struct View {",
                "final class View: Base {",
                "protocol View {",
                "extension View {",
                "  private let View = 1",
            ],
            vec!["let v = View()", "View.make()"],
        ),
        (
            Some(Js),
            "handler",
            vec![
                "export function handler(req) {",
                "export const handler = async () => {",
                "  async handler(req: Req): Promise<void> {",
                "export default class handler {",
                "type handler = () => void;",
                "  private handler: Fn;",
                "  handler = () => this.go();",
                "  handler = async (e: Event): Promise<void> => {",
                "  readonly handler = <T,>(x: T) => x;",
                "  handler: (req) => respond(req),",
                "  handler: async function (req) {",
                "  async handler<T extends Map<string, Array<T>>>(x: T) {",
            ],
            vec![
                "  handler(req);",
                "app.use(handler);",
                "import { handler } from './h';",
                "  return handler(x) {",
                "  handler: 3,",
                "  this.handler = makeHandler();",
            ],
        ),
        (
            Some(Js),
            "Props",
            vec!["export type Props = { a: string };"],
            vec!["import type Props from './p';"],
        ),
        (
            Some(C),
            "parse_args",
            vec![
                "int parse_args(int argc, char **argv) {",
                "static const char *parse_args(void)",
                "struct parse_args {",
                "#define parse_args(x) foo(x)",
                "} parse_args;",
            ],
            vec![
                "  parse_args(argc, argv);",
                "  return parse_args(1);",
                "int parse_args(int argc);",
                "  x = parse_args(1, 2",
            ],
        ),
        (
            None,
            "thing",
            vec![
                "def thing():",
                "fn thing() {",
                "func thing()",
                "class thing",
                "let thing = 1",
            ],
            vec!["thing()", "x.thing"],
        ),
    ];
    for (family, symbol, yes, no) in cases {
        for line in yes {
            assert!(
                declares(family, symbol, line),
                "{family:?} should find {line:?}"
            );
        }
        for line in no {
            assert!(
                !declares(family, symbol, line),
                "{family:?} should skip {line:?}"
            );
        }
    }
}

#[test]
fn offers_python_class_attributes_and_dataclass_fields_only_as_weak_candidates() {
    for line in [
        "    name: str",
        "    name: Optional[str] = None",
        "    name = 'x'",
    ] {
        assert!(!declares(Some(Python), "name", line), "{line}");
        assert!(weakly_declares(Python, "name", line), "{line}");
    }
    assert!(!weakly_declares(Python, "name", "    name == other"));
}

#[test]
fn finds_a_ruby_predicate_or_bang_method() {
    assert!(declares(Some(Ruby), "valid?", "  def valid?"));
    assert!(declares(Some(Ruby), "save!", "  def save!(opts)"));
    assert!(!declares(Some(Ruby), "valid?", "  def valid_thing"));
}

#[test]
fn treats_the_symbol_as_text_not_a_pattern() {
    assert!(declares(Some(Js), "$el", "const $el = document.body;"));
    assert!(!declares(Some(Js), "$el", "const xel = 1;"));
}

#[test]
fn parse_grep_output_reads_path_line_and_text_including_paths_with_odd_characters() {
    let out = "abc:src/a.py\x0012\x00def foo():\nabc:dir with space/b:c.py\x003\x00foo()\nabc:x.py\x00bad\x00ignored\n";
    assert_eq!(
        parse_grep_output(out, "abc"),
        vec![
            GrepLine {
                path: "src/a.py".into(),
                line: 12,
                text: "def foo():".into()
            },
            GrepLine {
                path: "dir with space/b:c.py".into(),
                line: 3,
                text: "foo()".into()
            },
        ]
    );
}

fn has_all(hints: &[String], expected: &[&str]) -> bool {
    expected.iter().all(|e| hints.iter().any(|h| h == e))
}

#[test]
fn import_hints_read_imports_across_languages_as_path_fragments() {
    let hints = import_hints(
        "src/app/main.ts",
        "import { a } from \"./util/a\";\nimport b from \"@/lib/b\";",
    );
    assert!(has_all(&hints, &["src/app/util/a", "@/lib/b"]), "{hints:?}");
    let hints = import_hints(
        "pkg/x.py",
        "from app.models import User, Post\nimport os.path\n",
    );
    assert!(
        has_all(&hints, &["app/models", "app/models/User", "os/path"]),
        "{hints:?}"
    );
    let hints = import_hints(
        "main.go",
        "import (\n\t\"fmt\"\n\tsrv \"github.com/o/r/internal/server\"\n)\n",
    );
    assert!(
        has_all(&hints, &["fmt", "github.com/o/r/internal/server"]),
        "{hints:?}"
    );
    assert_eq!(
        import_hints("src/lib.rs", "use crate::parser::Parser;\n"),
        vec!["parser/Parser"]
    );
    assert_eq!(
        import_hints("A.java", "import com.acme.widgets.Widget;\n"),
        vec!["com/acme/widgets/Widget"]
    );
}

#[test]
fn reads_a_bare_quoted_line_as_a_go_import_only_in_a_go_file() {
    assert!(import_hints("a.ts", "const names = [\n  \"internal/server\"\n];\n").is_empty());
    assert_eq!(
        import_hints("a.go", "import (\n  \"internal/server\"\n)\n"),
        vec!["internal/server"]
    );
}

#[test]
fn drops_a_relative_import_that_climbs_out_of_the_repo() {
    assert!(import_hints("a.ts", "import x from \"../../outside\";").is_empty());
}

fn m(path: &str, line: u64) -> SymbolMatch {
    SymbolMatch {
        path: path.into(),
        line,
        column: 1,
        preview: String::new(),
    }
}

#[test]
fn rank_matches_orders_the_file_itself_its_directory_its_imports_then_the_rest() {
    let ranked = rank_matches(
        vec![
            m("z/other.py", 1),
            m("app/models/user.py", 1),
            m("pkg/sibling.py", 1),
            m("pkg/x.py", 40),
            m("pkg/x.py", 3),
        ],
        Asking {
            path: "pkg/x.py",
            line: Some(5),
        },
        &["app/models/user".into()],
    );
    assert_eq!(
        ranked
            .iter()
            .map(|r| format!("{}:{}", r.path, r.line))
            .collect::<Vec<_>>(),
        vec![
            "pkg/x.py:3",
            "pkg/x.py:40",
            "pkg/sibling.py:1",
            "app/models/user.py:1",
            "z/other.py:1",
        ]
    );
}

#[test]
fn rank_matches_matches_a_package_import_against_a_file_in_that_directory() {
    let ranked = rank_matches(
        vec![m("cmd/a.go", 1), m("internal/server/server.go", 1)],
        Asking {
            path: "main.go",
            line: None,
        },
        &["github.com/o/r/internal/server".into()],
    );
    assert_eq!(ranked[0].path, "internal/server/server.go");
}

fn grep_of(lines: &[(&str, u64, &str)], truncated: bool) -> GrepResult {
    GrepResult {
        lines: lines
            .iter()
            .map(|(path, line, text)| GrepLine {
                path: (*path).into(),
                line: *line,
                text: (*text).into(),
            })
            .collect(),
        truncated,
        timed_out: false,
    }
}

fn query<'a>(symbol: &'a str, path: &'a str) -> SymbolQuery<'a> {
    SymbolQuery {
        symbol,
        path,
        line: None,
        content: None,
    }
}

#[test]
fn pick_definitions_skips_comment_lines_in_every_language() {
    let found = grep_of(
        &[
            ("a.ts", 1, "// function render() is in b.ts"),
            ("a.py", 2, "# def render(): moved"),
            ("a.c", 3, " * int render(void) {"),
            ("a.sql", 4, "-- function render"),
            ("b.ts", 9, "export function render() {"),
            ("a.h", 5, "#define render(x) draw(x)"),
        ],
        false,
    );
    let result = pick_definitions(&found, &query("render", "z.ts"));
    assert_eq!(
        result
            .matches
            .iter()
            .map(|m| m.path.as_str())
            .collect::<Vec<_>>(),
        vec!["a.h", "b.ts"]
    );
}

#[test]
fn pick_definitions_ranks_weak_candidates_after_every_strong_one() {
    let found = grep_of(
        &[
            ("app/models.py", 3, "    name: str"),
            ("lib/other.py", 1, "def name():"),
        ],
        false,
    );
    let result = pick_definitions(&found, &query("name", "app/models.py"));
    assert_eq!(
        result
            .matches
            .iter()
            .map(|m| m.path.as_str())
            .collect::<Vec<_>>(),
        vec!["lib/other.py", "app/models.py"]
    );
}

#[test]
fn carries_the_searchs_truncation_through() {
    let found = grep_of(&[("a.py", 1, "def f():")], true);
    assert!(pick_definitions(&found, &query("f", "a.py")).truncated);
    assert!(pick_references(&found, &query("f", "a.py")).truncated);
}

#[test]
fn finds_the_column_after_a_long_prefix_and_keeps_the_preview_short() {
    let text = format!("{}def f():{}", " ".repeat(300), "x".repeat(5000));
    let result = pick_references(&grep_of(&[("a.py", 1, &text)], false), &query("f", "a.py"));
    assert_eq!(result.matches[0].column, 305);
    assert!(result.matches[0].preview.len() <= 200);
}

fn elapsed_ms(run: impl FnOnce()) -> u128 {
    let started = Instant::now();
    run();
    started.elapsed().as_millis()
}

#[test]
fn reads_imports_out_of_hostile_files_in_well_under_a_second() {
    let inputs = [
        "\n".repeat(2_000_000),
        "import ".repeat(45_000),
        format!("import{}", " ".repeat(500_000)),
        format!("from {}", "a.".repeat(200_000)),
        format!("\"{}", "x".repeat(1_000_000)),
        format!("#include {}", "\t".repeat(500_000)),
    ];
    for content in &inputs {
        for path in ["a.ts", "a.go", "a.py"] {
            // Debug builds run regexes several times slower than the sidecar's
            // JIT, so the bound is looser than its 250ms.
            let ms = elapsed_ms(|| {
                import_hints(path, content);
            });
            assert!(ms < 1000, "{path}: {ms}ms");
        }
    }
}

#[test]
fn matches_declaration_patterns_against_long_lines_quickly() {
    let texts = [
        "  ".repeat(50_000),
        format!("int {}f(", "* ".repeat(50_000)),
        format!("fn f{}", "<".repeat(50_000)),
    ];
    let lines: Vec<(String, u64, String)> = texts
        .iter()
        .enumerate()
        .map(|(i, t)| (format!("x{i}.c"), 1, format!("{t} f")))
        .collect();
    let refs: Vec<(&str, u64, &str)> = lines
        .iter()
        .map(|(p, l, t)| (p.as_str(), *l, t.as_str()))
        .collect();
    let found = grep_of(&refs, false);
    let ms = elapsed_ms(|| {
        pick_definitions(&found, &query("f", "a.c"));
    });
    assert!(ms < 1000, "{ms}ms");
}

struct Repo {
    _dir: tempfile::TempDir,
    path: PathBuf,
    sha: String,
}

fn fixture_repo() -> Repo {
    let dir = tempfile::Builder::new()
        .prefix("yarvis-defs-")
        .tempdir()
        .unwrap();
    let repo = dir.path().to_path_buf();
    sh(&repo, &["init", "-q"]);
    write(
        &repo,
        "app/models.py",
        "class User:\n    pass\n\ndef load_user(id):\n    return User()\n",
    );
    write(
        &repo,
        "app/views.py",
        "from app.models import load_user\n\ndef show(id):\n    return load_user(id)\n",
    );
    write(&repo, "other/models.py", "def load_user():\n    pass\n");
    write(&repo, "web/user.ts", "export function load_user() {}\n");
    write(&repo, "bin.dat", "load_user\u{0}\u{1}");
    // Generated and installed code is left out of every search.
    write(&repo, "dist/models.py", "def load_user():\n    pass\n");
    write(
        &repo,
        "web/node_modules/x/models.py",
        "def load_user():\n    pass\n",
    );
    write(&repo, "static/app.min.js", "function load_user(){}\n");
    write(
        &repo,
        "gen/many.py",
        "load_user\n".repeat(MAX_MATCHES_PER_FILE + 5),
    );
    sh(&repo, &["add", "-A", "-f"]);
    sh(&repo, &["commit", "-q", "-m", "fixture"]);
    let sha = sh(&repo, &["rev-parse", "HEAD"]).trim().to_string();
    // A change after the commit must not be seen: the search reads the commit.
    write(
        &repo,
        "app/models.py",
        "def load_user_changed():\n    pass\n",
    );
    Repo {
        _dir: dir,
        path: repo,
        sha,
    }
}

fn search_runner() -> std::sync::Arc<dyn CappedGitRunner> {
    review_git(&ReviewGitOptions::default()).search
}

#[tokio::test]
async fn finds_a_python_definition_the_imported_module_first_within_the_language() {
    let r = fixture_repo();
    let found = grep_symbol(
        &*search_runner(),
        &r.path,
        &r.sha,
        "load_user",
        Some(Python),
    )
    .await
    .unwrap();
    let result = pick_definitions(
        &found,
        &SymbolQuery {
            symbol: "load_user",
            path: "app/views.py",
            line: Some(4),
            content: Some("from app.models import load_user\n"),
        },
    );
    assert_eq!(
        result
            .matches
            .iter()
            .map(|r| format!("{}:{}:{}", r.path, r.line, r.column))
            .collect::<Vec<_>>(),
        vec!["app/models.py:4:5", "other/models.py:1:5"]
    );
    // gen/many.py reached the per-file cap, so there may be more.
    assert!(result.truncated);
}

#[tokio::test]
async fn finds_references_as_whole_words_ranked_from_the_asking_file_less_generated_code() {
    let r = fixture_repo();
    let found = grep_symbol(
        &*search_runner(),
        &r.path,
        &r.sha,
        "load_user",
        Some(Python),
    )
    .await
    .unwrap();
    let result = pick_references(
        &found,
        &SymbolQuery {
            symbol: "load_user",
            path: "app/views.py",
            line: Some(4),
            content: None,
        },
    );
    assert_eq!(
        result.matches[..3]
            .iter()
            .map(|r| format!("{}:{}", r.path, r.line))
            .collect::<Vec<_>>(),
        vec!["app/views.py:4", "app/views.py:1", "app/models.py:4"]
    );
    assert!(!result.matches.iter().any(|r| r.path.starts_with("dist/")));
    assert!(
        !result
            .matches
            .iter()
            .any(|r| r.path.contains("node_modules"))
    );
    assert_eq!(
        result
            .matches
            .iter()
            .filter(|r| r.path == "gen/many.py")
            .count(),
        MAX_MATCHES_PER_FILE
    );
}

#[tokio::test]
async fn leaves_minified_files_out_of_an_all_files_search() {
    let r = fixture_repo();
    let found = grep_symbol(&*search_runner(), &r.path, &r.sha, "load_user", None)
        .await
        .unwrap();
    assert!(found.lines.iter().any(|l| l.path == "web/user.ts"));
    assert!(!found.lines.iter().any(|l| l.path == "static/app.min.js"));
}

#[tokio::test]
async fn answers_with_nothing_for_a_symbol_nobody_uses() {
    let r = fixture_repo();
    let found = grep_symbol(&*search_runner(), &r.path, &r.sha, "nowhere", Some(Python))
        .await
        .unwrap();
    assert_eq!(
        found,
        GrepResult {
            lines: vec![],
            truncated: false,
            timed_out: false
        }
    );
}

#[tokio::test]
async fn refuses_a_symbol_that_isnt_an_identifier_before_running_git() {
    let r = fixture_repo();
    let err = grep_symbol(
        &*search_runner(),
        &r.path,
        &r.sha,
        "--open-files-in-pager=sh",
        None,
    )
    .await
    .unwrap_err();
    assert_eq!(err.to_string(), "invalid symbol");
}

type CappedFuture<'a> =
    Pin<Box<dyn std::future::Future<Output = Result<CappedRunResult, GitError>> + Send + 'a>>;

/// Passes a search through to the real runner with a smaller byte cap.
struct Capped {
    inner: std::sync::Arc<dyn CappedGitRunner>,
    asked: AtomicUsize,
}

impl CappedGitRunner for Capped {
    fn run_capped(
        &self,
        args: Vec<String>,
        cwd: PathBuf,
        timeout: Duration,
        max_bytes: usize,
    ) -> CappedFuture<'_> {
        self.asked.store(max_bytes, Ordering::SeqCst);
        self.inner.run_capped(args, cwd, timeout, 200)
    }
}

#[tokio::test]
async fn stops_git_at_the_byte_cap_and_reports_what_it_had_as_truncated() {
    let r = fixture_repo();
    let capped = Capped {
        inner: search_runner(),
        asked: AtomicUsize::new(0),
    };
    let found = grep_symbol(&capped, &r.path, &r.sha, "load_user", None)
        .await
        .unwrap();
    assert!(capped.asked.load(Ordering::SeqCst) > 0);
    assert!(found.truncated);
    assert!(!found.lines.is_empty());
    // Cut back to whole lines.
    assert!(found.lines.iter().all(|l| l.text.contains("load_user")));
}

/// Answers every search with one fixed result.
struct Fixed(CappedRunResult);

impl CappedGitRunner for Fixed {
    fn run_capped(&self, _: Vec<String>, _: PathBuf, _: Duration, _: usize) -> CappedFuture<'_> {
        let result = self.0.clone();
        Box::pin(async move { Ok(result) })
    }
}

#[tokio::test]
async fn reports_a_search_that_ran_out_of_time_as_timed_out_with_what_it_had() {
    let r = fixture_repo();
    let slow = Fixed(CappedRunResult {
        stdout: String::new(),
        stderr: String::new(),
        exit_code: 143,
        stopped: Some(Stopped::Timeout),
    });
    assert_eq!(
        grep_symbol(&slow, &r.path, &r.sha, "x", Some(Python))
            .await
            .unwrap(),
        GrepResult {
            lines: vec![],
            truncated: true,
            timed_out: true
        }
    );
}

#[tokio::test]
async fn keeps_gits_error_text_out_of_what_it_returns() {
    let r = fixture_repo();
    let failing = Fixed(CappedRunResult {
        stdout: String::new(),
        stderr: format!("fatal: bad object in {}", r.path.display()),
        exit_code: 128,
        stopped: None,
    });
    let err = grep_symbol(&failing, &r.path, &r.sha, "x", Some(Python))
        .await
        .unwrap_err();
    assert!(!err.to_string().contains(&*r.path.to_string_lossy()));
}

#[test]
fn names_each_family_as_it_serializes() {
    for family in LanguageFamily::ALL {
        assert_eq!(
            serde_json::to_value(family).unwrap(),
            serde_json::json!(family.as_str())
        );
    }
}
