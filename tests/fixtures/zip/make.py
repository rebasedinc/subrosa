# Writes the zip fixtures of subrosa, and the length and the SHA-256 of each file that the tests read.
# Usage: python3 -I make.py <out>. Info-ZIP `zip` and libarchive `bsdtar` must be on the PATH.
import hashlib, os, random, subprocess, sys, tempfile, warnings, zipfile
out = os.path.abspath(sys.argv[1])
os.makedirs(out, exist_ok=True)
rng = random.Random(1989)
words = b"the update of a release reads the central directory of the archive and inflates one file ".split()
files = {
    "text.txt": b" ".join(rng.choice(words) for _ in range(7000))[:40000],
    "random.bin": bytes(rng.getrandbits(8) for _ in range(20000)),
    "empty": b"",
}
# Info-ZIP and bsdtar write the time of each file in the local time zone.
os.environ["TZ"] = "UTC"
stage = tempfile.mkdtemp()
os.mkdir(os.path.join(stage, "dir"))
for name, data in files.items():
    with open(os.path.join(stage, "dir", name), "wb") as f:
        f.write(data)
def python(name, method=zipfile.ZIP_DEFLATED, comment=b"", twice=False):
    entry = lambda path: zipfile.ZipInfo(path, (2026, 1, 1, 0, 0, 0))
    with zipfile.ZipFile(os.path.join(out, name), "w", method) as z:
        z.writestr(entry("dir/"), b"", zipfile.ZIP_STORED)
        for path, data in [*files.items(), *([("text.txt", files["text.txt"])] if twice else [])]:
            with warnings.catch_warnings():
                warnings.simplefilter("ignore")
                z.writestr(entry(f"dir/{path}"), data, method)
        z.comment = comment
python("python.zip")
python("stored.zip", zipfile.ZIP_STORED)
python("comment.zip", comment=b"a comment")
python("twice.zip", twice=True)
# Info-ZIP adds the extra fields of the time and of the owner. bsdtar adds a data descriptor after each file.
for path in [*(os.path.join(stage, "dir", name) for name in files), os.path.join(stage, "dir")]:
    os.utime(path, (1767225600, 1767225600))
subprocess.run(["zip", "-q", "-r", os.path.join(out, "infozip.zip"), "dir"], cwd=stage, check=True)
subprocess.run(["bsdtar", "-a", "-cf", os.path.join(out, "bsdtar.zip"), "dir"], cwd=stage, check=True)
with open(os.path.join(out, "cases.txt"), "w") as f:
    for archive in ["python.zip", "infozip.zip", "bsdtar.zip"]:
        with zipfile.ZipFile(os.path.join(out, archive)) as z:
            for info in z.infolist():
                if info.compress_type == zipfile.ZIP_DEFLATED:
                    data = files[info.filename.removeprefix("dir/")]
                    f.write(f"{archive} {info.filename} {len(data)} {hashlib.sha256(data).hexdigest()}\n")
