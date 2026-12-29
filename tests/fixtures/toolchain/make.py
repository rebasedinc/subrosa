# Writes the toolchain fixtures of subrosa: archives of components in the layout of the Rust dist, as gzip (the zlib
# of Python) and as xz (`xz -6 -C none`, as the dist writes them), the archive of a custom toolchain, and `cases.txt`:
# each file that a sysroot takes from an archive, with its mode and the SHA-256 of its bytes.
import bz2, hashlib, io, os, subprocess, sys, tarfile, zlib
out = sys.argv[1]
os.makedirs(out, exist_ok=True)
VERBOSE = (
    "rustc 1.99.1 (58cf8f9c3 2026-10-15)\nbinary: rustc\ncommit-hash: 58cf8f9c35b355199727627d07ae34a4e2846d67\n"
    "commit-date: 2026-10-15\nhost: x86_64-unknown-test\nrelease: 1.99.1\nLLVM version: 21.1.1\n"
)
# The facts of each target, as `rustc --print cfg --target <target>` prints them.
CFG = 'debug_assertions\npanic="unwind"\ntarget_arch="x86_64"\ntarget_endian="little"\ntarget_os="none"\n___\noff\n'
RUSTC = (
    "#!/bin/sh\nif [ \"$1\" = -vV ]; then printf '%s' '" + VERBOSE + "'; "
    "elif [ \"$1 $2\" = '--print cfg' ]; then printf '%s' '" + CFG + "'; else exit 1; fi\n"
)
LICENSE = "The license of the fixture.\n"
# Each archive: its top directory, its component directory, and each file of the component with its mode.
archives = {
    "rustc": ("rustc-1.99.1-fixture", "rustc", [
        ("bin/rustc", 0o755, RUSTC),
        ("lib/libLLVM.so.21.1-rust-1.99.1-stable", 0o644, "libLLVM of the fixture\n"),
        ("lib/librustc_driver-1.99.1-fixture.so", 0o644, "rustc_driver of the fixture\n"),
        ("lib/rustlib/fixture/bin/gcc-ld/ld.lld", 0o755, "#!/bin/sh\nexit 0\n"),
        ("share/doc/rust/LICENSE", 0o644, LICENSE),
    ]),
    "rust-std-a": ("rust-std-1.99.1-a", "rust-std-a", [
        ("lib/rustlib/a/lib/libstd-0a.rlib", 0o644, "the standard library of a\n"),
        ("share/doc/rust/LICENSE", 0o644, LICENSE),
    ]),
    "rust-std-b": ("rust-std-1.99.1-b", "rust-std-b", [
        ("lib/rustlib/b/lib/libstd-0b.rlib", 0o644, "the standard library of b\n"),
    ]),
    "rust-src": ("rust-src-1.99.1", "rust-src", [
        ("lib/rustlib/src/rust/library/core/src/lib.rs", 0o644, "//! The core library of the fixture.\n"),
        ("lib/rustlib/src/rust/library/std/src/lib.rs", 0o644, "//! The standard library of the fixture.\n"),
    ]),
}


def entry(archive, name, mode, data=None):
    info = tarfile.TarInfo(name)
    info.mtime, info.uid, info.gid, info.uname, info.gname = 1153612800, 0, 0, "", ""
    info.mode = mode
    if data is None:
        info.type = tarfile.DIRTYPE
        archive.addfile(info)
    else:
        info.size = len(data)
        archive.addfile(info, io.BytesIO(data))


def tar(top, component, files):
    buffer = io.BytesIO()
    with tarfile.open(fileobj=buffer, mode="w", format=tarfile.GNU_FORMAT) as archive:
        entry(archive, top, 0o755)
        entry(archive, f"{top}/{component}", 0o755)
        for path, mode, text in files:
            entry(archive, f"{top}/{component}/{path}", mode, text.encode())
        entry(archive, f"{top}/{component}/manifest.in", 0o644, "".join(f"file:{p}\n" for p, _, _ in files).encode())
        entry(archive, f"{top}/install.sh", 0o755, b"#!/bin/sh\nexit 1\n")
        entry(archive, f"{top}/components", 0o644, f"{component}\n".encode())
    return buffer.getvalue()


