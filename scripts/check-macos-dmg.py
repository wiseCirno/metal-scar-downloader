"""Check the shipped Apple Silicon app before running native host tests."""
import json
from pathlib import Path
import plistlib
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]


def require_arm64(binary):
    arch = subprocess.check_output(["lipo", "-archs", binary], text=True).strip()
    if arch != "arm64":
        raise ValueError(f"Expected arm64 in {binary}, found {arch!r}")


def verify(dmg):
    resources = ROOT / "src/resources"
    version = json.loads((ROOT / "package.json").read_text(encoding="utf-8"))["version"]
    require_arm64(resources / "netease-api/bin/node")
    subprocess.run(["hdiutil", "verify", dmg], check=True)
    with tempfile.TemporaryDirectory(prefix="msr-dmg-") as mount:
        subprocess.run(["hdiutil", "attach", "-readonly", "-nobrowse", "-noautoopen",
                        "-mountpoint", mount, dmg], check=True)
        try:
            app, = Path(mount).glob("*.app")
            contents = app / "Contents"
            info = plistlib.loads((contents / "Info.plist").read_bytes())
            if info["CFBundleShortVersionString"] != version:
                raise ValueError("DMG application version does not match the release")
            binary = contents / "MacOS" / info["CFBundleExecutable"]
            require_arm64(binary)
            payload = (resources / "netease-runtime.bin").read_bytes()
            if not payload or binary.read_bytes().count(payload) != 1:
                raise ValueError("Expected exactly one copy of the ARM64 runtime in the app")
            print(f"Verified DMG: {app.name} {version} arm64, embedded runtime {len(payload)} bytes")
        finally:
            subprocess.run(["hdiutil", "detach", mount], check=True)


if __name__ == "__main__":
    image, = sys.argv[1:]
    verify(Path(image).resolve(strict=True))
