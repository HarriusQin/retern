#!/bin/sh
# Build only the isolated RTT sampling binary. Leave the original project,
# lock file, installed commands and Cargo registry sources unchanged.
set -eu
cd "$(dirname "$0")/../.."
mkdir -p target
lab=$(mktemp -d target/rtt-repro.XXXXXXXX)
cp -R src scripts Cargo.lock "$lab/"
rm "$lab/src/lib.rs"
sed -e '/^default-run = /d' -e '/^\[\[bin\]\]/,/^$/d' -e 's/^name = "retern"$/name = "tern-ack-lab"/' Cargo.toml > "$lab/Cargo.toml"
cat >> "$lab/Cargo.toml" <<'TOML'

retern = { path = "../.." }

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
cp experiments/ack/cadence.rs "$lab/src/"
sed 's/tern-echo-lab/tern-ack-lab/g' experiments/echo/masks.py > "$lab/scripts/masks.py"
(
    cd "$lab"
    patch -s -p1 < ../../experiments/echo/echo.patch
    patch -s -p1 < ../../experiments/ack/adaptive.patch
    patch -s -p1 < ../../experiments/rtt/sampling.patch
    cp ../../experiments/rtt/sampling.rs src/
    cp ../../experiments/rtt/sampling.rs quinn-proto/src/tests/
)
cargo test --offline --release --manifest-path "$lab/Cargo.toml" --target-dir target
cargo build --locked --offline --release --manifest-path "$lab/Cargo.toml" --target-dir target
cargo clippy --locked --offline --release --manifest-path "$lab/Cargo.toml" --target-dir target --all-targets -- -D warnings
printf 'LAB=%s\n' "$lab"
