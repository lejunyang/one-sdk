#!/usr/bin/env bash
# Write the minimal osdk project a CI job uses to install its own tools.
#
# The repository's root osdk.toml declares the full contributor toolset,
# including trust-gated `cargo:` tools and a lazy Bun. A job that only needs a
# Rust toolchain (plus Python for scripts) should not install all of that, and
# the published CLI installed by `uses: ./` must stay a bootstrap tool: the
# build and tests come from the current checkout, not from the released CLI.
#
# Usage: ci-tool-config.sh <dir> <rust-version> [components] [targets] [python]
#   components/targets are comma-separated; pass "" to omit them.
#   The host triple is never listed in targets: it is already installed.
set -Eeuo pipefail

if [[ $# -lt 2 ]]; then
  printf 'usage: %s <dir> <rust-version> [components] [targets] [python]\n' "$0" >&2
  exit 2
fi

# GitHub's Windows runners set RUNNER_TEMP to a backslash path. This script is
# invoked from bash, so normalize the separator before creating the directory.
dir=${1//\\//}
rust=$2
components=${3:-}
targets=${4:-}
python=${5:-}

mkdir -p "$dir"
{
  printf '[tools]\n'
  printf 'rust = { version = "%s"' "$rust"
  if [[ -n "$components" ]]; then
    printf ', components = "%s"' "$components"
  fi
  if [[ -n "$targets" ]]; then
    printf ', targets = "%s"' "$targets"
  fi
  printf ' }\n'
  if [[ -n "$python" ]]; then
    printf 'python = "%s"\n' "$python"
  fi
} > "$dir/osdk.toml"
