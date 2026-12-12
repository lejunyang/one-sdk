"""Cargo lock replay CLI regressions; isolated provider and local request sink."""
import importlib.util
import json
from pathlib import Path
import shlex
import sys
import tempfile
from urllib.parse import urlsplit

sys.dont_write_bytecode = True
spec = importlib.util.spec_from_file_location("source_switch", Path(__file__).with_name("test-source-switch.py"))
fixture = importlib.util.module_from_spec(spec)
spec.loader.exec_module(fixture)

PUBLIC = ["sparse+https://index.crates.io/", "sparse+https://rsproxy.cn/index/"]


def case(index, configured, allowed):
    with tempfile.TemporaryDirectory(prefix="osdk-cargo-lock-") as directory:
        root = Path(directory)
        url = urlsplit(index.removeprefix("sparse+"))
        with fixture.server(root, True, tls_host=url.hostname) as server:
            project = fixture.put(root, "osdk.toml", '[tools]\nrust="1.91.1"\n"cargo:fixture-tool"="1.2.3"\n')
            extra = {"OSDK_TRUSTED_CONFIG_PATHS": str(project)}
            fixture.rust(root)
            fixture.put(root, "osdk.lock", f'''schema=4
[platforms.{fixture.PLATFORM_KEY}.tools.rust]
request="1.91.1"
version="1.91.1"
[platforms.{fixture.PLATFORM_KEY}.tools."cargo:fixture-tool"]
request="1.2.3"
version="1.2.3"
[platforms.{fixture.PLATFORM_KEY}.tools."cargo:fixture-tool".native]
runtime="rust"
runtime_version="1.91.1"
replay="version-only"
source="{index}"
''')
            if configured:
                fixture.put(root, "personal-cargo/config.toml", f'[source.crates-io]\nreplace-with="mirror"\n[source.mirror]\nregistry="{configured}"\n')
            request_path = url.path + "config.json"
            server.responses[request_path] = b'{"dl":"unused"}'
            # This managed provider checks the real --index and private config,
            # then requests that exact HTTPS origin through a loopback-only connection.
            # --connect-to changes transport, not URL/Host or certificate identity.
            expected = shlex.quote(index)
            fixture.put(root / "data/rustup/toolchains/1.91.1", "bin/cargo", f'''#!/bin/sh
set -eu
test "$1" = install
test "$2" = --root
root=$3
index=
previous=
for arg do
  if [ "$previous" = --index ]; then index=$arg; fi
  previous=$arg
done
test "$index" = {expected}
'''+ ('test ! -e "$CARGO_HOME/config.toml"\n' if index == PUBLIC[0] else f'/usr/bin/grep -F {expected} "$CARGO_HOME/config.toml"\n') + f'''/usr/bin/curl --noproxy '*' --fail --silent --cacert {shlex.quote(str(root / 'cert.pem'))} --connect-to {shlex.quote(f'{url.hostname}:443:127.0.0.1:{server.server_port}')} "${{index#sparse+}}config.json" > /dev/null
/bin/mkdir -p "$root/bin"
printf '#!/bin/sh\\necho locked-origin\\n' > "$root/bin/fixture-tool"
/bin/chmod +x "$root/bin/fixture-tool"
''', True)
            cold = fixture.run(root, ["install"], extra, success=allowed)
            if not allowed:
                assert "locked Cargo registry is not configured" in cold.stderr
                assert not server.requests, server.requests
                return
            assert server.requests == [("GET", request_path)], server.requests
            assert server.hosts == [url.hostname], server.hosts
            receipts = list((root / "installs/cargo/fixture-tool").rglob("cargo-resolution.json"))
            assert len(receipts) == 1, receipts
            assert json.loads(receipts[0].read_text())["source"] == index
            artifact = receipts[0].parent / "bin/fixture-tool"
            assert artifact.read_text() == "#!/bin/sh\necho locked-origin\n"
            server.requests.clear()
            reused = fixture.run(root, ["--offline", "install"], extra)
            assert "already installed" in reused.stdout
            assert not server.requests, server.requests
            if index not in PUBLIC:
                fixture.put(root, "personal-cargo/config.toml", '[source.crates-io]\nreplace-with="other"\n[source.other]\nregistry="sparse+https://other.example.test/index/"\n')
                rejected = fixture.run(root, ["--offline", "install"], extra, success=False)
                assert "locked Cargo registry is not configured" in rejected.stderr
                assert artifact.is_file() and not server.requests


if __name__ == "__main__":
    for index in PUBLIC:
        case(index, "sparse+https://mirrors.tuna.tsinghua.edu.cn/crates.io-index/", True)
    private = "sparse+https://private.example.test/index/"
    for configured, allowed in [(None, False), ("sparse+https://other.example.test/index/", False), (private, True)]:
        case(private, configured, allowed)
    for index in ["sparse+https://index.crates.io/private/", "sparse+https://index.crates.io.example.test/"]:
        case(index, PUBLIC[0], False)
    print("7 Cargo lock-replay scenarios passed")
