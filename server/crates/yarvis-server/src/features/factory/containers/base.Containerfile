# The base image every container builder runs from. Yarvis builds it with
# `container build` and tags it by a hash of this file and its build
# arguments, so any change here builds a new image.
FROM docker.io/library/debian:bookworm-slim

ARG CLAUDE_CODE_VERSION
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

RUN useradd --create-home --shell /bin/bash builder
USER builder
ENV PATH=/home/builder/.cargo/bin:/home/builder/.bun/bin:/home/builder/.local/bin:$PATH
RUN curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs \
        | sh -s -- -y --profile minimal --component rustfmt,clippy
RUN curl -fsSL https://bun.sh/install | bash
RUN curl -LsSf https://astral.sh/uv/install.sh | sh

WORKDIR /work
