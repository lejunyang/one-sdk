#!/usr/bin/env bash
set -Eeuo pipefail

: "${GITHUB_ENV:?GITHUB_ENV is required}"
: "${GITHUB_PATH:?GITHUB_PATH is required}"
osdk_bin=${OSDK_ACTION_OSDK:-"${OSDK_BIN_DIR:?OSDK_BIN_DIR is required}/osdk"}

path_before=$PATH
snippet=$("$osdk_bin" hook-env --shell bash)
eval "$snippet"

original_path=${OSDK_ORIGINAL_PATH:-$path_before}
if [[ $PATH == "$original_path" ]]; then
  managed_path=
elif [[ $PATH == *":$original_path" ]]; then
  managed_path=${PATH%":$original_path"}
else
  printf 'osdk activation did not preserve the original PATH suffix\n' >&2
  exit 1
fi
if [[ -n "$managed_path" ]]; then
  IFS=':' read -r -a managed_directories <<< "$managed_path"
  # The runner appends each GITHUB_PATH line to a prepend list and then prepends
  # that list in reverse to PATH. Write the activated directories in reverse so
  # the highest-priority directory still comes first in later steps -- otherwise
  # a tool's own bin directory can shadow the shim that selects its version.
  for ((i = ${#managed_directories[@]} - 1; i >= 0; i--)); do
    directory=${managed_directories[$i]}
    [[ -z "$directory" ]] || printf '%s\n' "$directory" >> "$GITHUB_PATH"
  done
fi

write_env() {
  local name=$1
  local value=${!name-}
  local delimiter="OSDK_${RANDOM}_${RANDOM}"
  printf '%s<<%s\n%s\n%s\n' "$name" "$delimiter" "$value" "$delimiter" >> "$GITHUB_ENV"
}

IFS=',' read -r -a managed_names <<< "${OSDK_MANAGED_ENV:-}"
# A project with no managed environment variables leaves this array empty.
# Bash 3.2 (macOS) treats `"${array[@]}"` as unbound under `set -u`. The `-`
# default guard expands an unset or empty array to one empty element, which the
# loop body skips through the empty-name filter below.
for name in "${managed_names[@]-}"; do
  [[ -z "$name" ]] || write_env "$name"
done
write_env OSDK_MANAGED_ENV
