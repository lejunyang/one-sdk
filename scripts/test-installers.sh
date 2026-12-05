#!/usr/bin/env bash
set -Eeuo pipefail

repo_root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
test_root=$(mktemp -d)
server_pid=
lock_holder_pid=
binaries=(osdk osdk-shim)

# `osdk run installers` puts osdk's shims first on PATH. The loopback server
# starts after HOME and the OSDK_* directories point at the isolated test root,
# where a shim cannot resolve its real interpreter. Prefer the first python3
# that is not an osdk shim so the task works both directly and under osdk run.
python_bin=
while IFS= read -r candidate; do
  case $candidate in
    */shims/*) continue ;;
  esac
  python_bin=$candidate
  break
done < <(type -ap python3 2>/dev/null || true)
[[ -n "$python_bin" ]] || python_bin=python3

cleanup() {
  if [[ -n "$server_pid" ]]; then
    kill "$server_pid" 2>/dev/null || true
    wait "$server_pid" 2>/dev/null || true
  fi
  if [[ -n "$lock_holder_pid" ]]; then
    kill "$lock_holder_pid" 2>/dev/null || true
    wait "$lock_holder_pid" 2>/dev/null || true
  fi
  rm -rf "$test_root"
}
trap cleanup EXIT

write_executable() {
  local path=$1
  local output=$2
  printf '#!/bin/sh\nprintf "%%s\\n" "%s"\n' "$output" > "$path"
  chmod +x "$path"
}

write_install_set() {
  local directory=$1
  local label=$2
  local binary
  mkdir -p "$directory"
  for binary in "${binaries[@]}"; do
    write_executable "$directory/$binary" "$label $binary"
  done
}

assert_install_set() {
  local directory=$1
  local label=$2
  local binary
  for binary in "${binaries[@]}"; do
    [[ $("$directory/$binary") == "$label $binary" ]]
  done
}

assert_no_transaction_dirs() {
  local directory=$1
  local candidate
  for candidate in "$directory"/.osdk-install.*; do
    [[ -d "$candidate" ]] || continue
    [[ ${candidate##*/} == .osdk-install.lock ]] && continue
    printf 'Installer left a transaction directory under %s\n' "$directory" >&2
    exit 1
  done
}

write_transaction_journal() {
  local transaction=$1
  shift
  mkdir -p "$transaction"
  printf '%s\n' 'version=1' 'phase=initializing' > "$transaction/journal"
  local phase
  for phase in "$@"; do
    printf 'phase=%s\n' "$phase" >> "$transaction/journal"
  done
}

assert_recovery_before_staging_failure() {
  local install_directory=$1
  local expected_label=$2
  local stale_transaction=$3
  local failure_marker="$test_root/recovery-probe-${RANDOM}"
  local error_log="$failure_marker.error"

  if PATH="$copy_wrapper_dir:$PATH" \
    OSDK_TEST_REAL_CP="$real_cp" \
    OSDK_TEST_CP_FAILURE_MARKER="$failure_marker" \
    OSDK_DOWNLOAD_BASE_URL="http://127.0.0.1:$port" \
    OSDK_REPOSITORY=example/one-sdk \
    sh "$repo_root/install.sh" \
      --version 9.8.7 \
      --target "$target" \
      --install-dir "$install_directory" 2>"$error_log"; then
    printf 'Recovery probe unexpectedly completed installation.\n' >&2
    exit 1
  fi
  [[ -f "$failure_marker" ]]
  assert_install_set "$install_directory" "$expected_label"
  [[ ! -e "$stale_transaction" ]]
  assert_no_transaction_dirs "$install_directory"
}

