//! Ported from `sidecar/src/reviewWorkspaces/mutants.test.ts`.

use std::fs;
use std::os::unix::fs::symlink;

use serde_json::json;

use super::*;

const SOURCE: &str = "export function discountedTotal(total: number, isMember: boolean): number {
  if (total < 0) throw new Error(\"negative\");
  if (total >= 100) {
    return isMember ? total * 0.8 : total * 0.9;
  }
  return total;
}

export function shippingFee(total: number): number {
  return total >= 50 ? 0 : 5;
}
";

struct Fixture {
    _dirs: (tempfile::TempDir, tempfile::TempDir),
    root: PathBuf,
    outside: PathBuf,
    changed: HashSet<String>,
}

impl Fixture {
    fn new() -> Self {
        let root_dir = tempfile::Builder::new()
            .prefix("yarvis-mutants-")
            .tempdir()
            .unwrap();
        let outside_dir = tempfile::Builder::new()
            .prefix("yarvis-mutants-outside-")
            .tempdir()
            .unwrap();
        let root = fs::canonicalize(root_dir.path()).unwrap();
        let outside = fs::canonicalize(outside_dir.path()).unwrap();
        fs::create_dir(root.join("src")).unwrap();
        fs::create_dir(root.join("test")).unwrap();
        fs::write(root.join("src/pricing.ts"), SOURCE).unwrap();
        fs::write(root.join("test/pricing.test.ts"), "test('x', () => {});\n").unwrap();
        fs::write(root.join("package.json"), "{}\n").unwrap();
        fs::write(root.join("README.md"), "if (total >= 100) {\n").unwrap();
        fs::write(outside.join("secret.ts"), "export const x = 1;\n").unwrap();
        symlink(outside.join("secret.ts"), root.join("src/link.ts")).unwrap();
        fs::create_dir(outside.join("dir")).unwrap();
        fs::write(outside.join("dir/pricing.ts"), SOURCE).unwrap();
        symlink(outside.join("dir"), root.join("src/linked")).unwrap();
        fs::write(root.join("src/hard.ts"), SOURCE).unwrap();
        fs::hard_link(root.join("src/hard.ts"), outside.join("hard-copy.ts")).unwrap();
        let changed = [
            "src/pricing.ts",
            "src/linked/pricing.ts",
            "src/hard.ts",
            "test/pricing.test.ts",
            "package.json",
            "README.md",
            "src/link.ts",
            "src/missing.ts",
        ]
        .map(String::from)
        .into();
        Self {
            _dirs: (root_dir, outside_dir),
            root,
            outside,
            changed,
        }
    }

    fn file(&self) -> PathBuf {
        self.root.join("src/pricing.ts")
    }

    fn prepare(&self, edit: &PlannedEdit) -> Result<ValidEdit, String> {
        self.prepare_in(edit, None)
    }

    fn prepare_in(
        &self,
        edit: &PlannedEdit,
        ranges: Option<&HashMap<String, Vec<LineRange>>>,
    ) -> Result<ValidEdit, String> {
        prepare_edit(
            edit,
            &EditContext {
                copy_root: &self.root,
                changed_paths: &self.changed,
                changed_ranges: ranges,
            },
        )
    }
}

fn edit() -> PlannedEdit {
    PlannedEdit {
        path: "src/pricing.ts".into(),
        line: 3,
        old_text: "if (total >= 100) {".into(),
        new_text: "if (total > 100) {".into(),
        description: "loosen the threshold".into(),
        test_command_id: Some("unit".into()),
    }
}

fn edit_with(change: impl FnOnce(&mut PlannedEdit)) -> PlannedEdit {
    let mut e = edit();
    change(&mut e);
    e
}

/// A plain error type for driving `with_edit` in these tests.
#[derive(Debug)]
enum TestError {
    Revert(RevertError),
    Run(String),
}

impl From<RevertError> for TestError {
    fn from(e: RevertError) -> Self {
        Self::Revert(e)
    }
}

