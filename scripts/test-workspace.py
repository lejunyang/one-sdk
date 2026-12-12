"""Run every workspace package's tests with the features it ships with."""

import os
import subprocess
import sys

# `scripts/cargo-source.py run` starts this script with a throw-away Cargo config
# that names the mirror osdk selected.  Cargo options only reach this process,
# not the Cargo invocations below, so pass the same file to each one explicitly.
config = os.environ.get("OSDK_CARGO_SOURCE_CONFIG")
config_args = ["--config", config] if config else []

# CLI integration tests launch the sibling shim binary. Build and test it first,
# in a separate Cargo invocation so it doesn't acquire the CLI's install feature.
for packages in (["-p", "osdk-shim"], ["--workspace", "--exclude", "osdk-shim"]):
    result = subprocess.run(
        ["cargo", *config_args, "test", "--locked", *packages, *sys.argv[1:]]
    )
    if result.returncode:
        sys.exit(result.returncode)
