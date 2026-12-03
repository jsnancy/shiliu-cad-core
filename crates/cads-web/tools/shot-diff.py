#!/usr/bin/env python3
"""逐像素比较两张截图（等尺寸），打印差异统计。

用法：tools/shot-diff.py <a.png> <b.png> [阈值=8]
退出码：0 相同/在阈值内（差异像素占比 < 0.05%）；1 差异明显；2 尺寸/文件不一致。

优先用 Pillow（DSH 运行时自带）；没装 Pillow 时退化成「字节相同即通过」。
"""
import sys

THRESH_FRAC = 0.0005  # 0.05% 像素允许有差异（抗锯齿噪声）


def main() -> int:
    if len(sys.argv) < 3:
        print(__doc__)
        return 2
    a_path, b_path = sys.argv[1], sys.argv[2]
    threshold = int(sys.argv[3]) if len(sys.argv) > 3 else 8
    try:
        from PIL import Image
        import numpy as np
    except Exception:
        same = open(a_path, "rb").read() == open(b_path, "rb").read()
        print(f"未装 Pillow，按字节比较：{'相同' if same else '不同'}")
        return 0 if same else 1
    a = Image.open(a_path).convert("RGB")
    b = Image.open(b_path).convert("RGB")
    if a.size != b.size:
        print(f"尺寸不同：{a_path} {a.size} vs {b_path} {b.size}")
        return 2
    da = np.asarray(a).astype(np.int16)
    db = np.asarray(b).astype(np.int16)
    diff = np.abs(da - db)
    frac = float((diff.max(axis=2) > threshold).mean())
    print(f"尺寸 {a.size}  阈值>{threshold} 的差异像素 {frac * 100:.4f}%  "
          f"平均差 {diff.mean():.3f}  最大差 {int(diff.max())}")
    if frac > THRESH_FRAC:
        print(f"判定：不一致（>{THRESH_FRAC * 100:.2f}%）")
        return 1
    print("判定：一致")
    return 0


if __name__ == "__main__":
    sys.exit(main())
