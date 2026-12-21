#!/usr/bin/env python3
"""由 iOS App 圖示產生 Windows 用的圓角圖示：assets/icon.ico、assets/icon-256.png（需要 Pillow）。"""
from pathlib import Path

from PIL import Image, ImageDraw

ROOT = Path(__file__).resolve().parent.parent
SRC = ROOT / "ios/TailDesk/Assets.xcassets/AppIcon.appiconset/icon-1024.png"
SIZES = [16, 20, 24, 32, 40, 48, 64, 128, 256]

img = Image.open(SRC).convert("RGB")
img = img.crop((4, 4, 1020, 1020)).resize((1024, 1024), Image.LANCZOS)  # 去掉最外圈的淺色邊
mask = Image.new("L", (4096, 4096), 0)
ImageDraw.Draw(mask).rounded_rectangle((0, 0, 4095, 4095), radius=896, fill=255)  # 圓角比例同 web/icon.svg
img.putalpha(mask.resize((1024, 1024), Image.LANCZOS))

out = ROOT / "assets"
out.mkdir(exist_ok=True)
frames = [img.resize((s, s), Image.LANCZOS) for s in SIZES]
frames[-1].save(out / "icon.ico", sizes=[(s, s) for s in SIZES], append_images=frames[:-1])
frames[-1].save(out / "icon-256.png", optimize=True)
print("ok", sorted(Image.open(out / "icon.ico").info["sizes"]))
