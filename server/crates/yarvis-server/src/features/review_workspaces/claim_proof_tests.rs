use super::*;
use crate::features::review_workspaces::git::fixture::{TestRemote, sh};
use crate::features::review_workspaces::git::{
    ReviewGitOptions, changed_files_between, review_git,
};

fn folder(files: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for (path, text) in files {
        let path = dir.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    dir
}

/// The command for the test `name` whose assertion is on the file's last line.
fn command(files: &[(&str, &str)], path: &str, name: &str) -> Result<Vec<String>, String> {
    let line = files
        .iter()
        .find(|(p, _)| *p == path)
        .map_or(1, |(_, text)| text.lines().count() as u64);
    let place = Place {
        path: path.into(),
        line,
    };
    build_command(folder(files).path(), &place, name)
}

#[test]
fn builds_each_runners_command_and_every_one_is_allowed() {
    let test = "test('sends (once)', () => {})";
    let vitest = r#"{"devDependencies":{"vitest":"3"}}"#;
    let jest = r#"{"devDependencies":{"jest":"30"}}"#;
    type Files<'a> = &'a [(&'a str, &'a str)];
    let cases: &[(Files, &str, &str, &str)] = &[
        (
            &[
                (
                    "src/a.test.ts",
                    "import 'bun:test'; test('sends (once)', f)",
                ),
                ("package.json", vitest),
            ],
            "src/a.test.ts",
            "sends (once)",
            r"bun test ./src/a.test.ts -t (^| )sends \(once\)$",
        ),
        (
            &[("src/a.test.ts", test), ("package.json", vitest)],
            "src/a.test.ts",
            "sends (once)",
            r"npx vitest run src/a.test.ts -t (^| )sends \(once\)$",
        ),
        (
            &[("src/a.test.ts", test), ("package.json", jest)],
            "src/a.test.ts",
            "sends (once)",
            r"npx jest src/a\.test\.ts --no-watchman -t (^| )sends \(once\)$",
        ),
        (
            &[
                ("tests/test_a.py", "class TestA:\n  def test_b(self): pass"),
                ("uv.lock", ""),
            ],
            "tests/test_a.py",
            "TestA::test_b",
            "uv run pytest tests/test_a.py::TestA::test_b",
        ),
        (
            &[
                ("send/a_test.go", "func TestSend(t *testing.T) {}"),
                ("go.mod", "module x"),
            ],
            "send/a_test.go",
            "TestSend",
            "go test -v -count=1 -run ^TestSend$ ./send",
        ),
    ];
    for (files, path, name, expected) in cases {
        let argv = command(files, path, name).unwrap();
        assert_eq!(argv.join(" "), *expected);
        assert_eq!(AllowedCommands::TestRunners.problem(&argv), None);
    }
}

#[test]
fn a_test_it_cant_name_or_run_has_no_command() {
    let bun = "import 'bun:test'; test('--config=evil')";
    for (path, text, name, why) in [
        (
            "src/a.test.ts",
            bun,
            "--config=evil",
            "isn't in the checkout",
        ),
        ("src/a.test.ts", bun, "other", "isn't in the checkout"),
        (
            "src/a.ts",
            "import 'bun:test'; test('x')",
            "x",
            "same file as the code",
        ),
        ("src/a.test.ts", "test('x')", "x", "no test runner"),
        (
            "a_test.go",
            "func TestA() // TestA|TestB",
            "TestA|TestB",
            "isn't in the checkout",
        ),
        (
            "tests/a.rs",
            "fn sends() {}",
            "sends",
            "isn't supported yet",
        ),
    ] {
        let err = command(&[(path, text), ("go.mod", "")], path, name).unwrap_err();
        assert!(err.contains(why), "{path} {name}: {err}");
    }
    assert!(command(&[], "../a.test.ts", "x").is_err());
}

#[test]
fn a_test_counts_only_when_it_is_the_one_holding_the_cited_line() {
    let js = r#"
describe("upload", () => {
  it("retries", () => {
    expect(tries()).toBe(3);
  });
  test.only('isn\'t slow', () => {
    expect(/a/.test("b")).toBe(false);
  });
  it.each([1, 2])("handles %s", (n) => {
    expect(n).toBe(n);
  });
  test(
    "long",
    () => {
      expect(1).toBe(1);
    });
  test(`has ${x}`, () => {
    expect(2).toBe(2);
  });
});
test.describe("group", () => {
  expect(3).toBe(3);
});
"#;
    for (line, name, found) in [
        (4, "retries", Some("retries")),
        (3, "retries", Some("retries")),
        (4, "upload", None),
        (7, "retries", None),
        (7, "isn't slow", Some("isn't slow")),
        (7, r"isn\'t slow", Some("isn't slow")),
        (10, "handles %s", None),
        (10, "isn't slow", None),
        (12, "long", Some("long")),
        (15, "long", Some("long")),
        (18, "has ${x}", None),
        (22, "group", None),
        (1, "retries", None),
    ] {
        let test = test_at("a.test.ts", js.as_bytes(), line, name);
        assert_eq!(test.as_deref(), found, "line {line}, {name}");
    }

    let py = "def test_a():\n    assert a\n\nclass TestB:\n    def helper(self):\n        pass\n\n    async def test_c(self):\n        assert c\n\ndef outer():\n    def test_d():\n        assert d\n";
    for (line, name, found) in [
        (2, "test_a", Some("test_a")),
        (9, "TestB::test_c", Some("TestB::test_c")),
        (9, "test_c", Some("TestB::test_c")),
        (9, "TestB", None),
        (9, "test_a", None),
        (13, "test_d", None),
    ] {
        let test = test_at("test_a.py", py.as_bytes(), line, name);
        assert_eq!(test.as_deref(), found, "line {line}, {name}");
    }

    let go =
        "func TestA(t *testing.T) {\n\tcheck(t)\n}\nfunc TestB(t *testing.T) {\n\tcheck(t)\n}\n";
    for (line, name, found) in [(2, "TestA", true), (5, "TestA", false), (5, "TestB", true)] {
        assert_eq!(
            test_at("a_test.go", go.as_bytes(), line, name).is_some(),
            found
        );
    }
    assert_eq!(test_at("a.rs", b"fn sends() {}", 1, "sends"), None);
}

fn ran_by(command: &str, exit_code: Option<i32>, output: &str) -> BaselineResult {
    BaselineResult {
        id: String::new(),
        argv: command.split(' ').map(String::from).collect(),
        test_files: vec![],
        passed: exit_code == Some(0),
        exit_code,
        duration_ms: 1,
        test_count: None,
        problem: None,
        excerpt: String::new(),
        missing: None,
        output: output.into(),
    }
}

fn ran(exit_code: Option<i32>, output: &str) -> BaselineResult {
    ran_by("bun test ./a.test.ts", exit_code, output)
}

const PASS: &str = " 1 pass\n 4 filtered out\n 0 fail\nRan 1 test across 1 file.";
const FAIL: &str = " 0 pass\n 1 fail\nRan 1 test across 1 file.";

#[test]
fn a_run_counts_only_when_it_says_how_one_test_went() {
    let read = |result: &BaselineResult| read_run(result, "a.test.ts", false);
    assert_eq!(read(&ran(Some(0), PASS)), TestRun::Passed);
    assert_eq!(read(&ran(Some(1), FAIL)), TestRun::Failed);
    for (result, why) in [
        (ran(None, PASS), "stopped"),
        (ran(Some(0), ""), "how many tests ran"),
        (
            ran(
                Some(0),
                " 0 pass\n 1 skip\n 0 fail\nRan 1 test across 1 file.",
            ),
            "no test matched",
        ),
        (
            ran(Some(0), " 2 pass\n 0 fail\nRan 2 tests across 1 file."),
            "2 tests match",
        ),
        (ran(Some(1), PASS), "disagree"),
        (ran(Some(0), FAIL), "disagree"),
        (
            BaselineResult {
                missing: Some("bun isn't installed".into()),
                ..ran(Some(1), FAIL)
            },
            "isn't installed",
        ),
    ] {
        let TestRun::CouldntRun(said) = read(&result) else {
            panic!("{result:?} counted");
        };
        assert!(said.contains(why), "{said}");
    }
}

const VITEST: &str = "npx vitest run src/a.test.ts -t x";
const JEST: &str = r"npx jest src/a\.test\.ts --no-watchman -t x";
const PYTEST: &str = "uv run pytest tests/test_a.py::test_x";
const GO: &str = "go test -v -count=1 -run ^TestX$ ./send";

fn read_as(command: &str, exit_code: i32, output: &str, on_base: bool) -> TestRun {
    let path = match command {
        PYTEST => "tests/test_a.py",
        GO => "send/a_test.go",
        _ => "src/a.test.ts",
    };
    read_run(&ran_by(command, Some(exit_code), output), path, on_base)
}

#[test]
fn reads_a_pass_and_a_fail_from_every_runner() {
    for (command, passed, failed) in [
        (
            VITEST,
            " ✓ src/a.test.ts (3 tests | 2 skipped) 2ms\n\n Test Files  1 passed (1)\n      Tests  1 passed | 2 skipped (3)\n",
            " ❯ src/a.test.ts (3 tests | 1 failed | 2 skipped) 4ms\n\n Test Files  1 failed (1)\n      Tests  1 failed | 2 skipped (3)\n",
        ),
        (
            JEST,
            "PASS src/a.test.ts\n\nTest Suites: 1 passed, 1 total\nTests:       2 skipped, 1 passed, 3 total\n",
            "FAIL src/a.test.ts\n  ● x\n\nTest Suites: 1 failed, 1 total\nTests:       1 failed, 2 skipped, 3 total\n",
        ),
        (
            PYTEST,
            "tests/test_a.py ..   [100%]\n\n===== 2 passed in 0.01s =====\n",
            "FAILED tests/test_a.py::test_x - assert 1 == 2\n===== 1 failed, 1 passed in 0.02s =====\n",
        ),
        (
            GO,
            "=== RUN   TestX\n=== RUN   TestX/one\n--- PASS: TestX (0.00s)\n    --- PASS: TestX/one (0.00s)\nPASS\nok  \tacme/send\t0.2s\n",
            "=== RUN   TestX\n--- FAIL: TestX (0.00s)\n    --- PASS: TestX/one (0.00s)\n    --- FAIL: TestX/two (0.00s)\nFAIL\nFAIL\tacme/send\t0.2s\n",
        ),
    ] {
        assert_eq!(
            read_as(command, 0, passed, false),
            TestRun::Passed,
            "{command}"
        );
        assert_eq!(
            read_as(command, 1, failed, true),
            TestRun::Failed,
            "{command}"
        );
    }
}

#[test]
fn a_test_file_that_wont_load_is_weaker_on_the_base_and_fails_on_the_head() {
    for (command, output) in [
        (
            "bun test ./src/a.test.ts",
            "# Unhandled error between tests\n-------------------------------\nerror: Cannot find module './retry' from '/x/src/a.test.ts'\n-------------------------------\n\n 0 pass\n 1 fail\n 1 error\nRan 1 test across 1 file.",
        ),
        (
            VITEST,
            "⎯⎯⎯⎯⎯⎯ Failed Suites 1 ⎯⎯⎯⎯⎯⎯⎯\n\n FAIL  src/a.test.ts [ src/a.test.ts ]\nError: Failed to resolve import \"./retry\" from \"src/a.test.ts\". Does the file exist?\n\n Test Files  1 failed (1)\n      Tests  no tests\n",
        ),
        // ts-jest checks types before it runs anything.
        (
            JEST,
            "FAIL src/a.test.ts\n  ● Test suite failed to run\n\n    src/a.test.ts:1:10 - error TS2305: Module '\"./a\"' has no exported member 'retry'.\n\nTest Suites: 1 failed, 1 total\nTests:       0 total\n",
        ),
        (
            PYTEST,
            "==== ERRORS ====\n____ ERROR collecting tests/test_a.py ____\nE   ImportError: cannot import name 'retry' from 'app'\n==== 1 error in 0.05s ====\n",
        ),
        (
            GO,
            "send/a_test.go:4:2: undefined: Retry\nFAIL\tacme/send [build failed]\nFAIL\n",
        ),
        (
            GO,
            "# acme/send\nsend/a_test.go:3:8: package acme/retry is not in std\nFAIL\tacme/send [setup failed]\nFAIL\n",
        ),
    ] {
        assert_eq!(
            read_as(command, 1, output, true),
            TestRun::WontLoad,
            "{output}"
        );
        assert_eq!(
            read_as(command, 1, output, false),
            TestRun::Failed,
            "{output}"
        );
    }
    // A failing test that only quotes a load error did load.
    let quoted = format!("expected \"Failed Suites\", got \"ImportError\"\n{FAIL}");
    assert_eq!(
        read_run(&ran(Some(1), &quoted), "a.test.ts", true),
        TestRun::Failed
    );
}

#[test]
fn a_test_that_uses_something_the_base_lacks_is_weaker_there() {
    let pytest = |error: &str| format!("E   {error}\n===== 1 failed in 0.02s =====\n");
    for (command, output) in [
        (
            "bun test ./src/a.test.ts",
            format!("TypeError: a.retry is not a function. (In 'a.retry()')\n{FAIL}"),
        ),
        (
            "bun test ./src/a.test.ts",
            format!("error: Cannot find module './retry' from 'x'\n{FAIL}"),
        ),
        (
            "bun test ./src/a.test.ts",
            format!(
                "Error: Element type is invalid: expected a string but got: undefined.\n{FAIL}"
            ),
        ),
        (
            PYTEST,
            pytest("AttributeError: module 'app' has no attribute 'retry'"),
        ),
        (
            PYTEST,
            pytest("AttributeError: 'Client' object has no attribute 'retry'"),
        ),
        (
            PYTEST,
            pytest("TypeError: send() got an unexpected keyword argument 'tries'"),
        ),
        (PYTEST, pytest("ImportError: cannot import name 'retry'")),
    ] {
        assert_eq!(
            read_as(command, 1, &output, true),
            TestRun::WontLoad,
            "{output}"
        );
        assert_eq!(
            read_as(command, 1, &output, false),
            TestRun::Failed,
            "{output}"
        );
    }
    let none = pytest("AttributeError: 'NoneType' object has no attribute 'id'");
    assert_eq!(read_as(PYTEST, 1, &none, true), TestRun::Failed);
}

#[test]
fn a_path_other_test_files_match_is_no_result() {
    for (command, output, why) in [
        (
            VITEST,
            " ✓ src/a.test.ts (1 test)\n ↓ web/src/a.test.ts (1 test | 1 skipped)\n Test Files  1 passed | 1 skipped (2)\n      Tests  1 passed | 1 skipped (2)\n",
            "2 test files",
        ),
        (
            JEST,
            "PASS web/src/a.test.ts\nTest Suites: 1 skipped, 1 passed, 1 of 2 total\nTests:       1 skipped, 1 passed, 2 total\n",
            "2 test files",
        ),
        (
            JEST,
            "PASS web/src/a.test.ts\nTest Suites: 1 passed, 1 total\nTests:       1 passed, 1 total\n",
            "doesn't name the test's file",
        ),
    ] {
        let TestRun::CouldntRun(said) = read_as(command, 0, output, false) else {
            panic!("{output} counted");
        };
        assert!(said.contains(why), "{said}");
    }
}

#[test]
fn only_a_steady_difference_between_the_sides_proves_a_claim() {
    use ProofOutcome as O;
    use TestRun::{Failed, Passed, WontLoad};
    let none = || TestRun::CouldntRun("it timed out".into());
    for (head, base, behaviour, same) in [
        ([Passed, Passed], [Failed, Failed], O::Proved, O::NotProved),
        (
            [Passed, Passed],
            [Passed, Passed],
            O::NotProved,
            O::Unchanged,
        ),
        (
            [Passed, Passed],
            [WontLoad, WontLoad],
            O::Weak,
            O::CouldntRun,
        ),
        ([Failed, Failed], [Failed, Failed], O::Failed, O::Failed),
        ([Passed, Failed], [Failed, Failed], O::Flaky, O::Flaky),
        ([Passed, Passed], [Failed, Passed], O::Flaky, O::Flaky),
        (
            [Passed, none()],
            [Failed, Failed],
            O::CouldntRun,
            O::CouldntRun,
        ),
        (
            [Passed, Passed],
            [none(), none()],
            O::CouldntRun,
            O::CouldntRun,
        ),
    ] {
        assert_eq!(
            decide(&head, &base, false).0,
            behaviour,
            "{head:?} {base:?}"
        );
        assert_eq!(decide(&head, &base, true).0, same, "{head:?} {base:?}");
    }
}

#[test]
fn the_base_copy_keeps_the_prs_tests_and_never_writes_through_a_link() {
    assert!(from_base("src/a.ts"));
    for kept in [
        "src/a.test.ts",
        "tests/fixtures/x.json",
        "CLAUDE.md",
        ".git/config",
        "x/.GIT/config",
    ] {
        assert!(!from_base(kept), "{kept}");
    }

    let copy = folder(&[
        (
            "store/deep/new.ts",
            "the PR's folder where the base has a file",
        ),
        ("src/new.ts", "new"),
        ("src/a.ts", "head"),
        ("lib", "a file"),
    ]);
    let file = |path: &str| BaseFile {
        path: path.into(),
        bytes: b"base".to_vec(),
        executable: false,
    };
    let edits = BaseEdits {
        remove: vec![
            "src/new.ts".into(),
            "src/a.ts".into(),
            "lib".into(),
            "gone/x.ts".into(),
            "store/deep/new.ts".into(),
        ],
        write: vec![file("src/a.ts"), file("lib/old.ts"), file("store")],
    };
    apply_base_edits(copy.path(), &edits).unwrap();
    let read = |path: &str| std::fs::read_to_string(copy.path().join(path)).ok();
    assert_eq!(read("src/a.ts").as_deref(), Some("base"));
    assert_eq!(read("lib/old.ts").as_deref(), Some("base"));
    assert_eq!(read("src/new.ts"), None);
    assert_eq!(read("store").as_deref(), Some("base"));

    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("a.ts"), "mine").unwrap();
    std::os::unix::fs::symlink(outside.path(), copy.path().join("link")).unwrap();
    let edits = BaseEdits {
        remove: vec!["link/a.ts".into()],
        write: vec![],
    };
    apply_base_edits(copy.path(), &edits).unwrap();
    let edits = BaseEdits {
        remove: vec![],
        write: vec![file("link/b.ts")],
    };
    assert!(apply_base_edits(copy.path(), &edits).is_err());
    assert!(!outside.path().join("b.ts").exists());
    assert_eq!(
        std::fs::read_to_string(outside.path().join("a.ts")).unwrap(),
        "mine"
    );
}