write_portable_lock_record() {
  local record=$1
  local pid=$2
  local identity=$3
  local token=${record##*/}
  printf '%s\n' \
    'version=1' \
    "machine=$(uname -n)" \
    "pid=$pid" \
    "identity=$identity" \
    "token=$token" > "$record"
}

portable_process_identity() (
  identity_pid=$1
  case $identity_pid in
    ''|*[!0-9]*) exit 1 ;;
  esac

  if [ -r "/proc/$identity_pid/stat" ] &&
     [ -r /proc/sys/kernel/random/boot_id ]; then
    identity_stat=$(cat "/proc/$identity_pid/stat") || exit 1
    identity_stat_separator=') '
    identity_rest=${identity_stat##*"$identity_stat_separator"}
    set -- $identity_rest
    [ "$#" -ge 20 ] || exit 1
    shift 19
    identity_boot=$(cat /proc/sys/kernel/random/boot_id) || exit 1
    printf 'linux:%s:%s\n' "$identity_boot" "$1"
    exit 0
  fi

  identity_start=$(
    LC_ALL=C ps -o lstart= -p "$identity_pid" 2>/dev/null |
      awk '{$1=$1; print}'
  )
  [ -n "$identity_start" ] || exit 1
  if command -v sysctl >/dev/null 2>&1; then
    identity_boot=$(LC_ALL=C sysctl -n kern.boottime 2>/dev/null || :)
  else
    identity_boot=
  fi
  [ -n "$identity_boot" ] || identity_boot=unknown-boot
  printf 'posix:%s:%s:%s\n' "$(uname -n)" "$identity_boot" "$identity_start"
)

write_checksum() {
  local archive_path=$1
  local checksum_path=$2
  local digest
  if command -v sha256sum >/dev/null 2>&1; then
    digest=$(sha256sum "$archive_path" | awk '{ print $1 }')
  else
    digest=$(shasum -a 256 "$archive_path" | awk '{ print $1 }')
  fi
  printf '%s  %s\n' "$digest" "${archive_path##*/}" > "$checksum_path"
}

append_checksum() {
  local archive_path=$1
  local checksum_path=$2
  local digest
  if command -v sha256sum >/dev/null 2>&1; then
    digest=$(sha256sum "$archive_path" | awk '{ print $1 }')
  else
    digest=$(shasum -a 256 "$archive_path" | awk '{ print $1 }')
  fi
  printf '%s  %s\n' "$digest" "${archive_path##*/}" >> "$checksum_path"
}

export HOME="$test_root/home"
export XDG_CACHE_HOME="$test_root/xdg-cache"
export XDG_CONFIG_HOME="$test_root/xdg-config"
export XDG_DATA_HOME="$test_root/xdg-data"
export OSDK_DATA_DIR="$test_root/osdk/data"
export OSDK_CACHE_DIR="$test_root/osdk/cache"
export OSDK_CONFIG_DIR="$test_root/osdk/config"
export OSDK_STORE_DIR="$test_root/osdk/store"
export OSDK_INSTALL_DIR="$test_root/osdk/installs"
export OSDK_SKIP_VERIFY=0
# These cases exercise binary placement, not shell setup. Say so explicitly
# rather than relying on the runner happening to have no terminal: CI has none,
# but a developer's shell does, and the installer prompts through /dev/tty.
export OSDK_SETUP_SHELLS=none
export CARGO_HOME="$test_root/cargo"
export RUSTUP_HOME="$test_root/rustup"
export CARGO_TARGET_DIR="$test_root/target"
export TMPDIR="$test_root/tmp"
unset OSDK_TARGET
mkdir -p \
  "$HOME" \
  "$XDG_CACHE_HOME" \
  "$XDG_CONFIG_HOME" \
  "$XDG_DATA_HOME" \
  "$OSDK_DATA_DIR" \
  "$OSDK_CACHE_DIR" \
  "$OSDK_CONFIG_DIR" \
  "$OSDK_STORE_DIR" \
  "$OSDK_INSTALL_DIR" \
  "$CARGO_HOME" \
  "$RUSTUP_HOME" \
  "$CARGO_TARGET_DIR" \
  "$TMPDIR"

case "$(uname -s):$(uname -m)" in
  Linux:x86_64|Linux:amd64) target=x86_64-unknown-linux-gnu ;;
  Linux:aarch64|Linux:arm64) target=aarch64-unknown-linux-gnu ;;
  Darwin:x86_64|Darwin:amd64) target=x86_64-apple-darwin ;;
  Darwin:arm64|Darwin:aarch64) target=aarch64-apple-darwin ;;
  *)
    printf 'Unsupported installer-test platform: %s %s\n' \
      "$(uname -s)" "$(uname -m)" >&2
    exit 1
    ;;
esac
release_root="$test_root/http/example/one-sdk/releases"
asset_dir="$release_root/download/v9.8.7"
latest_dir="$release_root/latest/download"
fixture_dir="$test_root/fixtures"
mkdir -p "$asset_dir" "$latest_dir" "$fixture_dir"
write_install_set "$fixture_dir" fixture
tar -C "$fixture_dir" -czf "$asset_dir/osdk-$target.tar.gz" osdk osdk-shim
write_checksum "$asset_dir/osdk-$target.tar.gz" "$asset_dir/SHA256SUMS"
cp "$asset_dir/osdk-$target.tar.gz" "$asset_dir/SHA256SUMS" "$latest_dir/"

if [[ $(uname -s) == Linux ]]; then
  case $(uname -m) in
    x86_64|amd64) musl_target=x86_64-unknown-linux-musl ;;
    aarch64|arm64) musl_target=aarch64-unknown-linux-musl ;;
  esac
  musl_fixture_dir="$test_root/musl-fixtures"
  write_install_set "$musl_fixture_dir" musl
  tar -C "$musl_fixture_dir" -czf \
    "$asset_dir/osdk-$musl_target.tar.gz" osdk osdk-shim
  append_checksum \
    "$asset_dir/osdk-$musl_target.tar.gz" "$asset_dir/SHA256SUMS"
  cp "$asset_dir/osdk-$musl_target.tar.gz" "$latest_dir/"
  cp "$asset_dir/SHA256SUMS" "$latest_dir/SHA256SUMS"
fi

