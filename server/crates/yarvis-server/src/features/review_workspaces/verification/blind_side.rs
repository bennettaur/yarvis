//! Agents that say what a PR's code does without being told what it is for.
//! Each reads a copy of the checkout and patches with no comments, prose or
//! PR text. The server gives every behaviour they list an id.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tempfile::TempDir;

use super::ReportSection;
use super::answer::{Behaviour, MAX_BEHAVIOURS, ReaderAnswer, SeenBehaviour};
use super::citations::Citations;
use super::material::{VerificationInput, build_verification_material};
use super::report::{answer_schema, list};
use crate::features::agent_runs::service::{OutputSpec, PartOwn, RunPart, spotlight};
use crate::features::review_workspaces::agent_context::plural;
use crate::features::review_workspaces::blind_copy::{COPY, blind_sources, copy_files};
use crate::features::review_workspaces::coverage::{Where, unread_items};
use crate::features::review_workspaces::patch_files::{
    GroupItem, PatchIndexEntry, PatchSource, ReadingGroup, WriteOptions, write_patch_files,
};
use yarvis_agent_cli::stream_json::FileRead;

pub const READER: &str = "yarvis-review:behaviour-reader";

/// Most file names one note gives.
const MAX_NAMED: usize = 3;

/// One run's blind copy, patches and readers. The folders go when it is
/// dropped, if [`BlindSide::remove`] hasn't removed them.
pub struct BlindSide {
    dir: Mutex<Option<TempDir>>,
    root: PathBuf,
    /// The blind readers' patches and reading groups.
    pub index: Vec<PatchIndexEntry>,
    pub groups: Vec<ReadingGroup>,
    /// The blind readers' task, before its GROUP line.
    pub task: String,
    not_blanked: Arc<Mutex<BTreeSet<String>>>,
    citations: Citations,
}

impl BlindSide {
    /// Copies `files` of the checkout, which needs no git data of its own.
    pub async fn prepare(
        root: &Path,
        checkout: &Path,
        files: Vec<String>,
        sources: Vec<PatchSource>,
        head_sha: &str,
    ) -> Result<Self, String> {
        let io = |e: std::io::Error| format!("could not write the blind readers' folders: {e}");
        let copied = copy_files(checkout, files, root).await?;
        let dir = copied.path();
        let blind = blind_sources(checkout, sources);
        let context = dir.join("context");
        std::fs::create_dir_all(context.join("groups")).map_err(io)?;
        let index = write_patch_files(&context, blind.sources, WriteOptions::new("diff"))
            .await
            .map_err(|e| e.to_string())?;
        let material = build_verification_material(
            VerificationInput {
                head_sha,
                detail: None,
                tickets: None,
                fallback_title: "",
                index: &index,
                sections: &[ReportSection::Claims],
            },
            &context.to_string_lossy(),
        );
        // Not its `context_file`, which is `pr.md`.
        std::fs::write(context.join("index.md"), &material.index_file).map_err(io)?;
        for (i, group) in material.group_files.iter().enumerate() {
            std::fs::write(context.join(format!("groups/{}.md", i + 1)), group).map_err(io)?;
        }
        Ok(Self {
            citations: Citations::new(&dir.join(COPY), &context, &index),
            root: dir.to_path_buf(),
            dir: Mutex::new(Some(copied)),
            index,
            groups: material.groups,
            task: material.task,
            not_blanked: blind.not_blanked,
        })
    }

    /// Removes the folders and waits for it: a stopped replay exits right after
    /// its runs end, which would cut short a removal in the background.
    pub async fn remove(&self) {
        let dir = self.dir.lock().expect("blind side folder lock").take();
        // They can hold a copy of a large repo, so this stays off the async workers.
        let _ = tokio::task::spawn_blocking(move || drop(dir)).await;
    }

    /// A folder beside the readers' own, which they can't read.
    pub fn folder_outside_readers(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }

    pub fn checkout(&self) -> String {
        self.root.join(COPY).to_string_lossy().into_owned()
    }

    pub fn context(&self) -> String {
        self.root.join("context").to_string_lossy().into_owned()
    }

    /// Where a blind reader runs, which is all it can read.
    pub fn reader_place(&self) -> PartOwn {
        PartOwn {
            cwd: self.checkout(),
            add_dirs: vec![self.context()],
            answer: OutputSpec::parsed_as::<ReaderAnswer>(answer_schema::<ReaderAnswer>()),
        }
    }

    /// One reader per reading group.
    pub fn readers(&self) -> impl Iterator<Item = RunPart> {
        let total = self.groups.len();
        (1..=total).map(move |i| RunPart {
            description: format!("what the code does, group {i} of {total}"),
            agent: READER.into(),
            prompt: format!("{}\nGROUP={i}", self.task),
            fallback: Some(json!({ "behaviours": [] })),
            own: Some(self.reader_place()),
        })
    }

