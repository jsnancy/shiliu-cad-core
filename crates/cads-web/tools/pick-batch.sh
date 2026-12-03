#!/usr/bin/env bash
# 8 张 DWG 逐张过「点击选择（pick + 高亮）」验收（dark 主题）：
#   - 每张截图存 $OUT/<label>-*.png，明细存 $OUT/<label>-pick-result.json
#   - 汇总成 $OUT/summary.json，并打印一张表（pickMs / 帧时间 / 是否通过）
#
# 用法：tools/pick-batch.sh [BASE_URL] [OUT_DIR]
#   默认 BASE_URL=http://127.0.0.1:8099/shiliu-cad/view，OUT_DIR=/tmp/pick
# 前置：tools/serve.py 在 8099 跑着（插件同款路由），dist 已 pack-dist.sh 过。
set -euo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$HERE/.." && pwd)"
BASE="${1:-http://127.0.0.1:8099/shiliu-cad/view}"
OUT="${2:-/tmp/pick}"
mkdir -p "$OUT"

LABELS=(D ES M N DG9 cityD CZ ST)
FILES=(
  "AC-02-D_t8.dwg"
  "AC-02-ES_t8.dwg"
  "AC-02-M_t8.dwg"
  "AC-02-N_t8.dwg"
  "DG9洞门加固4种布桩.dwg"
  "cityD-ics.dwg"
  "cityC-plan.dwg"
  "station-out.dwg"
)

rc=0
for i in "${!LABELS[@]}"; do
  label="${LABELS[$i]}"
  file="${FILES[$i]}"
  enc="$(python3 -c 'import sys,urllib.parse;print(urllib.parse.quote(sys.argv[1]))' "$file")"
  echo "== [$label] $file"
  node "$ROOT/tools/pick-verify.mjs" "$BASE?theme=dark&src=user:$enc" "$OUT" "$label" \
    || { echo "== [$label] 验收脚本返回非零（详见 $OUT/$label-pick-result.json）"; rc=1; }
done

python3 - "$OUT" <<'PY'
import json, os, sys
out = sys.argv[1]
labels = ["D", "ES", "M", "N", "DG9", "cityD", "CZ", "ST"]
rows = []
for label in labels:
    path = os.path.join(out, f"{label}-pick-result.json")
    if not os.path.exists(path):
        rows.append({"label": label, "ok": False, "error": "缺结果"})
        continue
    d = json.load(open(path, encoding="utf-8"))
    pb = d.get("pickBench") or {}
    fb = d.get("frameBench") or {}
    on = fb.get("on") or {}
    off = fb.get("off") or {}
    rows.append({
        "label": label,
        "ok": d.get("ok"),
        "failed": d.get("failed"),
        "segs": (d.get("initial") or {}).get("segs"),
        "pickSrc": (d.get("initial") or {}).get("pickSrc"),
        "pickMsDenseP50": round((pb.get("dense") or {}).get("wasmP50") or 0, 3),
        "pickMsDenseP95": round((pb.get("dense") or {}).get("wasmP95") or 0, 3),
        "pickMsScanP95": round((pb.get("scan") or {}).get("wasmP95") or 0, 3),
        "scanClicks": (pb.get("scan") or {}).get("n"),
        "scannedMax": (pb.get("scan") or {}).get("scannedMax"),
        "pickJsP95": round(max((pb.get("dense") or {}).get("jsP95") or 0,
                               (pb.get("scan") or {}).get("jsP95") or 0), 3),
        "frameCpuP95Off": round(off.get("cpuP95") or 0, 3),
        "frameCpuP95On": round(on.get("cpuP95") or 0, 3),
        "rafP95On": round(on.get("rafP95") or 0, 3),
        "selectedOn": on.get("selected"),
    })
summary = {r["label"]: r for r in rows}
json.dump(summary, open(os.path.join(out, "summary.json"), "w", encoding="utf-8"),
          ensure_ascii=False, indent=2)
hdr = f'{"label":6}{"ok":4}{"pickMs dense(p50/p95)":24}{"scan p95":10}{"jsP95":8}{"scannedMax":12}{"cpuP95 off/on":16}{"rafP95":8}'
print(hdr)
for r in rows:
    if r.get("error"):
        print(f'{r["label"]:6}✗   {r["error"]}')
        continue
    print(f'{r["label"]:6}{"✓" if r["ok"] else "✗":4}'
          f'{r["pickMsDenseP50"]:>7} / {r["pickMsDenseP95"]:<12}   '
          f'{r["pickMsScanP95"]:>6}    {r["pickJsP95"]:>5}   {str(r["scannedMax"]):>8}     '
          f'{r["frameCpuP95Off"]:>6} / {r["frameCpuP95On"]:<6}   {r["rafP95On"]:>6}')
bad = [r["label"] for r in rows if not r.get("ok")]
print("\n全部通过" if not bad else f"\n未通过: {bad}")
sys.exit(0 if not bad else 1)
PY

exit $rc