missing_asset_dir="$release_root/download/v9.8.6"
mkdir -p "$missing_asset_dir"
tar -C "$fixture_dir" -czf "$missing_asset_dir/osdk-$target.tar.gz" osdk
write_checksum \
  "$missing_asset_dir/osdk-$target.tar.gz" \
  "$missing_asset_dir/SHA256SUMS"

port=$((20000 + RANDOM % 20000))
"$python_bin" -m http.server "$port" --bind 127.0.0.1 --directory "$test_root/http" \
  >"$test_root/http.log" 2>&1 &
server_pid=$!
for _ in {1..50}; do
  if curl --silent --fail "http://127.0.0.1:$port/" >/dev/null; then
    break
  fi
  sleep 0.1
done
curl --silent --fail "http://127.0.0.1:$port/" >/dev/null

copy_wrapper_dir="$test_root/copy-wrappers"
mkdir -p "$copy_wrapper_dir"
real_cp=$(command -v cp)
printf '%s\n' \
  '#!/bin/sh' \
  'case "$2" in' \
  '  */.osdk-install-v2.*/new/*)' \
  '    if [ ! -e "$OSDK_TEST_CP_FAILURE_MARKER" ]; then' \
  '      : > "$OSDK_TEST_CP_FAILURE_MARKER"' \
  '      exit 74' \
  '    fi' \
  '    ;;' \
  'esac' \
  'exec "$OSDK_TEST_REAL_CP" "$@"' \
  > "$copy_wrapper_dir/cp"
chmod +x "$copy_wrapper_dir/cp"

install_dir="$test_root/custom bin"
write_install_set "$install_dir" old
OSDK_DOWNLOAD_BASE_URL="http://127.0.0.1:$port" \
  OSDK_REPOSITORY=example/one-sdk \
  sh "$repo_root/install.sh" \
    --version 9.8.7 \
    --target "$target" \
    --install-dir "$install_dir"

assert_install_set "$install_dir" fixture
assert_no_transaction_dirs "$install_dir"

# GitHub's Ubuntu runner has /dev/tty permissions but no controlling terminal.
# dash treats a failed redirection on the `:` special builtin as fatal, so this
# must exercise the real installer inside a fresh session rather than merely
# checking `[ -r /dev/tty ]` in the current shell.
if [[ $(uname -s) == Linux ]] && command -v setsid >/dev/null 2>&1; then
  no_tty_install_dir="$test_root/no-tty-bin"
  setsid -w env \
    OSDK_DOWNLOAD_BASE_URL="http://127.0.0.1:$port" \
    OSDK_REPOSITORY=example/one-sdk \
    OSDK_SETUP_SHELLS=none \
    sh "$repo_root/install.sh" \
      --version 9.8.7 \
      --target "$target" \
      --install-dir "$no_tty_install_dir" \
      </dev/null
  assert_install_set "$no_tty_install_dir" fixture
  assert_no_transaction_dirs "$no_tty_install_dir"
fi

# Probe recovery independently from a successful reinstall: the wrapper aborts
# the next transaction's first stage copy, before it can touch a destination.
init_recovery_dir="$test_root/init-recovery-bin"
write_install_set "$init_recovery_dir" old
init_transaction="$init_recovery_dir/.osdk-install-v2.initializing"
mkdir -p "$init_transaction"
assert_recovery_before_staging_failure \
  "$init_recovery_dir" old "$init_transaction"

staging_recovery_dir="$test_root/staging-recovery-bin"
write_install_set "$staging_recovery_dir" old
staging_transaction="$staging_recovery_dir/.osdk-install-v2.staging"
write_transaction_journal "$staging_transaction" staging
mkdir -p "$staging_transaction/new" "$staging_transaction/old"
cp "$fixture_dir/osdk" "$staging_transaction/new/osdk"
assert_recovery_before_staging_failure \
  "$staging_recovery_dir" old "$staging_transaction"

prepared_recovery_dir="$test_root/prepared-recovery-bin"
write_install_set "$prepared_recovery_dir" old
prepared_transaction="$prepared_recovery_dir/.osdk-install-v2.prepared"
write_transaction_journal "$prepared_transaction" staging prepared
mkdir -p "$prepared_transaction/new" "$prepared_transaction/old"
for binary in "${binaries[@]}"; do
  cp "$fixture_dir/$binary" "$prepared_transaction/new/$binary"
done
assert_recovery_before_staging_failure \
  "$prepared_recovery_dir" old "$prepared_transaction"

promoting_recovery_dir="$test_root/promoting-recovery-bin"
write_install_set "$promoting_recovery_dir" old
promoting_transaction="$promoting_recovery_dir/.osdk-install-v2.promoting"
write_transaction_journal "$promoting_transaction" staging prepared promoting
mkdir -p "$promoting_transaction/new" "$promoting_transaction/old"
for binary in "${binaries[@]}"; do
  mv "$promoting_recovery_dir/$binary" "$promoting_transaction/old/$binary"
  cp "$fixture_dir/$binary" "$promoting_transaction/new/$binary"
