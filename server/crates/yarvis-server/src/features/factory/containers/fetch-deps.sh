# Fetches a repo layer's dependencies into the builder's caches. The repo
# is bind-mounted read-only at /mnt/seed and copied to a scratch folder
# removed before the step ends, so no source stays in the image. Each list
# holds one folder per line, relative to the repo root (empty for the root
# itself), written by Yarvis from the repo's tree. Package install scripts
# don't run here, but the default branch's own config still does: a
# .cargo/config credential provider, a rust-toolchain path, bunfig.toml or
# .npmrc. That is the user's trunk, which the build trusts.
set -euo pipefail
# The image's PATH is the system's alone; the toolchains are the builder's.
# Keep in step with BUILDER_PATH in builder.rs.
export PATH="/home/builder/.cargo/bin:/home/builder/.bun/bin:/home/builder/.local/bin:$PATH"
seed=$(mktemp -d)
trap 'rm -rf "$seed"' EXIT
cp -R /mnt/seed/. "$seed"
while IFS= read -r dir; do
    (cd "$seed/$dir" && cargo fetch --locked)
done < /opt/yarvis/layer/cargo-dirs
while IFS= read -r dir; do
    (cd "$seed/$dir" && bun install --frozen-lockfile --ignore-scripts)
done < /opt/yarvis/layer/bun-dirs
