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

## Get the release image

Starting with the first published release, GitHub Container Registry will serve the static Linux executable for AMD64 and Arm64.
The version tag names an image index. A version with build metadata uses `_` for its `+` in the image tag. Its digest identifies both platform images. The release job prints the complete `COPY` instruction.

1. Read the index digest for the release version.

   ```sh
   docker buildx imagetools inspect ghcr.io/rebasedinc/subrosa:<version>
   ```

2. Verify the index digest against the release image workflow.

   ```sh
   gh attestation verify oci://ghcr.io/rebasedinc/subrosa@sha256:<index-digest> \
     --repo rebasedinc/subrosa --signer-workflow rebasedinc/subrosa/.github/workflows/release-image.yml
   ```

3. Copy the executable into your build image. Use the 64 hexadecimal digits of the index digest.

   ```dockerfile
   COPY --from=ghcr.io/rebasedinc/subrosa@sha256:<index-digest> /sr /usr/local/bin/sr
   ```

A release rehearsal builds the image locally on its runner. Image publication starts when the maintainer publishes the GitHub release.

## Requirements

- Use a Cargo checkout with its `Cargo.lock`, or a native project with its manifests and locks.
- Use Docker with BuildKit.
- Choose a build image with a C linker and the Rust toolchain of your project.
  A native project records this toolchain in `subrosa.lock`. A Cargo checkout uses its rustup selection.
  The Rust images for Debian 13 (`trixie`) include a C linker.

## Build with a layer cache

This `Dockerfile` has four stages. The planner writes the skeleton. The dependency stage builds from the skeleton
alone. The build stage copies the source, builds, and gives the binary a fixed name. The runtime stage copies the
binary.

```dockerfile
# syntax=docker/dockerfile:1
FROM rust:1.100.1-trixie AS sr
COPY --from=ghcr.io/rebasedinc/subrosa@sha256:<index-digest> /sr /usr/local/bin/sr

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

Build the image with the pinned digest in your Dockerfile.

```sh
docker build -t app .
```

After an edit of a source file, Docker takes the dependency stage from its cache, and `sr` compiles only the units of
the project. After a change of a dependency, the skeleton changes, and the dependency stage builds again.

Give `sr build --deps` the options of the final build: the same profile, target, features, and packages. Other options
plan other third-party units, and the final build compiles them.

## Use an archive before the first release

1. Verify the archive checksum and signer. [Installation guide](install.md)
2. Replace the release image `COPY` instruction with these instructions.

   ```dockerfile
   ARG SR_TARGET=x86_64-unknown-linux-musl
   ARG SR_SHA256
   COPY --from=dist subrosa-${SR_TARGET}.tar.gz /tmp/
   RUN cd /tmp && echo "${SR_SHA256}  subrosa-${SR_TARGET}.tar.gz" | sha256sum -c - && \
       tar -xzf subrosa-${SR_TARGET}.tar.gz -C /usr/local/bin --strip-components=1 subrosa-${SR_TARGET}/sr && \
       rm subrosa-${SR_TARGET}.tar.gz
   ```

3. Pass the archive directory and verified checksum to Docker. For Arm64, set `SR_TARGET` to `aarch64-unknown-linux-musl`.

   ```sh
   docker build --build-context dist=../dist --build-arg SR_SHA256=<digest> -t app .
   ```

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

## Next

- [CI](ci.md)
- [Installation](install.md)
- [Support and limits](reference/support.md)