done
mv "$promoting_transaction/new/osdk" "$promoting_recovery_dir/osdk"
assert_recovery_before_staging_failure \
  "$promoting_recovery_dir" old "$promoting_transaction"

# Simulate a hard stop after the old trio was moved aside and only the first
# new binary was promoted. The next installer must restore the complete old
# set before beginning its own transaction.
crash_recovery_dir="$test_root/crash-recovery-bin"
write_install_set "$crash_recovery_dir" old
stale_transaction="$crash_recovery_dir/.osdk-install.crashed"
mkdir -p "$stale_transaction/new" "$stale_transaction/old"
for binary in "${binaries[@]}"; do
  mv "$crash_recovery_dir/$binary" "$stale_transaction/old/$binary"
  cp "$fixture_dir/$binary" "$stale_transaction/new/$binary"
done
mv "$stale_transaction/new/osdk" "$crash_recovery_dir/osdk"
OSDK_DOWNLOAD_BASE_URL="http://127.0.0.1:$port" \
  OSDK_REPOSITORY=example/one-sdk \
  sh "$repo_root/install.sh" \
    --version 9.8.7 \
    --target "$target" \
    --install-dir "$crash_recovery_dir"
assert_install_set "$crash_recovery_dir" fixture
assert_no_transaction_dirs "$crash_recovery_dir"

latest_install_dir="$test_root/latest-bin"
OSDK_DOWNLOAD_BASE_URL="http://127.0.0.1:$port" \
  OSDK_REPOSITORY=example/one-sdk \
  OSDK_BIN_DIR="$latest_install_dir" \
  sh "$repo_root/install.sh"

assert_install_set "$latest_install_dir" fixture
assert_no_transaction_dirs "$latest_install_dir"

if [[ $(uname -s) == Linux ]]; then
  getconf_wrapper_dir="$test_root/getconf-wrapper"
  mkdir -p "$getconf_wrapper_dir"
  printf '%s\n' \
    '#!/bin/sh' \
    'printf "%s\n" "$OSDK_TEST_GETCONF_OUTPUT"' \
    > "$getconf_wrapper_dir/getconf"
  chmod +x "$getconf_wrapper_dir/getconf"

  baseline_install_dir="$test_root/glibc-baseline-bin"
  PATH="$getconf_wrapper_dir:$PATH" \
    OSDK_TEST_GETCONF_OUTPUT='glibc 2.31' \
    OSDK_DOWNLOAD_BASE_URL="http://127.0.0.1:$port" \
    OSDK_REPOSITORY=example/one-sdk \
    sh "$repo_root/install.sh" \
      --version 9.8.7 \
      --install-dir "$baseline_install_dir"
  assert_install_set "$baseline_install_dir" fixture

  musl_install_dir="$test_root/musl-fallback-bin"
  musl_selection_log="$test_root/musl-selection.log"
  PATH="$getconf_wrapper_dir:$PATH" \
    OSDK_TEST_GETCONF_OUTPUT='glibc 2.30' \
    OSDK_DOWNLOAD_BASE_URL="http://127.0.0.1:$port" \
    OSDK_REPOSITORY=example/one-sdk \
    sh "$repo_root/install.sh" \
      --version 9.8.7 \
      --install-dir "$musl_install_dir" \
      >"$musl_selection_log"
  assert_install_set "$musl_install_dir" musl
  grep -F -- \
    "Detected glibc 2.30, below the 2.31 release baseline; using $musl_target." \
    "$musl_selection_log" >/dev/null

  unknown_libc_install_dir="$test_root/unknown-libc-bin"
  PATH="$getconf_wrapper_dir:$PATH" \
    OSDK_TEST_GETCONF_OUTPUT='musl libc 1.2.5' \
    OSDK_DOWNLOAD_BASE_URL="http://127.0.0.1:$port" \
    OSDK_REPOSITORY=example/one-sdk \
    sh "$repo_root/install.sh" \
      --version 9.8.7 \
      --install-dir "$unknown_libc_install_dir"
  assert_install_set "$unknown_libc_install_dir" musl

  override_install_dir="$test_root/explicit-gnu-bin"
  PATH="$getconf_wrapper_dir:$PATH" \
    OSDK_TEST_GETCONF_OUTPUT='glibc 2.30' \
    OSDK_DOWNLOAD_BASE_URL="http://127.0.0.1:$port" \
    OSDK_REPOSITORY=example/one-sdk \
    sh "$repo_root/install.sh" \
      --version 9.8.7 \
      --target "$target" \
      --install-dir "$override_install_dir"
  assert_install_set "$override_install_dir" fixture
fi