    /// The behaviours in the readers' `answers`.
    pub fn seen(&self, answers: &[Value]) -> Seen {
        let mut behaviours: Vec<SeenBehaviour> = Vec::new();
        let mut unplaced = Vec::new();
        let mut left_out = 0;
        for answer in answers {
            let given = list(answer, "behaviours");
            left_out += given.len().saturating_sub(MAX_BEHAVIOURS);
            for item in given.iter().take(MAX_BEHAVIOURS) {
                let Ok(given) = serde_json::from_value::<Behaviour>(item.clone()) else {
                    continue;
                };
                let Some(path) = self.citations.file(item) else {
                    unplaced.push(given.behaviour);
                    continue;
                };
                let seen = SeenBehaviour {
                    behaviour: given.behaviour,
                    path,
                    line: self.citations.found(item).map(|place| place.line),
                    minor: given.minor,
                };
                // A follow-up pass can say again what the first one said.
                if !behaviours.contains(&seen) {
                    behaviours.push(seen);
                }
            }
        }
        Seen {
            behaviours: behaviours
                .into_iter()
                .zip(1..)
                .map(|(behaviour, i)| (format!("B{i}"), behaviour))
                .collect(),
            left_out,
            unplaced,
        }
    }

    /// What the blind readers couldn't read blind, or never read.
    pub fn blind_notes(&self, reads: &[FileRead]) -> Vec<String> {
        let (checkout, context) = (self.checkout(), self.context());
        let at = Where {
            cwd: &checkout,
            context_dir: &context,
        };
        let given: Vec<GroupItem> = self.groups.iter().flat_map(|g| g.items.clone()).collect();
        let unread: BTreeSet<String> = unread_items(&given, &self.index, reads, at)
            .into_iter()
            .map(|item| item.path)
            .collect();
        let not_blanked = self.not_blanked.lock().expect("not blanked lock").clone();
        [
            (
                "Comments couldn't be removed for the blind reader from",
                not_blanked.into_iter().collect(),
            ),
            (
                "The blind reader didn't finish reading",
                unread.into_iter().collect::<Vec<_>>(),
            ),
        ]
        .into_iter()
        .filter(|(_, paths)| !paths.is_empty())
        .map(|(what, paths)| format!("{what} {}.", named(&paths)))
        .collect()
    }
}

/// What the readers found.
pub struct Seen {
    /// Each behaviour under its id.
    pub behaviours: Vec<(String, SeenBehaviour)>,
    /// Behaviours past the most one answer may list.
    left_out: usize,
    /// Behaviours in a file nobody has.
    pub unplaced: Vec<String>,
}

impl Seen {
    pub fn fenced(&self) -> String {
        let behaviours = self.behaviours.iter().map(
            |(id, b)| json!({ "id": id, "behaviour": b.behaviour, "path": b.path, "line": b.line }),
        );
        fenced("behaviours", behaviours)
    }

    /// What isn't in the list, for whoever reads it.
    pub fn notes(&self) -> Vec<String> {
        let mut notes = Vec::new();
        if self.left_out > 0 {
            notes.push(format!(
                "The blind reader listed {} more than there is room for.",
                plural(self.left_out, "behaviour")
            ));
        }
        if !self.unplaced.is_empty() {
            notes.push(format!(
                "The blind reader listed {} in files that aren't there.",
                plural(self.unplaced.len(), "behaviour")
            ));
        }
        notes
    }
}

/// One JSON object a line, so an item's text can't pass for another item.
/// Fenced, since the words come from what the PR's author wrote.
pub fn fenced(what: &str, items: impl Iterator<Item = Value>) -> String {
    let lines: Vec<String> = items.map(|item| item.to_string()).collect();
    spotlight(what, &lines.join("\n"))
}

/// The first few of `paths`, and how many more there are.
fn named(paths: &[String]) -> String {
    let shown = paths[..paths.len().min(MAX_NAMED)].join(", ");
    match paths.len().saturating_sub(MAX_NAMED) {
        0 => shown,
        more => format!("{shown} and {more} more"),
    }
}

impl Drop for BlindSide {
    /// Off the async workers, as in [`BlindSide::remove`].
    fn drop(&mut self) {
        let dir = self.dir.lock().expect("blind side folder lock").take();
        if let Some(dir) = dir
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            runtime.spawn_blocking(move || drop(dir));
        }
    }
}

#[cfg(test)]
#[path = "blind_side_tests.rs"]
mod tests;
