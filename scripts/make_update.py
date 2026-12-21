#!/usr/bin/env python3
"""產生 Windows 版自動更新用的 update.json（版本號、檔案大小、SHA-256）。

用法：python3 scripts/make_update.py <版本號，例如 v0.1.0> <放 exe 的資料夾>
"""
import hashlib
import json
import re
import sys
from pathlib import Path

NAMES = ["taildesk-host.exe", "taildesk-viewer.exe"]


def main() -> None:
    version, folder = sys.argv[1].lstrip("v"), Path(sys.argv[2])
    cargo = (Path(__file__).resolve().parent.parent / "Cargo.toml").read_text(encoding="utf-8")
    built = re.search(r'^version = "(.+?)"', cargo, re.M).group(1)
    if built != version:
        # 否則已更新的電腦會一直以為還有新版
        sys.exit(f"標籤 v{version} 與 Cargo.toml 的版本 {built} 不同")
    files = {}
    for name in NAMES:
        data = (folder / name).read_bytes()
        files[name] = {"size": len(data), "sha256": hashlib.sha256(data).hexdigest()}
    out = folder / "update.json"
    out.write_text(json.dumps({"version": version, "files": files}, indent=2), encoding="utf-8")
    print(out.read_text(encoding="utf-8"))


if __name__ == "__main__":
    main()
