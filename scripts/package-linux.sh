#!/bin/sh
# Builds PeakMail and packs it for other people's Linux machines:
#
#   target/peakmail-linux-<x86_64|aarch64>.tar.gz
#
# Run by .github/workflows/release-linux.yml. Where it is built matters: the
# binary needs at least the glibc it was linked against, so a release is built
# on an old distribution (Ubuntu 22.04) and then runs on newer ones.
set -eu

cd "$(dirname "$0")/.."
id=com.fablepeak.peakmail
name=peakmail-linux-$(uname -m)
out=target/$name

# With its own OpenSSL: Arch is on 4 while Debian and Fedora are on 3, and a
# binary linked to one does not start beside the other.
cargo build --release --locked -p peakmail --features static-openssl

rm -rf "$out"
mkdir -p "$out"
strip -o "$out/peakmail" target/release/peakmail
cp crates/app/icons/peakmail.png "$out/$id.png"
cp "packaging/linux/$id.desktop" LICENSE "$out/"
tar -C target -czf "target/$name.tar.gz" "$name"
echo "target/$name.tar.gz"
