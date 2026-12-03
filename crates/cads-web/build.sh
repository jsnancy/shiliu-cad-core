#!/usr/bin/env bash
# 构建 cads-web：wasm release 编译 → wasm-bindgen 生成 pkg/*.js + *.wasm → 打印体积。
# 用法: ./crates/cads-web/build.sh
set -euo pipefail
CRATE_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$CRATE_DIR/../.." && pwd)"
export PATH="$HOME/.cargo/bin:$PATH"

cd "$REPO_ROOT"
cargo build --release --target wasm32-unknown-unknown -p cads-web
wasm-bindgen --target web \
  --out-dir "$CRATE_DIR/pkg" --out-name cads_web \
  target/wasm32-unknown-unknown/release/cads_web.wasm

WASM="$CRATE_DIR/pkg/cads_web_bg.wasm"
printf 'wasm: %s bytes\n' "$(stat -f%z "$WASM")"
printf 'wasm gzip: %s bytes\n' "$(gzip -9 -c "$WASM" | wc -c | tr -d ' ')"
printf 'js:   %s bytes\n' "$(stat -f%z "$CRATE_DIR/pkg/cads_web.js")"
