# Writes the release fixtures of subrosa: for each host, the archive of the fixture release and its `.sha256`.
# Usage: python3 -I make.py <out>. SOURCE.md gives the form of each file and the signatures that the tests read.
import gzip, hashlib, io, os, sys, tarfile, zipfile
out = os.path.abspath(sys.argv[1])
os.makedirs(out, exist_ok=True)
files = {"RELEASE": b"0.1.0 " + b"0" * 40 + b"\n", "sr": b"new sr\n"}
def tar(top):
    raw = io.BytesIO()
    with tarfile.open(fileobj=raw, mode="w", format=tarfile.USTAR_FORMAT) as archive:
        for name, data in files.items():
            entry = tarfile.TarInfo(f"{top}/{name}")
            entry.size, entry.mode = len(data), 0o755 if name == "sr" else 0o644
            archive.addfile(entry, io.BytesIO(data))
    packed = io.BytesIO()
    with gzip.GzipFile(filename="", fileobj=packed, mode="wb", mtime=0) as member:
        member.write(raw.getvalue())
    return packed.getvalue()
def zip(top):
    packed = io.BytesIO()
    with zipfile.ZipFile(packed, "w", zipfile.ZIP_DEFLATED) as archive:
        for name, data in files.items():
            name = "sr.exe" if name == "sr" else name
            archive.writestr(zipfile.ZipInfo(f"{top}/{name}", (2026, 1, 1, 0, 0, 0)), data, zipfile.ZIP_DEFLATED)
    return packed.getvalue()
for target in ["aarch64-apple-darwin", "aarch64-unknown-linux-gnu", "x86_64-unknown-linux-gnu", "x86_64-pc-windows-msvc"]:
    windows = "-windows-" in target
    name = f"subrosa-{target}.{'zip' if windows else 'tar.gz'}"
    data = (zip if windows else tar)(f"subrosa-{target}")
    with open(os.path.join(out, name), "wb") as f:
        f.write(data)
    with open(os.path.join(out, name + ".sha256"), "w", newline="\n") as f:
        f.write(f"{hashlib.sha256(data).hexdigest()}  {name}\n")