async fn clean_up() -> Result<(), TestError> {
    Ok(())
}

#[test]
fn builds_the_mutated_file_for_an_edit_at_the_named_place() {
    let f = Fixture::new();
    let prepared = f.prepare(&edit()).unwrap();
    assert_eq!(prepared.original, SOURCE.as_bytes());
    assert_eq!(
        String::from_utf8(prepared.mutated).unwrap(),
        SOURCE.replace("if (total >= 100) {", "if (total > 100) {")
    );
}

#[test]
fn finds_a_short_snippet_when_it_is_unique_near_the_line_even_if_it_recurs_elsewhere() {
    let f = Fixture::new();
    let snippet = edit_with(|e| {
        e.line = 10;
        e.old_text = ">= 50".into();
        e.new_text = "> 50".into();
    });
    assert!(f.prepare(&snippet).is_ok());
}

#[test]
fn refuses_edits_that_dont_hold_up() {
    let f = Fixture::new();
    type Change = fn(&mut PlannedEdit);
    let refusals: [(&str, Change, &str); 14] = [
        ("a path that climbs out", |e| e.path = "../x.ts".into(), ""),
        ("an absolute path", |e| e.path = "/etc/hosts".into(), ""),
        (
            "a file the PR doesn't change",
            |e| e.path = "src/other.ts".into(),
            "not a file this pull request changes",
        ),
        (
            "a test file",
            |e| e.path = "test/pricing.test.ts".into(),
            "test, configuration",
        ),
        (
            "a config file",
            |e| e.path = "package.json".into(),
            "test, configuration",
        ),
        (
            "a doc",
            |e| {
                e.path = "README.md".into();
                e.line = 1;
            },
            "documentation",
        ),
        (
            "a symlinked file",
            |e| {
                e.path = "src/link.ts".into();
                e.old_text = "x = 1".into();
                e.line = 1;
            },
            "goes through a link",
        ),
        (
            "a file under a symlinked folder",
            |e| e.path = "src/linked/pricing.ts".into(),
            "goes through a link",
        ),
        (
            "a file with other hard links",
            |e| e.path = "src/hard.ts".into(),
            "other hard links",
        ),
        (
            "a file that isn't there",
            |e| e.path = "src/missing.ts".into(),
            "does not exist",
        ),
        (
            "text that isn't in the file",
            |e| e.old_text = "total >= 1000".into(),
            "isn't near line 3",
        ),
        (
            "text far from the named line",
            |e| e.line = 9,
            "isn't near line 9",
        ),
        (
            "text that recurs near the line",
            |e| {
                e.line = 2;
                e.old_text = "total".into();
            },
            "occurs",
        ),
        (
            "an edit that changes nothing",
            |e| e.new_text = "if (total >= 100) {".into(),
            "changes nothing",
        ),
    ];
    for (what, change, reason) in refusals {
        let refused = f.prepare(&edit_with(change));
        let Err(why) = refused else {
            panic!("{what} was accepted");
        };
        assert!(why.contains(reason), "{what}: {why}");
    }
}

#[test]
fn refuses_an_edit_outside_the_lines_the_pr_changed() {
    let f = Fixture::new();
    let ranges = HashMap::from([("src/pricing.ts".to_string(), vec![(9, 11)])]);
    let outside = f.prepare_in(&edit(), Some(&ranges)).unwrap_err();
    assert!(outside.contains("outside the lines"), "{outside}");
    let inside = edit_with(|e| {
        e.line = 10;
        e.old_text = ">= 50".into();
        e.new_text = "> 50".into();
    });
    assert!(f.prepare_in(&inside, Some(&ranges)).is_ok());
}