incomplete_install_dir="$test_root/incomplete-bin"
write_install_set "$incomplete_install_dir" old
if OSDK_DOWNLOAD_BASE_URL="http://127.0.0.1:$port" \
  OSDK_REPOSITORY=example/one-sdk \
  sh "$repo_root/install.sh" \
    --version 9.8.6 \
    --target "$target" \
    --install-dir "$incomplete_install_dir"; then
  printf 'Installer accepted an archive without osdk-shim.\n' >&2
  exit 1
fi
assert_install_set "$incomplete_install_dir" old
assert_no_transaction_dirs "$incomplete_install_dir"

locked_install_dir="$test_root/locked-bin"
write_install_set "$locked_install_dir" old
active_lock_owner="$locked_install_dir/.osdk-install-lock.owner.active"
live_identity=$(portable_process_identity "$$")
write_portable_lock_record "$active_lock_owner" "$$" "$live_identity"
ln "$active_lock_owner" "$locked_install_dir/.osdk-install.lock"
lock_error="$test_root/lock-error.log"
if OSDK_TEST_FORCE_PORTABLE_LOCK=1 \
  OSDK_DOWNLOAD_BASE_URL="http://127.0.0.1:$port" \
  OSDK_REPOSITORY=example/one-sdk \
  sh "$repo_root/install.sh" \
    --version 9.8.7 \
    --target "$target" \
    --install-dir "$locked_install_dir" 2>"$lock_error"; then
  printf 'Installer ignored an active portable installation lock.\n' >&2
  exit 1
fi
grep -F -- "another installer is updating $locked_install_dir" \
  "$lock_error" >/dev/null
assert_install_set "$locked_install_dir" old
rm -f "$locked_install_dir/.osdk-install.lock" "$active_lock_owner"

stale_lock_dir="$test_root/stale-lock-bin"
write_install_set "$stale_lock_dir" old
stale_lock_owner="$stale_lock_dir/.osdk-install-lock.owner.stale"
write_portable_lock_record "$stale_lock_owner" 2147483647 \
  'linux:stale-boot-id:1'
ln "$stale_lock_owner" "$stale_lock_dir/.osdk-install.lock"
OSDK_TEST_FORCE_PORTABLE_LOCK=1 \
  OSDK_DOWNLOAD_BASE_URL="http://127.0.0.1:$port" \
  OSDK_REPOSITORY=example/one-sdk \
  sh "$repo_root/install.sh" \
    --version 9.8.7 \
    --target "$target" \
    --install-dir "$stale_lock_dir"
assert_install_set "$stale_lock_dir" fixture
[[ ! -e "$stale_lock_dir/.osdk-install.lock" ]]
[[ ! -e "$stale_lock_owner" ]]

rollback_install_dir="$test_root/rollback-bin"
write_install_set "$rollback_install_dir" old
wrapper_dir="$test_root/wrappers"
mkdir -p "$wrapper_dir"
real_mv=$(command -v mv)
printf '%s\n' \
  '#!/bin/sh' \
  'case "$1:$2" in' \
  '  */.osdk-install-v2.*/new/osdk-shim:*/osdk-shim)' \
  '    if [ ! -e "$OSDK_TEST_MV_FAILURE_MARKER" ]; then' \
  '      : > "$OSDK_TEST_MV_FAILURE_MARKER"' \
  '      exit 73' \
  '    fi' \
  '    ;;' \
  'esac' \
  'exec "$OSDK_TEST_REAL_MV" "$@"' \
  > "$wrapper_dir/mv"
chmod +x "$wrapper_dir/mv"
failure_marker="$test_root/promotion-failed"
if PATH="$wrapper_dir:$PATH" \
  OSDK_TEST_REAL_MV="$real_mv" \
  OSDK_TEST_MV_FAILURE_MARKER="$failure_marker" \
  OSDK_DOWNLOAD_BASE_URL="http://127.0.0.1:$port" \
  OSDK_REPOSITORY=example/one-sdk \
  sh "$repo_root/install.sh" \
    --version 9.8.7 \
    --target "$target" \
    --install-dir "$rollback_install_dir"; then
  printf 'Installer ignored an injected promotion failure.\n' >&2
  exit 1
fi
[[ -f "$failure_marker" ]]
assert_install_set "$rollback_install_dir" old
assert_no_transaction_dirs "$rollback_install_dir"

help_output=$(sh "$repo_root/install.sh" --help)
grep -F -- "--version <version>" <<<"$help_output" >/dev/null
grep -F -- "--install-dir <path>" <<<"$help_output" >/dev/null
grep -F -- "--shells <list>" <<<"$help_output" >/dev/null
grep -F -- "--config-dir <path>" <<<"$help_output" >/dev/null
grep -F -- "--print-activation" <<<"$help_output" >/dev/null

# --------------------------------------------------------------------------
# Shell setup
# --------------------------------------------------------------------------

begin_marker='# >>> osdk initialize >>>'
end_marker='# <<< osdk initialize <<<'

