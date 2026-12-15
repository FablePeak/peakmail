#!/bin/sh
# Builds Spool and packs it for other people's Linux machines:
#
#   target/spool-linux-<x86_64|aarch64>.tar.gz
#
# Run by .github/workflows/release-linux.yml. Where it is built matters: the
# binary needs at least the glibc it was linked against, so a release is built
# on an old distribution (Ubuntu 22.04) and then runs on newer ones.
set -eu

cd "$(dirname "$0")/.."
id=com.joedesigns.spool
name=spool-linux-$(uname -m)
out=target/$name

cargo build --release --locked -p spool

rm -rf "$out"
mkdir -p "$out"
strip -o "$out/spool" target/release/spool
cp crates/app/icons/spool.png "$out/$id.png"
cp "packaging/linux/$id.desktop" LICENSE "$out/"
tar -C target -czf "target/$name.tar.gz" "$name"
echo "target/$name.tar.gz"