#[tokio::test]
async fn a_real_prs_renames_deletes_and_additions_are_undone() {
    let remote = TestRemote::new();
    let git = review_git(&ReviewGitOptions::default());
    let commit = |of: &str| sh(&remote.work, &["rev-parse", of]).trim().to_string();
    let (base, head) = (commit("feature~1"), commit("feature"));
    let files = changed_files_between(&git, &remote.work, &base, &head)
        .await
        .unwrap();
    let edits = base_edits(&git, &remote.work, &base, &files).await.unwrap();

    sh(&remote.work, &["checkout", "-q", "feature"]);
    apply_base_edits(&remote.work, &edits).unwrap();
    sh(&remote.work, &["add", "-A"]);
    assert_eq!(
        sh(&remote.work, &["diff", "--cached", "--name-only", &base]),
        ""
    );
}

#[tokio::test]
async fn a_changed_package_loaded_from_ignored_build_output_is_noticed() {
    let copy = folder(&[
        (".gitignore", "dist/\n"),
        (
            "packages/built/package.json",
            r#"{"exports":{".":{"import":"./dist/index.js"}}}"#,
        ),
        ("packages/built/dist/index.js", ""),
        ("packages/source/package.json", r#"{"main":"src/index.js"}"#),
        ("packages/source/src/index.js", ""),
        ("packages/same/package.json", r#"{"main":"dist/index.js"}"#),
        ("packages/same/dist/index.js", ""),
    ]);
    sh(copy.path(), &["init", "-q"]);
    let edits = BaseEdits {
        remove: vec![
            "packages/built/src/deep/a.ts".into(),
            "packages/source/src/index.js".into(),
            "README.md".into(),
        ],
        write: vec![],
    };
    let git = review_git(&ReviewGitOptions::default());
    assert_eq!(
        built_packages(&git, copy.path(), &edits).await,
        ["packages/built"]
    );
}
