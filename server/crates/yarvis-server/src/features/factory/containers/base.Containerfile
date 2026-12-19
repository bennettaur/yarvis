# The base image every container builder runs from. Yarvis builds it with
# `container build` and tags it by a hash of this file and its build
# arguments, so any change here builds a new image. Versions are pinned;
# Debian's packages still come from its mirrors at build time.
ARG RUSTUP_VERSION=1.29.3
ARG RUSTUP_INIT_SHA256=9f608c142e0e38a78957d0661ba1dfaf0b6fb37184cfaa4b9a0aa57af6184282

# The Yarvis bridge (server/crates/yarvis-bridge), built from the sources
# Yarvis puts in the build folder, with the toolchain pinned and the
# lockfile enforced. Both stages start from debian:bookworm-slim, the
# multi-arch index as of 2026-11-24.
FROM docker.io/library/debian:bookworm-slim@sha256:e67eeead736ff7bbe258ef088bff683635c561b1fcfefad0806c1df4ab49ce0e AS bridge
ARG RUSTUP_VERSION
ARG RUSTUP_INIT_SHA256
ARG BRIDGE_RUST_VERSION=1.96.1
ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl gcc libc6-dev \
    && rm -rf /var/lib/apt/lists/*
RUN curl --proto '=https' --tlsv1.2 -sSfo /tmp/rustup-init \
        "https://static.rust-lang.org/rustup/archive/${RUSTUP_VERSION}/aarch64-unknown-linux-gnu/rustup-init" \
    && echo "${RUSTUP_INIT_SHA256}  /tmp/rustup-init" | sha256sum -c - \
    && chmod +x /tmp/rustup-init \
    && /tmp/rustup-init -y --profile minimal --default-toolchain "${BRIDGE_RUST_VERSION}"
COPY bridge /src/bridge
# Static, so a repo layer's root setup can't change what it loads (the
# loader, ld.so.preload, libc), and it can check that layer.
RUN cd /src/bridge \
    && RUSTFLAGS='-C target-feature=+crt-static' /root/.cargo/bin/cargo build --release --locked \
        --target aarch64-unknown-linux-gnu --bin yarvis-bridge \
    && cp target/aarch64-unknown-linux-gnu/release/yarvis-bridge /yarvis-bridge

FROM docker.io/library/debian:bookworm-slim@sha256:e67eeead736ff7bbe258ef088bff683635c561b1fcfefad0806c1df4ab49ce0e

ARG CLAUDE_CODE_VERSION
ARG RUSTUP_VERSION
ARG RUSTUP_INIT_SHA256
ARG BUN_VERSION=1.4.5
ARG UV_VERSION=0.13.15
LABEL yarvis.factory="1" yarvis.image="base"

ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        build-essential ca-certificates curl git pkg-config libssl-dev \
        nodejs npm python3 python3-venv ripgrep unzip xz-utils \
    && rm -rf /var/lib/apt/lists/*

# Claude Code at the host's version, so the builder in the container
# behaves like the one on the Mac.
RUN npm install -g "@anthropic-ai/claude-code@${CLAUDE_CODE_VERSION}" \
    && npm cache clean --force

# The container end of the bridge, and the gh shim that reads GitHub
# through Yarvis.
COPY --from=bridge /yarvis-bridge /opt/yarvis/bridge
RUN ln -s /opt/yarvis/bridge /usr/local/bin/gh

# Both ids are pinned: Yarvis starts the builder and the bridge by number
# (yarvis_bridge::image::BUILDER_ID and BRIDGE_ID), not by name.
RUN groupadd --gid 1000 builder \
    && useradd --uid 1000 --gid 1000 --create-home --shell /bin/bash builder
# The bridge runs as its own user, so the builder can't reach into it
# (its pipe to the host through /proc, or a signal).
RUN groupadd --system --gid 999 yarvis-bridge \
    && useradd --system --uid 999 --gid 999 --no-create-home --shell /usr/sbin/nologin yarvis-bridge
# Both accounts as they are here, for repo layers to check theirs against.
RUN /opt/yarvis/bridge image-users > /opt/yarvis/users
# Debian's /etc/profile resets PATH, so a login shell would lose the
# builder's toolchains without this.
RUN printf '%s\n' 'export PATH="/home/builder/.cargo/bin:/home/builder/.bun/bin:/home/builder/.local/bin:$PATH"' \
        > /etc/profile.d/yarvis-path.sh
USER builder
ENV PATH=/home/builder/.cargo/bin:/home/builder/.bun/bin:/home/builder/.local/bin:$PATH
RUN curl --proto '=https' --tlsv1.2 -sSfo /tmp/rustup-init \
        "https://static.rust-lang.org/rustup/archive/${RUSTUP_VERSION}/aarch64-unknown-linux-gnu/rustup-init" \
    && echo "${RUSTUP_INIT_SHA256}  /tmp/rustup-init" | sha256sum -c - \
    && chmod +x /tmp/rustup-init \
    && /tmp/rustup-init -y --profile minimal --component rustfmt,clippy \
    && rm /tmp/rustup-init
RUN curl -fsSL https://bun.sh/install | bash -s "bun-v${BUN_VERSION}"
RUN curl -LsSf "https://astral.sh/uv/${UV_VERSION}/install.sh" | sh
# Only the system folders from here on: a process started without its own
# PATH, as root when the container starts, must not find a program the
# builder planted in its own folders. Yarvis gives the builder's commands
# their PATH itself. Keep in step with SYSTEM_PATH in builder.rs.
ENV PATH=/usr/sbin:/usr/bin:/sbin:/bin

WORKDIR /work