# Every shell the installer can configure, so a selection test does not depend
# on which shells the runner happens to have. `pwsh` is a real executable name
# on Unix, so the fakes make the detector's answer deterministic.
fake_shell_dir="$test_root/fake-shells"
mkdir -p "$fake_shell_dir"
for fake_shell in bash zsh fish pwsh; do
  write_executable "$fake_shell_dir/$fake_shell" "fake $fake_shell"
done

# A separate HOME per case keeps one case's startup files out of another's.
new_shell_home() {
  local home="$test_root/shell-home-$1"
  mkdir -p "$home"
  printf '%s\n' "$home"
}

install_with_shell_setup() {
  local home=$1
  shift
  HOME="$home" \
    XDG_CONFIG_HOME="$home/.config" \
    XDG_DATA_HOME="$home/.local/share" \
    XDG_CACHE_HOME="$home/.cache" \
    PATH="$fake_shell_dir:$PATH" \
    OSDK_DOWNLOAD_BASE_URL="http://127.0.0.1:$port" \
    OSDK_REPOSITORY=example/one-sdk \
    OSDK_SETUP_SHELLS= \
    OSDK_CONFIG_DIR= \
    OSDK_DATA_DIR= \
    OSDK_CACHE_DIR= \
    sh "$repo_root/install.sh" \
      --version 9.8.7 \
      --target "$target" \
      "$@"
}

assert_managed_block() {
  local rc_path=$1
  [[ -f "$rc_path" ]] || {
    printf 'Expected startup file %s\n' "$rc_path" >&2
    exit 1
  }
  # Exactly one block, or a reinstall is appending instead of replacing.
  local begin_count end_count
  begin_count=$(grep -c -F -- "$begin_marker" "$rc_path" || true)
  end_count=$(grep -c -F -- "$end_marker" "$rc_path" || true)
  [[ $begin_count == 1 && $end_count == 1 ]] || {
    printf 'Expected one osdk block in %s, found %s\n' "$rc_path" "$begin_count" >&2
    exit 1
  }
}

# The three directories, activation and PATH all land in the startup file, and
# a non-interactive run accepts the defaults without blocking on a prompt.
defaults_home=$(new_shell_home defaults)
defaults_bin="$test_root/defaults-bin"
install_with_shell_setup "$defaults_home" \
  --install-dir "$defaults_bin" \
  --shells bash,zsh,fish,pwsh \
  --accept-defaults
bash_rc="$defaults_home/.bashrc"
[[ $(uname -s) == Darwin ]] && bash_rc="$defaults_home/.bash_profile"
assert_managed_block "$bash_rc"
assert_managed_block "$defaults_home/.zshrc"
assert_managed_block "$defaults_home/.config/fish/config.fish"
assert_managed_block \
  "$defaults_home/.config/powershell/Microsoft.PowerShell_profile.ps1"
# Defaults must match what osdk itself derives, or "accept the default" would
# silently relocate state.
if [[ $(uname -s) == Darwin ]]; then
  expected_config="$defaults_home/Library/Application Support/osdk"
  expected_cache="$defaults_home/Library/Caches/osdk"
else
  expected_config="$defaults_home/.config/osdk"
  expected_cache="$defaults_home/.cache/osdk"
fi
grep -F -- "export OSDK_CONFIG_DIR='$expected_config'" "$bash_rc" >/dev/null
grep -F -- "export OSDK_CACHE_DIR='$expected_cache'" "$bash_rc" >/dev/null
grep -F -- 'activate bash' "$bash_rc" >/dev/null
grep -F -- 'activate fish' \
  "$defaults_home/.config/fish/config.fish" >/dev/null
grep -F -- 'activate powershell' \
  "$defaults_home/.config/powershell/Microsoft.PowerShell_profile.ps1" >/dev/null
# Each shell's block must be written in that shell's own syntax.
grep -F -- "set -gx OSDK_CONFIG_DIR" \
  "$defaults_home/.config/fish/config.fish" >/dev/null
grep -F -- '$env:OSDK_CONFIG_DIR' \
  "$defaults_home/.config/powershell/Microsoft.PowerShell_profile.ps1" >/dev/null
# The directories are created, not merely named.
[[ -d "$expected_config" && -d "$expected_cache" ]]

# Explicit directories are honored verbatim, and only the named shell is
# touched. This is the unattended path CI and provisioning scripts use.
explicit_home=$(new_shell_home explicit)
explicit_config="$test_root/explicit state/config"
explicit_data="$test_root/explicit state/data"
explicit_cache="$test_root/explicit state/cache"
install_with_shell_setup "$explicit_home" \
  --install-dir "$test_root/explicit-bin" \
  --shells zsh \
  --config-dir "$explicit_config" \
  --data-dir "$explicit_data" \
  --cache-dir "$explicit_cache"
assert_managed_block "$explicit_home/.zshrc"
# A path with a space must survive quoting into the startup file.
grep -F -- "export OSDK_CONFIG_DIR='$explicit_config'" \
  "$explicit_home/.zshrc" >/dev/null
grep -F -- "export OSDK_DATA_DIR='$explicit_data'" \
  "$explicit_home/.zshrc" >/dev/null
