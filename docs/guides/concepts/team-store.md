# Team store

The team store lets developers and CI jobs reuse signed libraries from a protected branch.
Only GitHub Actions can publish them on a push to that branch.

## How it works

- The build job compiles each eligible library from a private copy of its package.
- A separate job runs `sr store publish`. Only this job needs the team's signing key.
- A reader checks the signature and the digest of each output. A missing output falls back to a local compile. A
  changed output or a bad signature fails the build.
- Signed records can live in a shared directory, Amazon S3, Azure Blob Storage, or Google Cloud Storage. An OCI registry can hold output blobs.

## Which builds can share results?

- Use a locked compiler and its default backend for native workspace or registry release libraries.
- Build for macOS Arm64, GNU/Linux x64 or Arm64, or Windows x64 with MSVC. The published 0.1.0 release supports only macOS Arm64.
- Use matching host runtimes and compilers. A Linux producer needs Landlock ABI 3 or later to restrict file access.
- Builds with custom compiler flags, build scripts, procedural macros, or incremental compilation stay local.

## Next

- [Set up the team store](../ci.md#share-a-protected-branchs-builds)
- [Check a remote hit](../ci.md#check-a-remote-hit)
