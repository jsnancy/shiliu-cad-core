#!/usr/bin/env bash
# 8 张 DWG 逐张过「十六 CAD」view 页（dark 主题），做 worker 化后的整图验收：
#   - 每张截图存 $OUT/<label>.png，单图明细存 $OUT/<label>.json（loadMs/首帧/长任务/峰值内存）
#   - 汇总成 $OUT/summary.json，并打印一张表
#
# 用法：tools/worker-batch.sh [BASE_URL] [OUT_DIR]
#   默认 BASE_URL=http://127.0.0.1:8099/shiliu-cad/view，OUT_DIR=/tmp/wasm-worker
# 前置：tools/serve.py 在 8099 跑着（插件同款路由），dist 已 pack-dist.sh 过。
set -euo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$HERE/.." && pwd)"
BASE="${1:-http://127.0.0.1:8099/shiliu-cad/view}"
OUT="${2:-/tmp/wasm-worker}"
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

for i in "${!LABELS[@]}"; do
  label="${LABELS[$i]}"
  file="${FILES[$i]}"
  enc="$(python3 -c 'import sys,urllib.parse;print(urllib.parse.quote(sys.argv[1]))' "$file")"
  echo "== [$label] $file"
  node "$ROOT/tools/worker-verify.mjs" "$BASE?theme=dark&src=user:$enc" "$label" --out="$OUT" \
    || echo "== [$label] 验收脚本返回非零（详见 $OUT/$label.json）"
done

python3 - "$OUT" <<'PY'
import json, os, sys
out = sys.argv[1]
labels = ["D", "ES", "M", "N", "DG9", "cityD", "CZ", "ST"]
rows = []
for label in labels:
    path = os.path.join(out, f"{label}.json")
    if not os.path.exists(path):
        rows.append({"label": label, "error": "缺结果"})
        continue
    d = json.load(open(path, encoding="utf-8"))
    pr = d.get("probe") or {}
    st = d.get("stats") or {}
    load = (st.get("load") or {})
    rows.append({
        "label": label,
        "worker": load.get("worker"),
        "readyAtMs": round(pr.get("readyAt") or 0),
        "loadMs": round(st.get("loadMs") or 0),
        "workerMs": round(load.get("workerMs") or 0),
        "uploadMs": round(load.get("uploadMs") or 0),
        "longtaskCount": pr.get("longtaskCount"),
        "longtaskMaxMs": round(pr.get("longtaskMaxMs") or 0),
        "framesDuringLoad": pr.get("framesDuringLoad"),
        "maxGapMs": round(pr.get("maxGapMs") or 0),
        "segs": st.get("segs"),
        "texts": st.get("texts"),
        "fills": st.get("fills"),
        "chunks": st.get("chunks"),
        "mainPeakMB": round((((st.get("dwg") or {}).get("mem") or {}).get("uploadPeak") or 0) / 1048576),
        "workerPeakMB": round(((load.get("parse") or {}).get("memPeak") or 0) / 1048576),
        "png": os.path.join(out, f"{label}.png"),
    })
json.dump(rows, open(os.path.join(out, "summary.json"), "w", encoding="utf-8"), ensure_ascii=False, indent=2)
head = f'{"图":<4}{"worker":<7}{"首帧ms":>7}{"loadMs":>7}{"workerMs":>9}{"上传ms":>7}{"长任务":>7}{"最长ms":>7}{"帧数":>5}{"段数":>10}{"文字":>7}{"填充":>6}{"主峰值MB":>9}{"worker峰值MB":>12}'
print(head)
print("-" * len(head))
for r in rows:
    if "error" in r:
        print(f'{r["label"]:<4}{r["error"]}')
        continue
    print(f'{r["label"]:<6}{str(r["worker"]):<7}{r["readyAtMs"]:>7}{r["loadMs"]:>7}{r["workerMs"]:>9}{r["uploadMs"]:>7}{r["longtaskCount"]:>7}{r["longtaskMaxMs"]:>7}{r["framesDuringLoad"]:>5}{r["segs"]:>10}{r["texts"]:>7}{r["fills"]:>6}{r["mainPeakMB"]:>9}{r["workerPeakMB"]:>12}')
print("SUMMARY", os.path.join(out, "summary.json"))
PY
