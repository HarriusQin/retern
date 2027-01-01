#!/bin/sh
# Rebuild the two pre-tuning controls without replacing the regular executable.
set -eu
cd "$(dirname "$0")/../.."
out=${PILOT_OUT:-target/next}
mkdir -p target/next "$out"
for mode in pilot tail; do
    lab=$(mktemp -d "target/next/$mode.XXXXXXXX")
    cp -R src Cargo.lock "$lab/"
    sed -e '/^default-run = /d' -e '/^\[\[bin\]\]/,/^$/d' -e "s/^name = \"retern\"$/name = \"tern-$mode\"/" Cargo.toml > "$lab/Cargo.toml"
    printf '\n[lib]\nname = "retern"\n' >> "$lab/Cargo.toml"
    (cd "$lab" && patch -s -p1 < "../../../experiments/next/$mode.patch")
    cargo build --offline --release --manifest-path "$lab/Cargo.toml" --target-dir target --bin "tern-$mode"
    cp "target/release/tern-$mode" "$out/tern-$mode"
done
