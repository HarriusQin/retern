#!/bin/sh
# The patch is applied only to copies under target. The normal build keeps
# the registry versions and lockfile, including when both run in parallel.
set -eu
cd "$(dirname "$0")/../.."
mkdir -p target
lab=$(mktemp -d target/clock-repro.XXXXXXXX)
cp -R src scripts tests Cargo.lock "$lab/"
sed -e '/^default-run = /d' -e '/^\[\[bin\]\]/,/^$/d' -e 's/^name = "retern"$/name = "tern-clock-lab"/' Cargo.toml > "$lab/Cargo.toml"
cat >> "$lab/Cargo.toml" <<'TOML'

[lib]
name = "retern"

[patch.crates-io]
quinn = { path = "quinn" }
quinn-proto = { path = "quinn-proto" }
TOML
host=$(rustc -vV | sed -n 's/^host: //p')
cargo metadata --locked --offline --format-version 1 --filter-platform "$host" > "$lab/deps.json"
python3 - "$lab" <<'PY'
import json
import shutil
import sys
from pathlib import Path

lab = Path(sys.argv[1])
packages = json.loads((lab / "deps.json").read_text())["packages"]
for name, version in [("quinn", "0.11.12"), ("quinn-proto", "0.11.19")]:
    pkg, = [p for p in packages if p["name"] == name and p["version"] == version]
    shutil.copytree(Path(pkg["manifest_path"]).parent, lab / name)
(lab / "deps.json").unlink()
PY
cp experiments/clock/cadence.rs "$lab/src/"
mkdir "$lab/src/cadence"
cp experiments/clock/policy.rs experiments/clock/tests.rs "$lab/src/cadence/"
(
    cd "$lab"
    # Keep the tested per-path ACK_FREQUENCY + probe implementation, skip
    # the older application's ALPN, screen encoding and heuristic entirely.
    sed -n '/^--- a\/quinn\/src\/connection.rs$/,$p' ../../experiments/ack/adaptive.patch | patch -s -p1
    patch -s -p1 < ../../experiments/clock/native.patch
)
# Refresh only the throwaway lock for the path substitutions and lab name.
cargo metadata --offline --manifest-path "$lab/Cargo.toml" --format-version 1 --filter-platform "$host" > /dev/null
cargo test --release --locked --offline --manifest-path "$lab/Cargo.toml" --target-dir target
cargo build --bin tern-clock-lab --release --locked --offline --manifest-path "$lab/Cargo.toml" --target-dir target
cargo clippy --release --locked --offline --manifest-path "$lab/Cargo.toml" --target-dir target --all-targets -- -D warnings
printf 'LAB=%s\n' "$lab"
