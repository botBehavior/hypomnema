#!/bin/sh
# Build hypomnema. Topcoat bundles desk.js and styles.css in a separate step, and
# `cargo build` alone leaves the old bundle in place, silently. Always build with this.
set -e
cd "$(dirname "$0")"
cargo build --release
topcoat asset bundle --release