[[ ! -e "$explicit_home/.bashrc" ]]
[[ ! -e "$explicit_home/.config/fish/config.fish" ]]

# Rerunning replaces the block instead of stacking a second copy, and leaves
# the user's own lines alone.
rerun_home=$(new_shell_home rerun)
mkdir -p "$rerun_home"
printf '%s\n' 'export USER_SENTINEL=1' > "$rerun_home/.zshrc"
for _ in 1 2; do
  install_with_shell_setup "$rerun_home" \
    --install-dir "$test_root/rerun-bin" \
    --shells zsh \
    --accept-defaults
done
assert_managed_block "$rerun_home/.zshrc"
grep -F -- 'export USER_SENTINEL=1' "$rerun_home/.zshrc" >/dev/null

# A malformed existing block must be rejected before the startup file is
# backed up or overwritten. The alternative is worse than a failed reinstall:
# the old block parser silently drops everything after an unterminated start
# marker, so a "successful" rerun can delete the user's own settings.
assert_malformed_block_rejected() {
  local case_name=$1
  local marker=$2
  shift 2
  local home rc before stdout stderr
  home=$(new_shell_home "malformed-$case_name")
  rc="$home/.zshrc"
  before="$test_root/malformed-$case_name.before"
  stdout="$test_root/malformed-$case_name.out"
  stderr="$test_root/malformed-$case_name.err"
  printf '%s\n' "$@" > "$rc"
  cp "$rc" "$before"
  if install_with_shell_setup "$home" \
    --install-dir "$test_root/malformed-$case_name-bin" \
    --shells zsh \
    --accept-defaults >"$stdout" 2>"$stderr"; then
    printf 'Installer accepted a malformed managed block (%s).\n' "$case_name" >&2
    exit 1
  fi
  cmp -s "$before" "$rc" || {
    printf 'Installer rewrote %s while rejecting %s.\n' "$rc" "$case_name" >&2
    exit 1
  }
  grep -F -- "$rc" "$stderr" >/dev/null || {
    printf 'Installer error for %s did not name %s.\n' "$case_name" "$rc" >&2
    exit 1
  }
  grep -F -- "$marker" "$stderr" >/dev/null || {
    printf 'Installer error for %s did not name marker %s.\n' \
      "$case_name" "$marker" >&2
    exit 1
  }
  if grep -F -- 'Configured' "$stdout" >/dev/null; then
    printf 'Installer reported success for a malformed block (%s).\n' \
      "$case_name" >&2
    exit 1
  fi
  [[ ! -e "$rc.osdk-backup" ]] || {
    printf 'Installer backed up %s while rejecting %s.\n' "$rc" "$case_name" >&2
    exit 1
  }
}

# Start marker with no end marker: everything after it is user content the old
# parser would have dropped.
assert_malformed_block_rejected missing-end "$end_marker" \
  "$begin_marker" 'export USER_AFTER_BLOCK=1'
# End marker with no start marker.
assert_malformed_block_rejected missing-begin "$begin_marker" \
  'export USER_BEFORE_BLOCK=1' "$end_marker"
# Markers present but in the wrong order.
assert_malformed_block_rejected reversed-markers "$end_marker" \
  "$end_marker" 'export USER_BETWEEN_MARKERS=1' "$begin_marker"
# Duplicate start markers with one end marker.
assert_malformed_block_rejected duplicate-begin "$end_marker" \
  "$begin_marker" "$begin_marker" 'export USER_DUPLICATE=1' "$end_marker"

# A backup left by an earlier successful run must survive a rejected rewrite.
backup_home=$(new_shell_home malformed-backup)
backup_rc="$backup_home/.zshrc"
printf '%s\n' "$begin_marker" 'export USER_AFTER_BLOCK=1' > "$backup_rc"
printf '%s\n' 'PREVIOUS BACKUP' > "$backup_rc.osdk-backup"
cp "$backup_rc" "$test_root/malformed-backup.before"
cp "$backup_rc.osdk-backup" "$test_root/malformed-backup-backup.before"
if install_with_shell_setup "$backup_home" \
  --install-dir "$test_root/malformed-backup-bin" \
  --shells zsh \
  --accept-defaults >"$test_root/malformed-backup.out" \
  2>"$test_root/malformed-backup.err"; then
  printf 'Installer accepted a malformed managed block (backup).\n' >&2
  exit 1
fi
cmp -s "$test_root/malformed-backup.before" "$backup_rc" || {
  printf 'Installer rewrote %s while rejecting a malformed block.\n' "$backup_rc" >&2
  exit 1
}
cmp -s "$test_root/malformed-backup-backup.before" "$backup_rc.osdk-backup" || {
  printf 'Installer rewrote %s while rejecting a malformed block.\n' \
    "$backup_rc.osdk-backup" >&2
  exit 1
}

