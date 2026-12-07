# Writes the registry of the export-edge tests: each crate archive, and its line of the index with its SHA-256.
# Usage: python3 -I make.py <out>
import gzip, hashlib, io, json, os, sys, tarfile
out = sys.argv[1]
os.makedirs(os.path.join(out, "crates"), exist_ok=True)
with open(os.path.join(out, "config.json"), "w") as f:
    f.write('{"dl":"crates/{crate}-{version}.crate"}\n')
def dep(name, req, optional=False, package=None):
    entry = {"name": name, "req": req, "features": [], "optional": optional, "default_features": True,
             "target": None, "kind": "normal"}
    if package:
        entry["package"] = package
    return entry
def crate(name, version, manifest, deps, features):
    data = io.BytesIO()
    with tarfile.open(fileobj=data, mode="w", format=tarfile.USTAR_FORMAT) as tar:
        for path, text in [("Cargo.toml", manifest), ("src/lib.rs", "pub fn answer() -> u8 { 42 }\n")]:
            body = text.encode()
            info = tarfile.TarInfo(f"{name}-{version}/{path}")
            info.size, info.mtime, info.mode = len(body), 0, 0o644
            tar.addfile(info, io.BytesIO(body))
    archive = gzip.compress(data.getvalue(), mtime=0)
    with open(os.path.join(out, "crates", f"{name}-{version}.crate"), "wb") as f:
        f.write(archive)
    line = {"name": name, "vers": version, "deps": deps, "cksum": hashlib.sha256(archive).hexdigest(), "features": {},
            "yanked": False, "pubtime": "2025-01-01T00:00:00Z", "features2": features, "v": 2}
    prefix = {1: "1", 2: "2", 3: f"3/{name[0]}"}.get(len(name), f"{name[:2]}/{name[2:4]}")
    os.makedirs(os.path.join(out, prefix), exist_ok=True)
    with open(os.path.join(out, prefix, name), "a") as f:
        f.write(json.dumps(line) + "\n")
def head(name, version):
    return f'[package]\nname = "{name}"\nversion = "{version}"\nedition = "2021"\n'
# `user` takes `base`, and `extra` and `spare` when a feature turns them on. A root `[patch]` gives each one as a member.
crate("user", "1.0.0",
      head("user", "1.0.0") + '[dependencies]\nbase = "1"\nextra = { version = "1", optional = true }\n'
      'spare = { version = "1", optional = true }\n[features]\nwith-extra = ["dep:extra"]\nwith-spare = ["dep:spare"]\n',
      [dep("base", "^1"), dep("extra", "^1", True), dep("spare", "^1", True)],
      {"with-extra": ["dep:extra"], "with-spare": ["dep:spare"]})
# The shape of `termina` 0.3.3 in sqlx (2026-12-02). `multi` has four compatibility lines, as `windows-sys` has there,
# and a package of the registry holds each one. `wide` takes `posix` on Unix, as `termina` takes `rustix`, then `multi`
# `>=0.60` on Windows with a feature and no default features. Only the weak feature `bridge?/x` of `host` names
# `bridge`, which takes `wide`, so only the lock rule of Cargo needs `bridge` and `wide`.
for version in ["0.52.0", "0.59.0", "0.61.2", "0.101.0"]:
    crate("multi", version, head("multi", version) + "[features]\nf = []\n", [], {"f": []})
for holder, line in [("52", "52"), ("59", "59"), ("61", "61"), ("61b", "61"), ("61c", "61"), ("101", "101")]:
    crate(f"hold{holder}", "1.0.0", head(f"hold{holder}", "1.0.0") + f'[dependencies]\nmulti = "0.{line}"\n',
          [dep("multi", f"^0.{line}")], {})
crate("posix", "1.0.0", head("posix", "1.0.0"), [], {})
unix = dep("posix", "^1")
unix["target"] = "cfg(unix)"
windows = dep("multi", ">=0.60")
windows["target"], windows["features"], windows["default_features"] = "cfg(windows)", ["f"], False
crate("wide", "1.0.0", head("wide", "1.0.0") + '[target."cfg(unix)".dependencies]\nposix = "1"\n'
      '[target."cfg(windows)".dependencies]\nmulti = { version = ">=0.60", features = ["f"], default-features = false }\n',
      [unix, windows], {})
crate("bridge", "1.0.0", head("bridge", "1.0.0") + '[dependencies]\nwide = "1"\n[features]\nx = []\n',
      [dep("wide", "^1")], {"x": []})
crate("host", "1.0.0", head("host", "1.0.0") + '[dependencies]\nbridge = { version = "1", optional = true }\n'
      '[features]\ndefault = ["bridge?/x"]\n', [dep("bridge", "^1", True)], {"default": ["bridge?/x"]})