def sysroot(files, links, top=""):
    # A whole sysroot in the directory `top` of its archive, with each directory, as `tar -C <sysroot> -c .` writes it.
    files = [(f"{top}{path}", mode, text) for path, mode, text in files]
    links = [(f"{top}{path}", f"{top}{target}") for path, target in links]
    if top:
        files.append(("llvm/bin/clang", 0o755, "clang\n"))
    buffer = io.BytesIO()
    with tarfile.open(fileobj=buffer, mode="w", format=tarfile.GNU_FORMAT) as archive:
        entry(archive, ".", 0o755)
        made = set()
        for path in [path for path, _, _ in files] + [path for path, _ in links]:
            parts = path.split("/")[:-1]
            made.update("/".join(parts[:count + 1]) for count in range(len(parts)))
        for path in sorted(made):
            entry(archive, f"./{path}", 0o755)
        for path, mode, text in files:
            entry(archive, f"./{path}", mode, text.encode())
        for path, target in links:
            info = tarfile.TarInfo(f"./{path}")
            info.type, info.linkname, info.mode, info.mtime = tarfile.LNKTYPE, f"./{target}", 0o644, 1153612800
            archive.addfile(info)
    return buffer.getvalue()


def gzip(data):
    c = zlib.compressobj(6, zlib.DEFLATED, 31, 9)
    return c.compress(data) + c.flush()


cases = []
for name, (top, component, files) in archives.items():
    data = tar(top, component, files)
    open(os.path.join(out, f"{name}.tar.gz"), "wb").write(gzip(data))
    xz = subprocess.run(["xz", "-c", "-T1", "-6", "-C", "none"], input=data, capture_output=True, check=True).stdout
    open(os.path.join(out, f"{name}.tar.xz"), "wb").write(xz)
    for path, mode, text in files:
        kind = "x" if mode & 0o111 else "f"
        cases.append(f"{name} {kind} {hashlib.sha256(text.encode()).hexdigest()} {path}")
    if name == "rust-std-a":
        # The header of the second file of the archive with one byte of its checksum changed.
        broken = bytearray(data)
        at = data.index(f"{top}/{component}/share".encode())
        broken[at + 148] ^= 1
        open(os.path.join(out, "broken.tar.gz"), "wb").write(gzip(bytes(broken)))
# The custom toolchain: the files of `rustc` with a standard library of `a`, the compiler under its name on Windows, and a
# hard link of its LLVM.
LLVM = "libLLVM.so.21.1-rust-1.99.1-stable"
files = archives["rustc"][2] + archives["rust-std-a"][2][:1] + [("bin/rustc.exe", 0o755, "rustc.exe\n")]
links = [(f"lib/rustlib/fixture/lib/{LLVM}", f"lib/{LLVM}")]
open(os.path.join(out, "custom.tar.gz"), "wb").write(gzip(sysroot(files, links)))
# The same sysroot beside another tool of the vendor.
nested = sysroot(files, links, "rust/")
open(os.path.join(out, "nested.tar.gz"), "wb").write(gzip(nested))
open(os.path.join(out, "nested.tar.bz2"), "wb").write(bz2.compress(nested))
texts = {path: (mode, text) for path, mode, text in files}
for path, (mode, text) in list(texts.items()) + [(path, texts[target]) for path, target in links]:
    kind = "x" if mode & 0o111 else "f"
    cases.append(f"custom {kind} {hashlib.sha256(text.encode()).hexdigest()} {path}")
open(os.path.join(out, "cases.txt"), "w").write("\n".join(cases) + "\n")
print("\n".join(cases))
