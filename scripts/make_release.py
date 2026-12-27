"""生成自动更新所需产物：latest.json（GitHub 与 Cloudflare Pages 两套下载地址）与签名校验文件。

用法（在仓库根目录）：
  python scripts/make_release.py --notes-file RELEASE_NOTES.md --out dist-release
"""
import argparse
import json
import shutil
import sys
from datetime import datetime, timezone
from pathlib import Path

RELEASES_REPO = "ChrisLeeAreemm/PHPDevo"
PAGES_BASE = "https://phpdevo-releases.pages.dev"


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--version", default="")
    ap.add_argument("--notes-file", default="")
    ap.add_argument("--notes", default="")
    ap.add_argument("--out", default="dist-release")
    args = ap.parse_args()

    root = Path(__file__).resolve().parent.parent
    conf = json.loads((root / "src-tauri" / "tauri.conf.json").read_text(encoding="utf-8"))
    version = (args.version or conf["version"]).lstrip("v")
    bundle = root / "src-tauri" / "target" / "release" / "bundle" / "nsis"
    exe_name = f"PHPDevo_{version}_x64-setup.exe"
    exe = bundle / exe_name
    sig = bundle / (exe_name + ".sig")
    if not exe.is_file():
        sys.exit(f"找不到安装包：{exe}")
    if not sig.is_file():
        sys.exit(f"找不到签名文件：{sig}\n请确认已设置 TAURI_SIGNING_PRIVATE_KEY 并开启 bundle.createUpdaterArtifacts")
    signature = sig.read_text(encoding="utf-8").strip()
    if not signature:
        sys.exit("签名文件为空")

    notes = args.notes
    if args.notes_file and Path(args.notes_file).is_file():
        notes = Path(args.notes_file).read_text(encoding="utf-8")
    notes = (notes or f"PHPDevo v{version}").strip()

    pub_date = datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
    out = (root / args.out).resolve()
    pages_dir = out / "pages"
    gh_dir = out / "github"
    shutil.rmtree(out, ignore_errors=True)
    pages_dir.mkdir(parents=True)
    gh_dir.mkdir(parents=True)

    def manifest(url: str):
        return {
            "version": version,
            "notes": notes,
            "pub_date": pub_date,
            "platforms": {"windows-x86_64": {"signature": signature, "url": url}},
        }

    shutil.copy2(exe, pages_dir / exe_name)
    shutil.copy2(sig, pages_dir / (exe_name + ".sig"))
    (pages_dir / "latest.json").write_text(
        json.dumps(manifest(f"{PAGES_BASE}/{exe_name}"), ensure_ascii=False, indent=2),
        encoding="utf-8",
    )
    gh_url = f"https://github.com/{RELEASES_REPO}/releases/download/v{version}/{exe_name}"
    (gh_dir / "latest.json").write_text(
        json.dumps(manifest(gh_url), ensure_ascii=False, indent=2), encoding="utf-8"
    )
    (out / "RELEASE_NOTES.md").write_text(notes + "\n", encoding="utf-8")
    print(f"v{version} -> {out}")
    print(f"pages latest.json: {pages_dir / 'latest.json'}")
    print(f"github latest.json: {gh_dir / 'latest.json'}")
    print(f"exe sha256:", end=" ")
    import hashlib
    print(hashlib.sha256(exe.read_bytes()).hexdigest())


if __name__ == "__main__":
    main()