# A startup file whose last line has no newline must not absorb the marker.
noeol_home=$(new_shell_home noeol)
mkdir -p "$noeol_home"
printf 'export USER_SENTINEL=2' > "$noeol_home/.zshrc"
install_with_shell_setup "$noeol_home" \
  --install-dir "$test_root/noeol-bin" \
  --shells zsh \
  --accept-defaults
assert_managed_block "$noeol_home/.zshrc"
grep -x -F -- 'export USER_SENTINEL=2' "$noeol_home/.zshrc" >/dev/null

# --no-modify-shell and --shells none install binaries only.
none_home=$(new_shell_home none)
install_with_shell_setup "$none_home" \
  --install-dir "$test_root/none-bin" \
  --no-modify-shell
assert_install_set "$test_root/none-bin" fixture
[[ ! -e "$none_home/.bashrc" ]]
[[ ! -e "$none_home/.zshrc" ]]

# An unusable directory must fail loudly rather than write a broken startup
# file. A plain file where a directory belongs cannot be created or written.
# --accept-defaults keeps the run non-interactive on a developer machine, where
# /dev/tty exists and the other two directories would otherwise be prompted for.
blocked_home=$(new_shell_home blocked)
blocked_path="$test_root/blocked-config"
: > "$blocked_path"
blocked_error="$test_root/blocked.error"
if install_with_shell_setup "$blocked_home" \
  --install-dir "$test_root/blocked-bin" \
  --shells zsh \
  --accept-defaults \
  --config-dir "$blocked_path" 2>"$blocked_error"; then
  printf 'Installer accepted a non-directory OSDK_CONFIG_DIR.\n' >&2
  exit 1
fi
grep -F -- 'exists and is not a directory' "$blocked_error" >/dev/null
[[ ! -e "$blocked_home/.zshrc" ]]
# The binaries still installed: shell setup runs after promotion commits.
assert_install_set "$test_root/blocked-bin" fixture

# A relative path is refused: a startup file is read from any directory.
relative_error="$test_root/relative.error"
if install_with_shell_setup "$(new_shell_home relative)" \
  --install-dir "$test_root/relative-bin" \
  --shells zsh \
  --accept-defaults \
  --data-dir "relative/dir" 2>"$relative_error"; then
  printf 'Installer accepted a relative OSDK_DATA_DIR.\n' >&2
  exit 1
fi
grep -F -- 'must be absolute' "$relative_error" >/dev/null

# An unknown shell name is rejected before anything is written.
unknown_error="$test_root/unknown-shell.error"
if install_with_shell_setup "$(new_shell_home unknown)" \
  --install-dir "$test_root/unknown-bin" \
  --shells tcsh 2>"$unknown_error"; then
  printf 'Installer accepted an unknown shell name.\n' >&2
  exit 1
fi
grep -F -- 'unknown shell selection' "$unknown_error" >/dev/null

# --print-activation must put shell code on stdout and nothing else, so that
# `eval "$(install.sh --print-activation)"` is safe to run directly.
activation_home=$(new_shell_home activation)
activation_stdout="$test_root/activation.out"
activation_stderr="$test_root/activation.err"
install_with_shell_setup "$activation_home" \
  --install-dir "$test_root/activation-bin" \
  --shells none \
  --accept-defaults \
  --print-activation \
  >"$activation_stdout" 2>"$activation_stderr"
grep -F -- 'export OSDK_CONFIG_DIR=' "$activation_stdout" >/dev/null
grep -F -- 'activate' "$activation_stdout" >/dev/null
# Progress must not leak into the code being evaluated.
if grep -F -- 'Downloading' "$activation_stdout" >/dev/null; then
  printf 'Activation stdout contained installer progress output.\n' >&2
  exit 1
fi
grep -F -- 'Downloading' "$activation_stderr" >/dev/null
# The emitted code must be valid in the shell that will evaluate it, and must
# actually export the variables when sourced.
sh -n "$activation_stdout"
activation_probe=$(
  HOME="$activation_home" sh -c \
    ". \"$activation_stdout\" >/dev/null 2>&1; printf '%s' \"\$OSDK_CONFIG_DIR\""
)
[[ -n "$activation_probe" ]] || {
  printf 'Sourcing the activation output did not export OSDK_CONFIG_DIR.\n' >&2
  exit 1
}

printf '%064d  %s\n' 0 "osdk-$target.tar.gz" > "$asset_dir/SHA256SUMS"
if OSDK_DOWNLOAD_BASE_URL="http://127.0.0.1:$port" \
  OSDK_REPOSITORY=example/one-sdk \
  sh "$repo_root/install.sh" \
    --version 9.8.7 \
    --target "$target" \
    --install-dir "$test_root/invalid-checksum"; then
  printf 'Installer accepted an invalid checksum.\n' >&2
  exit 1
fi
[[ ! -e "$test_root/invalid-checksum/osdk" ]]
[[ ! -e "$test_root/invalid-checksum/osdk-shim" ]]

printf 'Unix installer smoke tests passed.\n'
