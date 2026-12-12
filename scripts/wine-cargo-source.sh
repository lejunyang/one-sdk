#!/usr/bin/env bash
# Prepare the isolated Cargo home used by the Wine workspace test.
#
# usage: wine-cargo-source.sh <toolchain-cargo-home> <target-cargo-home> [<selected-source-config>]
#
# The target home starts as a copy of the toolchain home so the cross build can
# reuse its cache.  When `cargo-source.py run` selected a mirror it also hands
# us a temporary config holding the generated source block; that block is
# merged into the copy rather than appended, because a second
# `[source.crates-io]` table makes Cargo reject the whole file with a
# duplicate-key error.  Cargo reads credentials from the same `CARGO_HOME`, so
# the token files are copied too (with their permissions): copying only the
# config makes a token-authenticated registry fail with `no token found`.
# A shared home is never rewritten: the caller passes the selection with
# `--config` instead.
set -Eeuo pipefail

toolchain_home=$1
target_home=$2
source_config=${3:-}

if [[ "$target_home" -ef "$toolchain_home" ]]; then
  printf 'cargo-source: sharing %s; not rewriting it\n' "$target_home" >&2
  exit 0
fi

mkdir -p "$target_home"
config_path=""
if [[ -f "$toolchain_home/config.toml" ]]; then
  cp -p "$toolchain_home/config.toml" "$target_home/config.toml"
  config_path="$target_home/config.toml"
elif [[ -f "$toolchain_home/config" ]]; then
  cp -p "$toolchain_home/config" "$target_home/config"
  config_path="$target_home/config"
fi

# Cargo reads a registry token from `credentials.toml` or `credentials` in the
# target home. A reusable target may still hold a file the caller has since
# deleted (for example after moving from `credentials` to `credentials.toml`);
# Cargo then reports "both ... exist. Using .../credentials" and sends the stale
# token. Mirror the caller's current set instead: copy what exists with its
# permissions and remove the counterpart it no longer has. Only these two names
# are touched, so the rest of a reusable home stays as it was.
for credential in credentials.toml credentials; do
  if [[ -f "$toolchain_home/$credential" ]]; then
    cp -p "$toolchain_home/$credential" "$target_home/$credential"
  elif [[ -e "$target_home/$credential" || -L "$target_home/$credential" ]]; then
    rm -f "$target_home/$credential"
  fi
done

if [[ -n "$source_config" ]]; then
  if [[ ! -f "$source_config" ]]; then
    printf 'cargo-source: selected source config is missing: %s\n' "$source_config" >&2
    exit 1
  fi
  script_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
  "${OSDK_CARGO_SOURCE_PYTHON:-python3}" "$script_dir/cargo-source.py" merge-config \
    --target "${config_path:-$target_home/config.toml}" \
    --source "$source_config"
fi