#[test]
fn knows_test_setup_config_docs_and_generated_paths_from_source() {
    for path in [
        "src/a.test.ts",
        "src/__tests__/a.ts",
        "tests/test_a.py",
        "pkg/a_test.go",
        "spec/a_spec.rb",
        "conftest.py",
        "jest.setup.ts",
        "vitest.setup.mjs",
        "src/setupTests.ts",
        "pkg/__init__.py",
        "build.rs",
        "src/types.d.ts",
        "tsconfig.build.json",
        "vite.config.ts",
        ".github/workflows/ci.yml",
        ".eslintrc.cjs",
        "Cargo.toml",
        "docs/guide.md",
        "notes.txt",
        "vendor/lib/a.go",
        "node_modules/x/index.js",
        "api/service.pb.go",
        "proto/a_pb2.py",
        "src/schema.generated.ts",
        "public/app.min.js",
    ] {
        assert!(is_test_or_config_path(path), "{path}");
    }
    for path in [
        "src/pricing.ts",
        "lib/attest.py",
        "pkg/contest.go",
        "src/config.ts",
    ] {
        assert!(!is_test_or_config_path(path), "{path}");
    }
}

#[tokio::test]
async fn has_the_mutant_in_place_while_the_tests_run_and_the_original_bytes_after() {
    let f = Fixture::new();
    let mut prepared = f.prepare(&edit()).unwrap();
    let before = fs::symlink_metadata(f.file()).unwrap().modified().unwrap();
    let file = f.file();
    let during = with_edit(
        &mut prepared,
        async { Ok::<_, TestError>(fs::read_to_string(&file).unwrap()) },
        clean_up(),
    )
    .await
    .unwrap();
    assert!(during.contains("if (total > 100) {"));
    assert_eq!(fs::read_to_string(f.file()).unwrap(), SOURCE);
    // The mtime moves on with every write, so mtime-keyed caches see each change.
    assert!(fs::symlink_metadata(f.file()).unwrap().modified().unwrap() > before);
}

#[tokio::test]
async fn restores_the_original_when_the_run_fails_after_cleaning_up() {
    let f = Fixture::new();
    let mut prepared = f.prepare(&edit()).unwrap();
    let order = std::sync::Mutex::new(Vec::new());
    let result = with_edit(
        &mut prepared,
        async {
            order.lock().unwrap().push("run");
            Err::<(), _>(TestError::Run("runner broke".into()))
        },
        async {
            order.lock().unwrap().push("clean up");
            Ok(())
        },
    )
    .await;
    assert!(matches!(result, Err(TestError::Run(m)) if m == "runner broke"));
    assert_eq!(*order.lock().unwrap(), ["run", "clean up"]);
    assert_eq!(fs::read_to_string(f.file()).unwrap(), SOURCE);
}

#[tokio::test]
async fn refuses_to_start_from_a_file_that_changed_since_it_was_checked() {
    let f = Fixture::new();
    let mut prepared = f.prepare(&edit()).unwrap();
    fs::write(f.file(), format!("{SOURCE}// edited by a test\n")).unwrap();
    let result = with_edit(
        &mut prepared,
        async { Ok::<_, TestError>("ran") },
        clean_up(),
    )
    .await;
    assert!(matches!(result, Err(TestError::Revert(_))));
}

#[tokio::test]
async fn wont_write_through_a_symlink_the_tests_put_in_the_files_place() {
    let f = Fixture::new();
    let mut prepared = f.prepare(&edit()).unwrap();
    let target = f.outside.join("target.ts");
    fs::write(&target, "outside\n").unwrap();
    let file = f.file();
    let result = with_edit(
        &mut prepared,
        async {
            fs::remove_file(&file).unwrap();
            symlink(&target, &file).unwrap();
            Ok::<_, TestError>(())
        },
        clean_up(),
    )
    .await;
    assert!(matches!(result, Err(TestError::Revert(_))));
    assert_eq!(fs::read_to_string(&target).unwrap(), "outside\n");
}

