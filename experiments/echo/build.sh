#!/bin/sh
# Keep the experimental ALPN in a separate executable and disposable source tree.
set -eu
cd "$(dirname "$0")/../.."
mkdir -p target
lab=$(mktemp -d target/echo-repro.XXXXXXXX)
cp -R src scripts Cargo.lock "$lab/"
cp experiments/echo/masks.py "$lab/scripts/"
# Give this temporary package its own Cargo fingerprint. A shared target
# can otherwise reuse an earlier scratch directory's binary and tests.
sed -e '/^default-run = /d' -e '/^\[\[bin\]\]/,/^$/d' -e 's/^name = "retern"$/name = "tern-echo-lab"/' \
    -e '/^version = /s/"$/-repro'"${lab##*.}"'"/' Cargo.toml > "$lab/Cargo.toml"
printf '\nretern = { path = "../.." }\n' >> "$lab/Cargo.toml"
# The library is consumed by path from the original project.
rm "$lab/src/lib.rs"
(cd "$lab" && patch -s -p1 < ../../experiments/echo/echo.patch)
cargo test --offline --release --manifest-path "$lab/Cargo.toml" --target-dir target
cargo build --locked --offline --release --manifest-path "$lab/Cargo.toml" --target-dir target
printf 'LAB=%s\n' "$lab"
