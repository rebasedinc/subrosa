# Container images

Build a container image whose layer of dependencies stays after an edit of your own code.

`sr build --deps` builds only the third-party units of a request. It reads the native manifests, the locks, and the
toolchain selection. It reads no source file of the project. So no placeholder source and no recipe tool is
necessary.

`sr query --view skeleton --out <dir>` writes the files that `sr build --deps` reads. Each manifest keeps only the keys
that a third-party unit reads. A source edit, a version change, a comment, and a new description give the same bytes.
A change of a dependency, a feature, a profile, or a lock gives other bytes.

The build that follows keys each unit from the real files. A skeleton that misses a fact costs a compile, never a
wrong result.

In a Cargo checkout with no `subrosa.toml`, each `sr` command of this page runs as a trial. The trial reads the Cargo
files and writes its native files and its outputs below `target/.subrosa/` ([Migrate from Cargo](migrate.md)). The
skeleton then holds the native files of the trial at that place.

## Requirements

- A Cargo checkout with its `Cargo.lock`, or an imported project with each `subrosa.toml` and each lock.
- Docker with BuildKit.
- A base image with glibc 2.39 or later, a C linker, and the Rust release of the project. That release is the one
  that `subrosa.lock` records, or for a Cargo checkout the one that rustup selects in it. The `rust` images of
  Debian 13 (`trixie`) have all three. `sr` then takes the toolchain of the image and downloads none.
- The archive of `sr` for the platform of the image, and its SHA-256 digest from the signed checksum.
  [Installation](install.md) tells how to get and verify them. Put the archive in a directory outside the project,
  such as `../dist`. Then no `COPY . .` copies it into a layer.

## Build with a layer cache

This `Dockerfile` has four stages. The planner writes the skeleton. The dependency stage builds from the skeleton
alone. The build stage copies the source, builds, and gives the binary a fixed name. The runtime stage copies the
binary.

```dockerfile
# syntax=docker/dockerfile:1
FROM rust:1.100.1-trixie AS sr
ARG SR_TARGET=x86_64-unknown-linux-gnu
ARG SR_SHA256
COPY --from=dist subrosa-${SR_TARGET}.tar.gz /tmp/
RUN cd /tmp && echo "${SR_SHA256}  subrosa-${SR_TARGET}.tar.gz" | sha256sum -c - && \
    tar -xzf subrosa-${SR_TARGET}.tar.gz -C /usr/local/bin --strip-components=1 subrosa-${SR_TARGET}/sr && \
    rm subrosa-${SR_TARGET}.tar.gz

FROM sr AS planner
WORKDIR /app
COPY . .
RUN sr query --view skeleton --out /skeleton

FROM sr AS deps
WORKDIR /app
COPY --from=planner /skeleton .
RUN sr build --deps --release --locked

FROM deps AS build
WORKDIR /app
COPY . .
RUN sr build --release --locked && \
    ln "$(find target -path '*/release/app' -type f | head -n 1)" /usr/local/bin/app

FROM debian:trixie-slim AS runtime
COPY --from=build /usr/local/bin/app /usr/local/bin/app
ENTRYPOINT ["/usr/local/bin/app"]
```

Replace `app` with the name of your binary, and `1.100.1` with the release of your project. Keep `target/` out of the
context: add it to `.dockerignore`.

Keep `WORKDIR /app` in each stage that runs `sr`. The name of the output directory of a trial holds a digest of the
path of the checkout. So the skeleton serves the dependency stage and the build stage only at the path of the planner.
The binary of a trial is in its output directory, so `find` gives its path. `ln` gives the binary a second name in
the same layer, so the layer holds no second copy.

Build the image:

```sh
docker build --build-context dist=../dist --build-arg SR_SHA256=<digest> -t app .
```

For an AArch64 image, add `--build-arg SR_TARGET=aarch64-unknown-linux-gnu` and use the archive of that target.

After an edit of a source file, Docker takes the dependency stage from its cache, and `sr` compiles only the units of
the project. After a change of a dependency, the skeleton changes, and the dependency stage builds again.

Give `sr build --deps` the options of the final build: the same profile, target, features, and packages. Other options
plan other third-party units, and the final build compiles them.

## Build with a cache of the store

A builder that keeps its cache between builds can keep the store of `sr` in a cache mount. Then one `RUN` builds, and
the store gives each unit that an earlier build compiled.

```dockerfile
# syntax=docker/dockerfile:1
FROM sr AS build
WORKDIR /app
COPY . .
RUN --mount=type=cache,target=/root/.cache/subrosa,sharing=locked \
    sr build --release --locked && \
    ln "$(find target -path '*/release/app' -type f | head -n 1)" /usr/local/bin/app

FROM debian:trixie-slim AS runtime
COPY --from=build /usr/local/bin/app /usr/local/bin/app
ENTRYPOINT ["/usr/local/bin/app"]
```

Begin the file with the stage `sr` of the `Dockerfile` above. `/root/.cache/subrosa` is the default store of the root
user. The cache mount is not a part of the image. `sr` copies the binary from the store into `target/`, which is in the
image, and `ln` gives it its fixed name.

## Limits

- A path package that is not a member keeps its crates in its sources, so `sr build --deps` does not build its
  dependencies. The final build compiles them.
- `sr build --deps` takes the library of each member at `src/lib.rs`, and a build script when the member has
  `[build-deps]`. A member with `[build-deps]` and no build script makes the dependency stage compile units that the
  final build does not use.
