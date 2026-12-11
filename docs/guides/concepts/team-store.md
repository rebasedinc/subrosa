# Team store

The team store shares results across machines. A protected CI job builds and signs results. Developers and other CI
runners check each signature before they use a result.

## How it works

- The protected job runs `sr store publish` with the signing key of the team.
- A reader checks the signature and the digest of each output. A missing output falls back to a local compile. A
  changed output or a bad signature fails the build.
- Signed records can live in a shared directory, Amazon S3, Azure Blob Storage, or Google Cloud Storage. An OCI registry can hold output blobs.

## Limits in v0.1

- Only release libraries for Apple Silicon Macs, from the workspace or a registry, built with a locked compiler and its
  default backend.
- Builds with custom compiler flags, build scripts, procedural macros, or incremental compilation stay local.

## Next

- [Set up the team store](../ci.md#share-a-protected-branchs-builds)
