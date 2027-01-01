#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")/.."
cargo build --quiet --release --manifest-path bindgen/Cargo.toml
output=$(mktemp -d)
bindgen/target/release/uniffi-bindgen generate src:nanocode-swift --language swift --no-format --out-dir "$output"
cp "$output/nanocode_swift.swift" Sources/NanocodeAppHost/nanocode_swift.swift
cp "$output/nanocode_swiftFFI.h" include/nanocode_swiftFFI.h
rm -rf "$output"
