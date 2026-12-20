//! What goes into the factory's container images and how each is tagged.
//! A tag is a hash of the inputs Yarvis controls, so an image whose inputs
//! changed gets a new tag. It names the inputs, not the exact bytes: what a
//! build downloads (Debian packages, crates) can differ between two builds
//! of one tag.

use sha2::{Digest, Sha256};
use uuid::Uuid;
use yarvis_bridge::image::{BASE_MOUNT, BUILDER_ID};

/// The base image, embedded in the server binary.
pub const BASE_CONTAINERFILE: &str = include_str!("base.Containerfile");
/// Run in a repo layer after the user's setup script.
pub const FETCH_DEPS_SCRIPT: &str = include_str!("fetch-deps.sh");

/// The bridge's container side, built inside the base image from these
/// sources, so the binary always matches the server that talks to it. The
/// lockfile is the workspace's, cut down to the bridge's own dependencies,
/// since `--locked` refuses a lockfile with packages the build doesn't use.
pub const BRIDGE_SOURCES: [(&str, &str); 9] = [
    (
        "Cargo.toml",
        include_str!("../../../../../yarvis-bridge/Cargo.toml"),
    ),
    (
        "Cargo.lock",
        include_str!("../../../../../yarvis-bridge/Cargo.image.lock"),
    ),
    (
        "src/lib.rs",
        include_str!("../../../../../yarvis-bridge/src/lib.rs"),
    ),
    (
        "src/main.rs",
        include_str!("../../../../../yarvis-bridge/src/main.rs"),
    ),
    (
        "src/image.rs",
        include_str!("../../../../../yarvis-bridge/src/image.rs"),
    ),
    (
        "src/frame.rs",
        include_str!("../../../../../yarvis-bridge/src/frame.rs"),
    ),
    (
        "src/mux.rs",
        include_str!("../../../../../yarvis-bridge/src/mux.rs"),
    ),
    (
        "src/container.rs",
        include_str!("../../../../../yarvis-bridge/src/container.rs"),
    ),
    (
        "src/gh.rs",
        include_str!("../../../../../yarvis-bridge/src/gh.rs"),
    ),
];

/// The bridge's manifest as the image builds it: a workspace of its own, so
/// cargo doesn't look for the server's.
pub fn bridge_file(path: &str, text: &str) -> String {
    if path == "Cargo.toml" {
        format!("{text}\n[workspace]\n")
    } else {
        text.to_string()
    }
}

/// Files whose contents decide what a repo layer fetches, or what runs
/// while it does: a `.cargo` config can name a credential provider, a
/// toolchain file a path, and `bunfig.toml` or `.npmrc` a registry. A layer
/// is out of date when any of them changes at the base commit, but not for a
/// change to the rest of the source.
const LAYER_INPUTS: [&str; 9] = [
    "Cargo.lock",
    "Cargo.toml",
    "bun.lock",
    "bun.lockb",
    "package.json",
    "rust-toolchain",
    "rust-toolchain.toml",
    "bunfig.toml",
    ".npmrc",
];

/// Cargo's config files, matched with their folder.
const CARGO_CONFIGS: [&str; 2] = [".cargo/config.toml", ".cargo/config"];

fn is_layer_input(path: &str, name: &str) -> bool {
    LAYER_INPUTS.contains(&name)
        || CARGO_CONFIGS
            .iter()
            .any(|config| path == *config || path.ends_with(&format!("/{config}")))
}

/// A folder the fetch script may `cd` into below the repo root: no `.` or
/// `..` segment and no segment read as an option.
fn is_plain_dir(dir: &str) -> bool {
    dir.is_empty()
        || dir
            .split('/')
            .all(|segment| !matches!(segment, "" | "." | "..") && !segment.starts_with('-'))
}

fn short_hash(parts: &[&str]) -> String {
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update(part.as_bytes());
        // A separator no part contains, so ("ab", "c") and ("a", "bc") differ.
        hasher.update([0u8]);
    }
    let digest = hasher.finalize();
    digest[..8].iter().map(|b| format!("{b:02x}")).collect()
}

pub fn base_tag(claude_version: &str) -> String {
    tag_with_bridge(claude_version, &BRIDGE_SOURCES)
}

fn tag_with_bridge(claude_version: &str, sources: &[(&str, &str)]) -> String {
    let mut parts = vec![BASE_CONTAINERFILE, claude_version];
    for (path, text) in sources {
        parts.push(path);
        parts.push(text);
    }
    format!("yarvis-factory-base:{}", short_hash(&parts))
}

