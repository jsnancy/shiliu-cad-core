#!/usr/bin/env bash
# 把 cads-web 打包成「十六 CAD 预览」插件可直接挂载的 dist/（平铺文件，无子目录）。
#
# 产物（插件 distDir 只接受平铺文件）：
#   manifest.json     版本/加载器契约（loader=mount.js，wasm=cads_web_bg.wasm，无 exec）
#   mount.js          插件契约入口：mount(host, base, {config, doc})
#   cads_web.js       wasm-bindgen glue（ESM，target=web）
#   cads_web_bg.wasm  渲染核
#   parse-worker.js   DWG 解析/展开/分块的 module worker（主线程只做 GPU 上传）
#   sample.dwg        无 __shiliuCadDWG / config.src 时的内置示例（AC-02-D_t8.dwg，插件「示例图纸」）
#
# 用法：
#   tools/pack-dist.sh               # 先 build.sh（cargo + wasm-bindgen），再打包
#   tools/pack-dist.sh --no-build    # 复用现有 pkg/，只重新组装 dist（迭代时用）
#   tools/pack-dist.sh --out=DIR     # 输出到别处（默认 <crate>/dist）
#
# 内置示例（sample.dwg）：默认取 $CADS_WEB_SAMPLE_DWG，未设置时用
# $HOME/示例文件/AC-02-D_t8.dwg（6.2MB，343 万段，随 npm 包分发）。
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$HERE/.." && pwd)"
PKG="$ROOT/pkg"
DIST="$ROOT/dist"
DO_BUILD=1

for arg in "$@"; do
  case "$arg" in
    --no-build) DO_BUILD=0 ;;
    --out=*) DIST="${arg#--out=}" ;;
    -h|--help) sed -n '2,20p' "${BASH_SOURCE[0]}"; exit 0 ;;
    *) echo "pack-dist: 未知参数 $arg" >&2; exit 2 ;;
  esac
done

if [ "$DO_BUILD" = 1 ]; then
  "$ROOT/build.sh"
fi

for f in cads_web.js cads_web_bg.wasm; do
  if [ ! -f "$PKG/$f" ]; then
    echo "pack-dist: 缺少 pkg/$f，先跑 build.sh（或去掉 --no-build）" >&2
    exit 1
  fi
done
for f in mount.js parse-worker.js; do
  if [ ! -f "$ROOT/$f" ]; then
    echo "pack-dist: 缺少 $ROOT/$f" >&2
    exit 1
  fi
done
SAMPLE_DWG="${CADS_WEB_SAMPLE_DWG:-$HOME/示例文件/AC-02-D_t8.dwg}"
if [ ! -f "$SAMPLE_DWG" ]; then
  echo "pack-dist: 缺少内置示例 $SAMPLE_DWG（可用 CADS_WEB_SAMPLE_DWG 指定）" >&2
  exit 1
fi

mkdir -p "$DIST"
# dist 是纯产物目录：每次重建，避免旧版本文件残留（插件会把目录里所有文件都注册成路由）
find "$DIST" -mindepth 1 -maxdepth 1 -exec rm -rf {} +

cp "$PKG/cads_web.js" "$DIST/cads_web.js"
cp "$PKG/cads_web_bg.wasm" "$DIST/cads_web_bg.wasm"
cp "$ROOT/mount.js" "$DIST/mount.js"
cp "$ROOT/parse-worker.js" "$DIST/parse-worker.js"
cp "$SAMPLE_DWG" "$DIST/sample.dwg"
chmod 0644 "$DIST"/* 2>/dev/null || true

WASM_SIZE="$(wc -c < "$DIST/cads_web_bg.wasm" | tr -d ' ')"
JS_SIZE="$(wc -c < "$DIST/cads_web.js" | tr -d ' ')"

cat > "$DIST/manifest.json" <<JSON
{
  "name": "shiliu-cad-core",
  "version": "${VERSION:-0.2.5}",
  "release": true,
  "kernel": "cads-rs (Rust/WASM)",
  "loader": "mount.js",
  "wasm": "cads_web_bg.wasm",
  "wasmSize": $WASM_SIZE,
  "glue": "cads_web.js",
  "glueSize": $JS_SIZE,
  "worker": "parse-worker.js",
  "sample": "sample.dwg",
  "backend": "auto"
}
JSON

# 自检：文件必须平铺，契约字段齐全，wasmSize 与实际一致
python3 - "$DIST" "$WASM_SIZE" <<'PY'
import json, os, sys
root, wasm_size = sys.argv[1], int(sys.argv[2])
cfg = json.load(open(os.path.join(root, "manifest.json"), encoding="utf-8"))
for key in ("version", "release", "loader", "wasm"):
    assert key in cfg, f"manifest.json 缺字段 {key}"
assert cfg["wasmSize"] == wasm_size == os.path.getsize(os.path.join(root, cfg["wasm"])), "wasmSize 不一致"
assert "exec" not in cfg, "manifest.json 不应带 exec（参考实现是纯 wasm loader）"
for key in ("loader", "wasm", "worker", "sample"):
    assert os.path.isfile(os.path.join(root, cfg[key])), f"manifest.json 指向的文件缺失：{cfg[key]}"
for name in os.listdir(root):
    assert os.path.isfile(os.path.join(root, name)), f"dist 不允许子目录：{name}"
print("pack-dist: manifest.json / mount.js / wasm 契约自检通过")
PY

echo "pack-dist: $DIST"
ls -l "$DIST"
echo
echo "接入 DSH（插件零改动）："
echo "  SHILIU_CAD_DIST=\"$DIST\" pnpm run web"
echo "  或在 profile 配置里设 shiliu-cad-preview.distDir=\"$DIST\""
