"""Prepare Iggy's native Windows build dependency on an ephemeral benchmark runner."""
import os
import subprocess
import tempfile
from pathlib import Path


def prepare():
    revision = "9eec002df1cd109f8f104cd966a763daf9751489"
    triplet = "x64-windows-static-md"
    root = Path(os.environ.get("VCPKG_INSTALLATION_ROOT", r"C:\vcpkg"))
    if (root / ".git").is_dir():
        head = subprocess.check_output(["git", "-C", root, "rev-parse", "HEAD"], text=True, timeout=10).strip()
    else:
        head = ""
    if head != revision or not (root / "vcpkg.exe").is_file():
        root = Path(tempfile.mkdtemp(prefix="hwloc-vcpkg-"))
        subprocess.run(["git", "init", "-q", root], check=True, timeout=10)
        subprocess.run(["git", "fetch", "--depth=1", "https://github.com/microsoft/vcpkg.git", revision],
                       cwd=root, check=True, timeout=180)
        subprocess.run(["git", "checkout", "-q", "--detach", revision], cwd=root, check=True, timeout=60)
        subprocess.run([root / "bootstrap-vcpkg.bat", "-disableMetrics"], cwd=root, check=True, timeout=180)
    subprocess.run([root / "vcpkg.exe", "install", "--classic", "--disable-metrics",
                    f"hwloc:{triplet}", f"pkgconf:{triplet}"], cwd=root, check=True, timeout=900)
    prefix = root / "installed" / triplet
    # On Windows pkgconf finds ../lib/pkgconfig relative to its executable.
    binary = prefix / "bin/pkg-config.exe"
    binary.parent.mkdir(exist_ok=True)
    if not binary.exists():
        binary.hardlink_to(prefix / "tools/pkgconf/pkgconf.exe")
    env = {k: v for k, v in os.environ.items() if not k.startswith("PKG_CONFIG")}
    subprocess.run([binary, "--static", "--libs", "--cflags", "hwloc >= 2.0.0", "hwloc < 3.0.0"],
                   env=env, check=True, timeout=10)
    return binary.parent


if __name__ == "__main__":
    with open(os.environ["GITHUB_PATH"], "a", encoding="utf-8") as stream:
        print(prepare(), file=stream)