/// What a repo layer is built from at one commit of the repo, read from
/// `git ls-tree -r -z`.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct LayerInputs {
    /// Each input file and its blob id, sorted by path.
    pub files: Vec<(String, String)>,
    /// Folders holding a Cargo.lock, empty for the root.
    pub cargo_dirs: Vec<String>,
    /// Folders holding a bun.lock or bun.lockb.
    pub bun_dirs: Vec<String>,
}

/// Picks the layer's inputs out of a tree listing. Links and submodules are
/// left out, as the export leaves them out, and so is any path with a
/// control character, since the folder lists are read a line at a time.
pub fn layer_inputs(listing: &str) -> LayerInputs {
    let mut inputs = LayerInputs::default();
    for entry in listing.split('\0').filter(|e| !e.is_empty()) {
        let Some((meta, path)) = entry.split_once('\t') else {
            continue;
        };
        let mut fields = meta.split_whitespace();
        let (Some(mode), Some(_kind), Some(blob)) = (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        if !matches!(mode, "100644" | "100755") || path.chars().any(char::is_control) {
            continue;
        }
        let (dir, name) = path.rsplit_once('/').unwrap_or(("", path));
        if !is_layer_input(path, name) || !is_plain_dir(dir) {
            continue;
        }
        inputs.files.push((path.to_string(), blob.to_string()));
        match name {
            "Cargo.lock" => inputs.cargo_dirs.push(dir.to_string()),
            "bun.lock" | "bun.lockb" => inputs.bun_dirs.push(dir.to_string()),
            _ => {}
        }
    }
    inputs.files.sort();
    inputs.cargo_dirs.sort();
    inputs.bun_dirs.sort();
    inputs.bun_dirs.dedup();
    inputs
}

/// The layer's Containerfile. The setup script runs as root, so it can
/// install system packages; dependencies are fetched as the builder, into
/// the caches its builds read. The repo and Yarvis's layer files are bind
/// mounts for those two steps only, so neither the source nor the setup
/// script stays in the image: only what the script installed and the caches.
/// `PATH` for the repo's setup script, so it finds the toolchains (cargo,
/// bun, uv). The builder's folders hold only the base image's own copies
/// while the layer builds, so root can trust them then. Keep them in step
/// with [`super::builder::BUILDER_PATH`].
const SETUP_PATH: &str = "/home/builder/.cargo/bin:/home/builder/.bun/bin:/home/builder/.local/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

pub fn layer_containerfile(base_tag: &str, repo_id: Uuid, has_setup: bool) -> String {
    let layer = "--mount=type=bind,source=layer,target=/opt/yarvis/layer";
    // Writable so the script may work in its checkout; what it writes there
    // is thrown away with the mount.
    let setup = if has_setup {
        format!(
            "RUN --mount=type=bind,source=repo,target=/mnt/seed,rw {layer} \\\n    \
             cd /mnt/seed && PATH={SETUP_PATH} bash -euo pipefail /opt/yarvis/layer/setup.sh\n"
        )
    } else {
        String::new()
    };
    // The setup runs as root, so the base image's static bridge, mounted over
    // whatever the setup left, checks the layer after it (no shell, so a
    // replaced one can't skip it), and the bridge is put back from the base.
    let seal = format!(
        "RUN --mount=type=bind,from=base,source=/opt/yarvis,target={BASE_MOUNT} \\\n    \
         [\"{BASE_MOUNT}/bridge\", \"seal-layer\", \"{BASE_MOUNT}/users\"]\n"
    );
    format!(
        "FROM {base_tag} AS base\n\
         FROM base\n\
         LABEL yarvis.factory=\"1\" yarvis.image=\"repo\" yarvis.repo=\"{repo_id}\"\n\
         USER root\n\
         {setup}\
         {seal}\
         COPY --from=base --chown=root:root --chmod=755 /opt/yarvis /opt/yarvis\n\
         USER {BUILDER_ID}\n\
         RUN --mount=type=bind,source=repo,target=/mnt/seed {layer} \\\n    \
         bash /opt/yarvis/layer/fetch-deps.sh\n\
         WORKDIR /work\n"
    )
}

pub fn repo_tag(repo_id: Uuid, base_tag: &str, setup: &str, inputs: &LayerInputs) -> String {
    let files: String = inputs
        .files
        .iter()
        .map(|(path, blob)| format!("{path}\t{blob}\n"))
        .collect();
    let template = layer_containerfile(base_tag, repo_id, !setup.is_empty());
    format!(
        "yarvis-factory-repo-{}:{}",
        repo_id.simple(),
        short_hash(&[&template, FETCH_DEPS_SCRIPT, setup, &files])
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const LISTING: &str = "100644 blob aaa\tCargo.lock\0\
        100644 blob bbb\tserver/Cargo.lock\0\
        100644 blob ccc\tserver/crates/x/Cargo.toml\0\
        100644 blob ddd\tbun.lock\0\
        100644 blob eee\tpackage.json\0\
        100644 blob fff\tsrc/main.rs\0\
        120000 blob 111\tlinked/Cargo.lock\0\
        160000 commit 222\tvendor/bun.lock\0\
        100644 blob 333\tbad\nname/Cargo.lock\0\
        100644 blob 444\t.cargo/config.toml\0\
        100644 blob 555\ttools/.npmrc\0\
        100644 blob 666\t-opt/Cargo.lock\0\
        100644 blob 777\tsrc/config\0";

    #[test]
    fn only_lockfiles_and_manifests_go_into_the_tag() {
        let inputs = layer_inputs(LISTING);
        let paths: Vec<&str> = inputs.files.iter().map(|(p, _)| p.as_str()).collect();
        assert_eq!(
            paths,
            [
                ".cargo/config.toml",
                "Cargo.lock",
                "bun.lock",
                "package.json",
                "server/Cargo.lock",
                "server/crates/x/Cargo.toml",
                "tools/.npmrc"
            ]
        );
        assert_eq!(inputs.cargo_dirs, ["", "server"]);
        assert_eq!(inputs.bun_dirs, [""]);
    }

    #[test]
    fn a_layer_tag_moves_with_its_inputs_and_nothing_else() {
        let repo = Uuid::nil();
        let inputs = layer_inputs(LISTING);
        let tag = repo_tag(repo, "base:1", "apt-get install -y jq", &inputs);
        assert!(tag.starts_with("yarvis-factory-repo-00000000000000000000000000000000:"));
        assert_eq!(
            tag,
            repo_tag(repo, "base:1", "apt-get install -y jq", &inputs)
        );
        // A source change leaves the tag alone.
        let source_only = LISTING.replace("fff\tsrc/main.rs", "999\tsrc/main.rs");
        assert_eq!(
            tag,
            repo_tag(
                repo,
                "base:1",
                "apt-get install -y jq",
                &layer_inputs(&source_only)
            )
        );
        // A lockfile, the script or the base moves it.
        let lock = LISTING.replace("aaa\tCargo.lock", "abc\tCargo.lock");
        assert_ne!(
            tag,
            repo_tag(
                repo,
                "base:1",
                "apt-get install -y jq",
                &layer_inputs(&lock)
            )
        );
        assert_ne!(tag, repo_tag(repo, "base:1", "", &inputs));
        assert_ne!(
            tag,
            repo_tag(repo, "base:2", "apt-get install -y jq", &inputs)
        );
    }

    #[test]
    fn the_base_tag_follows_the_claude_version() {
        assert_ne!(base_tag("2.1.3"), base_tag("2.1.4"));
        assert!(base_tag("2.1.3").starts_with("yarvis-factory-base:"));
    }

    /// Each package's (name, version) and what it depends on, by name and
    /// version as the lockfile writes them.
    fn lock_packages(text: &str) -> Vec<(String, String, Vec<String>)> {
        let lock: toml::Value = toml::from_str(text).unwrap();
        lock["package"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| {
                let deps = p
                    .get("dependencies")
                    .and_then(|d| d.as_array())
                    .map(|d| d.iter().map(|v| v.as_str().unwrap().to_string()).collect())
                    .unwrap_or_default();
                (
                    p["name"].as_str().unwrap().to_string(),
                    p["version"].as_str().unwrap().to_string(),
                    deps,
                )
            })
            .collect()
    }

    /// The image builds the bridge without its `host` feature, which no
    /// workspace build does, so a container-side file left off the list
    /// would only fail at `container build`.
    #[test]
    fn the_image_gets_every_container_side_source_file() {
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../yarvis-bridge/src");
        let mut on_disk: Vec<String> = std::fs::read_dir(&src)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .filter(|name| name.ends_with(".rs"))
            .map(|name| format!("src/{name}"))
            .collect();
        on_disk.sort();
        let mut embedded: Vec<String> = BRIDGE_SOURCES
            .iter()
            .map(|(path, _)| path.to_string())
            .filter(|path| path.starts_with("src/"))
            .collect();
        embedded.sort();
        assert_eq!(embedded, on_disk);
        // Everything else lives under `host/`, behind the feature.
        let lib = BRIDGE_SOURCES[2].1;
        for line in lib.lines().filter(|l| l.starts_with("pub mod ")) {
            let name = line.trim_start_matches("pub mod ").trim_end_matches(';');
            if name == "host" {
                continue;
            }
            assert!(on_disk.contains(&format!("src/{name}.rs")), "{name}");
        }
        assert!(lib.contains("#[cfg(feature = \"host\")]\npub mod host;"));
    }

    #[test]
    fn the_base_tag_follows_the_bridge_sources() {
        let mut changed = BRIDGE_SOURCES;
        changed[3].1 = "fn main() {}";
        assert_eq!(base_tag("2.1.3"), tag_with_bridge("2.1.3", &BRIDGE_SOURCES));
        assert_ne!(base_tag("2.1.3"), tag_with_bridge("2.1.3", &changed));
    }

    #[test]
    fn the_bridge_image_lock_is_the_workspace_lock_cut_to_the_bridge() {
        let workspace = lock_packages(include_str!("../../../../../../Cargo.lock"));
        let image = lock_packages(BRIDGE_SOURCES[1].1);
        let fix = "server/crates/yarvis-bridge/Cargo.image.lock is out of date: copy the \
             crate to a folder of its own with the workspace Cargo.lock, add `[workspace]` \
             to its Cargo.toml, run `cargo build --offline` there and copy its Cargo.lock back";
        // Its packages are the workspace's, at the workspace's versions. The
        // workspace lists more dependencies under each one, since it locks
        // the features every crate turns on, so the sets themselves differ.
        for (name, version, _) in &image {
            assert!(
                workspace.iter().any(|(n, v, _)| n == name && v == version),
                "{name} {version} isn't in the workspace lock. {fix}"
            );
        }
        let bridge = |lock: &[(String, String, Vec<String>)]| {
            lock.iter()
                .find(|(n, _, _)| n == "yarvis-bridge")
                .map(|(_, _, deps)| deps.clone())
                .unwrap()
        };
        assert_eq!(bridge(&image), bridge(&workspace), "{fix}");
    }

    #[test]
    fn a_folder_the_fetch_could_misread_is_refused() {
        assert!(is_plain_dir(""));
        assert!(is_plain_dir("server/crates"));
        assert!(is_plain_dir(".cargo"));
        for bad in [".", "..", "a/../b", "a/./b", "-x", "a/-x", "a//b"] {
            assert!(!is_plain_dir(bad), "{bad}");
        }
    }

    #[test]
    fn neither_the_source_nor_the_script_is_copied_into_the_image() {
        let file = layer_containerfile("b", Uuid::nil(), true);
        // The one copy is the bridge, from the base image.
        let copies: Vec<&str> = file.lines().filter(|l| l.starts_with("COPY")).collect();
        assert_eq!(
            copies,
            ["COPY --from=base --chown=root:root --chmod=755 /opt/yarvis /opt/yarvis"]
        );
        assert!(file.contains("--mount=type=bind,source=repo,target=/mnt/seed "));
        assert!(file.contains("--mount=type=bind,source=layer,target=/opt/yarvis/layer"));
        // The image's PATH holds only the system folders.
        assert!(file.contains(&format!("PATH={SETUP_PATH} bash -euo pipefail")));
    }

    #[test]
    fn the_base_image_pins_the_ids_yarvis_starts_by() {
        use yarvis_bridge::image::BRIDGE_ID;
        let base = BASE_CONTAINERFILE;
        for (id, name) in [(BUILDER_ID, "builder"), (BRIDGE_ID, "yarvis-bridge")] {
            let (uid, gid) = id.split_once(':').unwrap();
            assert!(base.contains(&format!("--gid {gid} {name}")), "{name}");
            assert!(
                base.contains(&format!("--uid {uid} --gid {gid} ")),
                "{name}"
            );
        }
    }

    #[test]
    fn the_bridge_is_put_back_after_the_root_setup() {
        for has_setup in [true, false] {
            let file = layer_containerfile("b", Uuid::nil(), has_setup);
            let at = |needle: &str| {
                file.find(needle)
                    .unwrap_or_else(|| panic!("{needle}: {file}"))
            };
            assert!(file.starts_with("FROM b AS base\nFROM base\n"), "{file}");
            let restored = at("COPY --from=base");
            let seal =
                at("[\"/mnt/yarvis-base/bridge\", \"seal-layer\", \"/mnt/yarvis-base/users\"]");
            assert!(at("from=base,source=/opt/yarvis,target=/mnt/yarvis-base") < seal);
            assert!(seal < restored);
            assert!(restored < at("USER 1000:1000"));
            if has_setup {
                assert!(at("setup.sh") < restored);
            }
            // Nothing runs as root after it.
            assert!(!file[restored..].contains("USER root"));
        }
    }

    #[test]
    fn the_setup_step_runs_only_when_there_is_a_script() {
        assert!(layer_containerfile("b", Uuid::nil(), true).contains("setup.sh"));
        assert!(!layer_containerfile("b", Uuid::nil(), false).contains("setup.sh"));
    }
}
