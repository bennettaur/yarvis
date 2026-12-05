//! What the layer stacked on a pull request changes in it. A layer above
//! targets this PR's head branch, so while it is built on this PR's current
//! head its diff is against this PR's code: the base side of its hunks names
//! this PR's head lines. A finding on one of those lines may already be fixed
//! upstack, which the reviewer wants to know before asking the author for it
//! again. Ported from `sidecar/src/pr/upstack.ts`.

use std::sync::LazyLock;

use regex::Regex;
use serde::Serialize;
use yarvis_llm::error::redact_secrets;

use super::source::{PrCodeSource, PrSourceError, Upstack};
use super::types::PrFile;

/// Lines on this PR's head that a layer above changes, both ends included.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct LineRange {
    pub start: i64,
    pub end: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UpstackFile {
    /// This PR's path for it, before any rename the layer makes.
    pub path: String,
    /// `None` when the layer deletes the file or its patch can't be read, so
    /// any line may have changed.
    pub ranges: Option<Vec<LineRange>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UpstackLayerChanges {
    pub number: i64,
    pub url: String,
    pub stale: bool,
    pub files: Vec<UpstackFile>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpstackChanges {
    /// This PR's head as the provider has it now, which the layers' line
    /// numbers are against.
    pub head_sha: Option<String>,
    /// The layers directly above, each with what it changes here.
    pub layers: Vec<UpstackLayerChanges>,
    /// Why the layers couldn't be read, or that the provider has no stacks.
    pub note: Option<String>,
}

static HUNK_HEAD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^@@ -(\d+)(?:,(\d+))? \+\d+(?:,\d+)? @@").unwrap());

/// The base-side ranges of a patch's hunks. A hunk that only adds lines
/// (`-a,0`) sits after line `a`, so it counts as touching that line; one that
/// adds a whole new file (`-0,0`) touches none.
pub fn base_ranges(patch: &str) -> Vec<LineRange> {
    HUNK_HEAD
        .captures_iter(patch)
        .filter_map(|m| {
            let start: i64 = m[1].parse().ok()?;
            if start == 0 {
                return None;
            }
            let count: i64 = m.get(2).map_or(Some(1), |c| c.as_str().parse().ok())?;
            Some(LineRange {
                start,
                end: start.max(start + count - 1),
            })
        })
        .collect()
}

fn ranges_of(file: &PrFile) -> Option<Vec<LineRange>> {
    if file.status == "removed" {
        return None;
    }
    if let Some(patch) = &file.patch {
        return Some(base_ranges(patch));
    }
    // GitHub leaves out the patch of a pure rename, which changes no lines.
    (file.status == "renamed" && file.additions == 0 && file.deletions == 0).then(Vec::new)
}

/// The layers stacked directly on the PR `source` reads, and what each changes in it.
pub async fn upstack_changes(source: &dyn PrCodeSource) -> UpstackChanges {
    changes_from(source.upstack_layers().await)
}

/// [`upstack_changes`], given what the provider answered.
pub fn changes_from(read: Result<Option<Upstack>, PrSourceError>) -> UpstackChanges {
    let none = |note: &str| UpstackChanges {
        head_sha: None,
        layers: Vec::new(),
        note: Some(note.into()),
    };
    let upstack = match read {
        Ok(Some(upstack)) => upstack,
        Ok(None) => return none("This provider has no stacked PRs."),
        Err(e) => {
            tracing::error!(
                "[pr] could not read the layers above: {}",
                redact_secrets(&e.to_string())
            );
            return none("The layers above couldn't be read.");
        }
    };
    UpstackChanges {
        head_sha: Some(upstack.head_sha),
        layers: upstack
            .layers
            .into_iter()
            .map(|layer| UpstackLayerChanges {
                number: layer.number,
                url: layer.url,
                stale: layer.stale,
                files: layer
                    .files
                    .iter()
                    .map(|f| UpstackFile {
                        path: f.previous_filename.clone().unwrap_or(f.filename.clone()),
                        ranges: ranges_of(f),
                    })
                    .collect(),
            })
            .collect(),
        note: None,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::super::source::UpstackLayer;
    use super::*;

    fn file(filename: &str) -> PrFile {
        PrFile {
            filename: filename.into(),
            previous_filename: None,
            status: "modified".into(),
            additions: 1,
            deletions: 1,
            patch: Some("@@ -1 +1 @@\n-a\n+b".into()),
        }
    }

    fn range(start: i64, end: i64) -> LineRange {
        LineRange { start, end }
    }

    // describe("baseRanges")

    #[test]
    fn reads_each_hunks_base_side_an_insertion_as_the_line_it_follows() {
        assert_eq!(
            base_ranges("@@ -10,3 +10,4 @@ fn\n x\n@@ -40 +41 @@\n-y\n@@ -50,0 +52,2 @@\n+z"),
            [range(10, 12), range(40, 40), range(50, 50)]
        );
    }

    #[test]
    fn gives_a_new_file_no_lines_of_this_prs() {
        assert_eq!(base_ranges("@@ -0,0 +1,3 @@\n+a\n+b\n+c"), []);
    }

    // describe("upstackChanges")

    #[test]
    fn lists_each_layers_files_by_this_prs_path_with_the_head_the_layers_are_against() {
        let removed = PrFile {
            status: "removed".into(),
            patch: None,
            ..file("src/b.ts")
        };
        let big = PrFile {
            patch: None,
            ..file("src/big.ts")
        };
        let renamed = PrFile {
            previous_filename: Some("src/old.ts".into()),
            status: "renamed".into(),
            ..file("src/new.ts")
        };
        let moved = PrFile {
            previous_filename: Some("src/was.ts".into()),
            status: "renamed".into(),
            additions: 0,
            deletions: 0,
            patch: None,
            ..file("src/moved.ts")
        };
        let changes = changes_from(Ok(Some(Upstack {
            head_sha: "h".into(),
            layers: vec![UpstackLayer {
                number: 8,
                url: "u".into(),
                incomplete: false,
                stale: true,
                files: vec![file("src/a.ts"), removed, big, renamed, moved],
            }],
        })));
        assert_eq!(
            serde_json::to_value(&changes).unwrap(),
            json!({
                "headSha": "h",
                "layers": [{
                    "number": 8,
                    "url": "u",
                    "stale": true,
                    "files": [
                        { "path": "src/a.ts", "ranges": [{ "start": 1, "end": 1 }] },
                        // Deleted, or a patch too big to send: any line may have changed.
                        { "path": "src/b.ts", "ranges": null },
                        { "path": "src/big.ts", "ranges": null },
                        { "path": "src/old.ts", "ranges": [{ "start": 1, "end": 1 }] },
                        // A pure rename changes no lines.
                        { "path": "src/was.ts", "ranges": [] },
                    ],
                }],
                "note": null,
            })
        );
    }

    #[test]
    fn says_when_the_provider_has_no_stacks_or_the_layers_cant_be_read() {
        assert_eq!(
            serde_json::to_value(changes_from(Ok(None))).unwrap(),
            json!({ "headSha": null, "layers": [], "note": "This provider has no stacked PRs." })
        );
        let failed = changes_from(Err(PrSourceError::Failed(
            "GraphQL said no about branch evil/name".into(),
        )));
        assert_eq!(
            serde_json::to_value(failed).unwrap(),
            json!({ "headSha": null, "layers": [], "note": "The layers above couldn't be read." })
        );
    }
}
