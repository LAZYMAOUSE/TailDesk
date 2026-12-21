#!/usr/bin/env python3
"""產生 SideStore / AltStore 來源 JSON。

用法：python3 scripts/make_source.py <版本號，例如 0.1.0> <TailDesk.ipa 路徑> <輸出 json 路徑>

穩定連結（永遠指向最新 Release）：
https://github.com/LAZYMAOUSE/TailDesk/releases/latest/download/sidestore.json
"""
import datetime
import json
import os
import sys

REPO = "LAZYMAOUSE/TailDesk"
RAW = f"https://raw.githubusercontent.com/{REPO}/main"
ICON = f"{RAW}/ios/TailDesk/Assets.xcassets/AppIcon.appiconset/icon-1024.png"
TINT = "#3B82F6"


def main() -> None:
    version, ipa, out = sys.argv[1].lstrip("v"), sys.argv[2], sys.argv[3]
    size = os.path.getsize(ipa)
    today = datetime.date.today().isoformat()
    download = f"https://github.com/{REPO}/releases/download/v{version}/TailDesk.ipa"
    desc = (
        "透過 Tailscale 直連自己電腦的輕量遠端桌面。\n"
        "單指點擊、長按右鍵／拖曳、雙指滾輪 ⇄ 縮放一鍵切換、中文輸入、特殊鍵面板、Ctrl+Alt+Del。"
    )
    source = {
        "name": "TailDesk",
        "identifier": "com.taildesk.source",
        "subtitle": "Tailscale 遠端桌面",
        "description": desc,
        "iconURL": ICON,
        "website": f"https://github.com/{REPO}",
        "tintColor": TINT,
        "apps": [
            {
                "name": "TailDesk",
                "bundleIdentifier": "com.taildesk.app",
                "developerName": "LAZYMAOUSE",
                "subtitle": "透過 Tailscale 遠端控制你的電腦",
                "localizedDescription": desc,
                "iconURL": ICON,
                "tintColor": TINT,
                "category": "utilities",
                "screenshotURLs": [],
                # 新版格式
                "versions": [
                    {
                        "version": version,
                        "buildVersion": "10",
                        "date": today,
                        "localizedDescription": f"TailDesk v{version}",
                        "downloadURL": download,
                        "size": size,
                        "minOSVersion": "15.0",
                    }
                ],
                # 舊版 SideStore / AltStore 相容欄位
                "version": version,
                "versionDate": today,
                "versionDescription": f"TailDesk v{version}",
                "downloadURL": download,
                "size": size,
                "appPermissions": {
                    "entitlements": [],
                    "privacy": {
                        "NSLocalNetworkUsageDescription": "TailDesk 需要連線到你的電腦以進行遠端控制。"
                    },
                },
            }
        ],
        "news": [],
    }
    with open(out, "w", encoding="utf-8") as f:
        json.dump(source, f, ensure_ascii=False, indent=2)
    print(f"wrote {out}: v{version}, {size} bytes")


if __name__ == "__main__":
    main()
