#!/usr/bin/env bash
set -euo pipefail

wine=$(realpath "${1:?Wine executable}")
bin=$(realpath "${2:?Windows build directory}")
# Keep the inventory away from Wine's host filesystem mappings.
root="${WINEPREFIX:?Isolated Wine prefix}/drive_c/osdk-cargo-proxy"
windows_root='C:\osdk-cargo-proxy'
data="$root/data"
linked="$root/local-sysroot"
installed="$root/installs/rust/local-dev"
mkdir -p "$root"/{home,project} "$data/cargo/bin" "$linked/bin" "$installed"

cat > "$root/cargo-proxy.c" <<'EOF'
#include <stdio.h>
#include <stdlib.h>

int main(int argc, char **argv) {
  const char *toolchain = getenv("RUSTUP_TOOLCHAIN");
  printf("cargo-proxy:%s", toolchain ? toolchain : "(unset)");
  for (int i = 1; i < argc; ++i) printf("|%s", argv[i]);
  puts("");
  return 0;
}
EOF
# Build the probe on the host so Wine never has to spawn a Linux compiler.
x86_64-w64-mingw32-gcc "$root/cargo-proxy.c" -o "$data/cargo/bin/cargo.exe"
printf '%s\n' "$windows_root\local-sysroot" > "$installed/.osdk-linked"
touch "$installed/.osdk-complete"
printf '%s\n' '[tools]' 'rust = "local-dev"' > "$root/project/osdk.toml"
test ! -e "$linked/bin/cargo.exe"

export HOME="$windows_root\home"
export OSDK_DATA_DIR="$windows_root\data"
export OSDK_CONFIG_DIR="$windows_root\config"
export OSDK_CACHE_DIR="$windows_root\cache"
export OSDK_STORE_DIR="$windows_root\store"
export OSDK_INSTALL_DIR="$windows_root\installs"
export CARGO_HOME="$OSDK_DATA_DIR\cargo"
export RUSTUP_HOME="$OSDK_DATA_DIR\rustup"
export RUSTUP_TOOLCHAIN=stable
unset RUSTC
cd "$root/project"

assert_proxy() {
  local entry=$1 output
  shift
  output=$("$wine" "$@" | tr -d '\r')
  if [[ "$output" != 'cargo-proxy:local-dev|build|--offline' ]]; then
    printf '%s: unexpected Cargo proxy output: %s\n' "$entry" "$output" >&2
    return 1
  fi
  printf '%s: %s\n' "$entry" "$output"
}

assert_proxy 'Windows GNU osdk exec' "$bin/osdk.exe" exec -- cargo build --offline
"$wine" "$bin/osdk.exe" reshim
assert_proxy 'Windows GNU Cargo shim' "$data/shims/cargo" build --offline
