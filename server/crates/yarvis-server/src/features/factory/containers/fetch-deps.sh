# Fetches a repo layer's dependencies into the builder's caches. Each list
# holds one folder per line, relative to /seed, written by Yarvis from the
# repo's tree. Package scripts don't run here: a repo that needs them says
# so in its container setup script.
set -euo pipefail
while IFS= read -r dir; do
    (cd "/seed/$dir" && cargo fetch --locked)
done < /opt/yarvis/layer/cargo-dirs
while IFS= read -r dir; do
    (cd "/seed/$dir" && bun install --frozen-lockfile --ignore-scripts)
done < /opt/yarvis/layer/bun-dirs
