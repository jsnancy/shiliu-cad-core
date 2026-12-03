#!/usr/bin/env python3
"""截图级校验：点击后选中高亮是否真的画在了被选中的段上。

用法：tools/pick-pixels.py [RESULT_DIR]
读 <dir>/<label>-pick-result.json 里的 h1/h2、相机与段端点 a/b，
把段端点投影回屏幕，在「段屏幕包围盒 + 6px」内统计高亮像素：

  高亮本体 HIGHLIGHT_COLOR = 0xFFFFD400 → (255,212,0)，取 |r-255|≤10 |g-212|≤10 b≤32
  青色光晕 HIGHLIGHT_HALO  = 0x44E6FFFF → alpha 0x44 over 深色底 ≈ (70,77,78)，取 50..95/60..120/60..120

判据：单击截图里该段附近的高亮本体像素 ≥10，且 initial 截图的同一块区域里 <3
（图纸本身可能是黄线，但那是 255,255,0，与 255,212,0 可区分）。多选截图里 h2 的段同样成立。
"""
import json
import os
import sys

from PIL import Image

LABELS = ["D", "ES", "M", "N", "DG9", "cityD", "CZ", "ST"]
PAD = 6
CORE_MIN = 10
HALO_MIN = 20


def project(cam, wx, wy):
    """世界 → 屏幕设备像素：与 shader 的 screen() 同一公式（viewport 在 camera.viewport 里）。"""
    cx, cy = cam["center"]
    scale = cam["scale"]
    vp = cam.get("viewport")
    if isinstance(vp, (list, tuple)):
        W, H = float(vp[0]), float(vp[1])
    else:
        W, H = float(vp["width"]), float(vp["height"])
    return ((wx - cx) * scale + W / 2.0, H / 2.0 - (wy - cy) * scale)


def bbox_of(a, b, pad):
    x0 = int(min(a[0], b[0]) - pad)
    x1 = int(max(a[0], b[0]) + pad) + 1
    y0 = int(min(a[1], b[1]) - pad)
    y1 = int(max(a[1], b[1]) + pad) + 1
    return x0, y0, x1, y1


def is_core(p):
    r, g, b = p
    return abs(r - 255) <= 10 and abs(g - 212) <= 10 and b <= 32


def is_halo(p):
    r, g, b = p
    return 50 <= r <= 95 and 60 <= g <= 120 and 60 <= b <= 120 and abs(g - b) < 28


def count(im, box):
    px = im.load()
    core = halo = 0
    x0, y0, x1, y1 = box
    for y in range(max(0, y0), min(im.height, y1)):
        for x in range(max(0, x0), min(im.width, x1)):
            p = px[x, y]
            if is_core(p):
                core += 1
            elif is_halo(p):
                halo += 1
    return core, halo


def check_one(d, shot_path, initial, cam, hit, label, tag):
    """对一段命中：投影 a/b → 屏幕包围盒 → 统计高亮像素（截图 vs initial）。"""
    if not hit or "a" not in hit or "b" not in hit:
        return None
    a = project(cam, *hit["a"])
    b = project(cam, *hit["b"])
    box = bbox_of(a, b, PAD)
    if not os.path.exists(shot_path):
        return {"tag": tag, "error": f"缺截图 {shot_path}"}
    shot = Image.open(shot_path).convert("RGB")
    core_on, halo_on = count(shot, box)
    core_off, halo_off = count(initial, box)
    ok = core_on >= CORE_MIN and core_off < 3 and halo_on >= HALO_MIN
    return {
        "tag": tag,
        "screen": {"a": [round(a[0], 1), round(a[1], 1)], "b": [round(b[0], 1), round(b[1], 1)]},
        "box": box,
        "core": [core_off, core_on],
        "halo": [halo_off, halo_on],
        "ok": ok,
        "shot": shot_path,
    }


def main():
    out = sys.argv[1] if len(sys.argv) > 1 else "/tmp/pick"
    rows = []
    for label in LABELS:
        res_path = os.path.join(out, f"{label}-pick-result.json")
        if not os.path.exists(res_path):
            rows.append({"label": label, "ok": False, "error": "缺结果 json"})
            continue
        d = json.load(open(res_path, encoding="utf-8"))
        initial_stats = d.get("initial") or {}
        cam = initial_stats.get("camera")
        probe = d.get("probe") or {}
        row = {"label": label, "ok": True, "shots": {}}
        if not (cam and cam.get("viewport")):
            rows.append({"label": label, "ok": False, "error": "缺相机/视口"})
            continue
        initial = Image.open(os.path.join(out, f"{label}-initial.png")).convert("RGB")
        single = check_one(d, os.path.join(out, f"{label}-pick-single.png"), initial, cam,
                           probe.get("h1"), label, "h1")
        multi = check_one(d, os.path.join(out, f"{label}-pick-multi.png"), initial, cam,
                          probe.get("h2"), label, "h2")
        for item in (single, multi):
            if item is None:
                row["ok"] = False
                row.setdefault("errors", []).append("命中缺 a/b 端点")
                continue
            row["shots"][item["tag"]] = item
            row["ok"] = row["ok"] and bool(item["ok"]) and "error" not in item
            if item.get("error"):
                row["ok"] = False
                row.setdefault("errors", []).append(item["error"])
        rows.append(row)

    json.dump(rows, open(os.path.join(out, "pixels.json"), "w", encoding="utf-8"),
              ensure_ascii=False, indent=2)
    print(f'{"label":6}{"h1 core init→click":22}{"h1 halo":14}{"h2 core init→click":22}ok')
    for r in rows:
        if r.get("error"):
            print(f'{r["label"]:6}{r["error"]}')
            continue
        s = r["shots"].get("h1") or {}
        m = r["shots"].get("h2") or {}
        sc = s.get("core", [0, 0])
        sh = s.get("halo", [0, 0])
        mc = m.get("core", [0, 0])
        print(f'{r["label"]:6}{sc[0]:>6} → {sc[1]:<10}'
              f'{sh[0]:>4} → {sh[1]:<6}'
              f'{mc[0]:>8} → {mc[1]:<10}{"✓" if r["ok"] else "✗"}')
    bad = [r["label"] for r in rows if not r.get("ok")]
    print("\n全部通过：选中段都被高亮（initial 里没有高亮色）" if not bad else f"\n未通过: {bad}")
    return 0 if not bad else 1


if __name__ == "__main__":
    sys.exit(main())
