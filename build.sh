#!/usr/bin/env bash
# Build the Worker for Cloudflare Workers Builds.
#
# The Workers Builds image (Ubuntu 24.04) ships Node/Python/Ruby/Go but no
# Rust toolchain, so `wrangler deploy` fails with
# "/bin/sh: 1: worker-build: not found". Install everything on demand here.
set -euo pipefail

# Make rustup-installed tools visible even if the image's PATH is minimal.
export PATH="$HOME/.cargo/bin:$PATH"

# rustup installs into $HOME/.cargo; source its env for the rest of the build.
if [ -f "$HOME/.cargo/env" ]; then
  # shellcheck disable=SC1091
  . "$HOME/.cargo/env"
fi

if ! command -v cargo >/dev/null 2>&1 || ! command -v rustup >/dev/null 2>&1; then
  echo "==> Rust toolchain not found, installing (minimal profile)"
  curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs \
    | sh -s -- -y --profile minimal --default-toolchain stable
  # shellcheck disable=SC1091
  . "$HOME/.cargo/env"
fi

echo "==> Ensuring wasm32-unknown-unknown target"
rustup target add wasm32-unknown-unknown

if ! command -v worker-build >/dev/null 2>&1; then
  echo "==> Installing worker-build 0.9.0"
  cargo install worker-build --version 0.9.0 --locked
fi

echo "==> Building Worker (release)"
exec worker-build --release
