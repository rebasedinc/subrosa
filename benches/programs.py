"""The released programs that `sr` is compared with. Each one is pinned, and its digest is checked before it starts."""
import tarfile
import urllib.request

from project_worker import XTASK, execute

# The file for Linux x64 on GitHub, and its SHA-256.
PROGRAMS = {
    "buck2": ("meta/buck2/releases/download/2026-12-15/buck2-x86_64-unknown-linux-gnu.zst",
              "1b30ef9c93a93c8df3db43c24f80a4f92e1f2caa2bbb5a7476d940e4c9465370"),
    "cargo-deny": ("EmbarkStudios/cargo-deny/releases/download/0.22.3/cargo-deny-0.22.3-x86_64-unknown-linux-musl.tar.gz",
                   "f035cdae94653ba549241b4ef9e442b35649e9f7f5c1ee462381571763a9ff8c"),
    "cargo-nextest": ("nextest-rs/nextest/releases/download/cargo-nextest-0.9.154/cargo-nextest-0.9.154-x86_64-unknown-linux-gnu.tar.gz",
                      "4168dffaa1d41dd9490c7027e4f59fe654d0a139cebcc96bf418d42c7c4b0e31"),
    "reindeer": ("facebookincubator/reindeer/releases/download/v2026.12.14.00/reindeer-x86_64-unknown-linux-gnu.zst",
                 "a7e33f7e6884ee96f73f989d71551f25d2505ade4dd23f87c8478c6fd41a321e"),
    "rust-glancer": ("rust-glancer/rust-glancer/releases/download/v0.6.0/rust-glancer-x86_64-unknown-linux-gnu.tar.gz",
                     "5127f2471a513e75ee31fc377029537d35a85d86e6c954e94395618caaa57c44"),
    "sccache": ("mozilla/sccache/releases/download/v0.23.0/sccache-v0.23.0-x86_64-unknown-linux-musl.tar.gz",
                "14a7dbbc66390341a5107c442d01e2c79b384d9730eaa5e480c7fbb75133fecb"),
}


def version(name):
    """The version in the tag of the release. Reindeer prints none."""
    return PROGRAMS[name][0].split("/")[-2].removeprefix(f"{name}-").removeprefix("v")


def install(name, directory):
    """Download one program, and give its version."""
    address, digest = PROGRAMS[name]
    file, program = directory / address.rpartition("/")[2], directory / name
    urllib.request.urlretrieve(f"https://github.com/{address}", file)
    if execute([XTASK, "sha256", file]).split()[0] != f"sha256:{digest}":
        raise ValueError(f"{name} has another digest")
    if file.suffix == ".zst":
        execute(["zstd", "-dq", file, "-o", program])
        program.chmod(0o755)
    else:
        with tarfile.open(file) as bundle:
            member = next(member for member in bundle if member.isfile() and member.name.rpartition("/")[2] == name)
            member.name = name
            bundle.extract(member, directory, filter="data")
    file.unlink()
    return version(name)