#[tokio::test]
async fn wont_write_through_a_hard_link_the_tests_made_to_the_file() {
    let f = Fixture::new();
    let mut prepared = f.prepare(&edit()).unwrap();
    let grabbed = f.outside.join("grabbed.ts");
    let file = f.file();
    let result = with_edit(
        &mut prepared,
        async {
            fs::hard_link(&file, &grabbed).unwrap();
            Ok::<_, TestError>(())
        },
        clean_up(),
    )
    .await;
    let Err(TestError::Revert(e)) = result else {
        panic!("expected a revert error");
    };
    assert!(e.to_string().contains("hard-linked"));
    // The outside link still holds the mutant; nothing was written through it.
    assert!(
        fs::read_to_string(&grabbed)
            .unwrap()
            .contains("total > 100")
    );
}

#[tokio::test]
async fn wont_write_when_the_tests_swapped_the_files_folder_for_a_link() {
    let f = Fixture::new();
    let mut prepared = f.prepare(&edit()).unwrap();
    let (root, outside) = (f.root.clone(), f.outside.clone());
    let result = with_edit(
        &mut prepared,
        async {
            fs::rename(root.join("src"), root.join("src-moved")).unwrap();
            symlink(outside.join("dir"), root.join("src")).unwrap();
            Ok::<_, TestError>(())
        },
        clean_up(),
    )
    .await;
    assert!(matches!(result, Err(TestError::Revert(_))));
    assert_eq!(
        fs::read_to_string(f.outside.join("dir/pricing.ts")).unwrap(),
        SOURCE
    );
}

fn plan() -> serde_json::Value {
    let mutant = json!({
        "path": "src/pricing.ts",
        "line": 3,
        "oldText": "if (total >= 100) {",
        "newText": "if (total > 100) {",
        "description": "loosen the threshold",
        "testCommandId": "unit",
        "id": "m1",
        "rationale": "boundary",
        "testFiles": ["test/pricing.test.ts"],
        "likelyEquivalent": false,
    });
    json!({
        "testCommands": [{ "id": "unit", "argv": ["bun", "test", "test/pricing.test.ts"], "testFiles": [] }],
        "positiveControls": [{
            "path": "src/pricing.ts",
            "line": 3,
            "oldText": "if (total >= 100) {",
            "newText": "if (false) {",
            "description": "loosen the threshold",
            "testCommandId": "unit",
        }],
        "mutants": [mutant],
        "notes": "",
    })
}

#[test]
fn accepts_a_well_formed_plan() {
    assert_eq!(parse_plan(plan()).unwrap(), plan());
}

#[test]
fn bounds_the_lists_the_edit_sizes_and_the_ids_and_refuses_duplicate_or_reserved_ids() {
    let p = plan();
    let m = p["mutants"][0].clone();
    let c = p["testCommands"][0].clone();
    let pc = p["positiveControls"][0].clone();
    let with = |key: &str, value: serde_json::Value| {
        let mut out = p.clone();
        out[key] = value;
        out
    };
    let mutant = |field: &str, value: serde_json::Value| {
        let mut changed = m.clone();
        changed[field] = value;
        with("mutants", json!([changed]))
    };
    let bad = [
        with("mutants", json!(vec![m.clone(); 41])),
        with("testCommands", json!(vec![c.clone(); 11])),
        with("positiveControls", json!(vec![pc.clone(); 11])),
        with(
            "testCommands",
            json!([{ "id": "unit", "argv": [], "testFiles": [] }]),
        ),
        mutant("oldText", json!("")),
        mutant("oldText", json!("x".repeat(2_001))),
        mutant("id", json!("has space")),
        mutant("line", json!(0)),
        mutant("testFiles", json!(vec!["t"; 21])),
        with("mutants", json!([m.clone(), m.clone()])),
        with("testCommands", json!([c.clone(), c.clone()])),
        mutant("id", json!("control-unit")),
    ];
    for value in bad {
        assert!(parse_plan(value.clone()).is_err(), "{value}");
    }
}
