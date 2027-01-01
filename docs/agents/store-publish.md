# sr store publish

Publish signed build records only from an authorized signing job after a protected branch push in GitHub Actions.

1. Keep `SUBROSA_REMOTE_SIGNING_KEY` (64 hex digits) in the signer.
   `sr --format json store publish --verifier NAMESPACE` returns `remote-verifier.verifier` without publishing.
2. Set `SUBROSA_REMOTE` to `ENDPOINT VERIFIER` with one space. Use `dir:/absolute/path` for a directory.
   `SUBROSA_REMOTE_BLOBS` can name a separate blob endpoint. Give consumers read access only.
3. Give each protected build a private `SUBROSA_REMOTE_STAGE` directory. Require a locked compiler and enforced input restrictions.
   Share eligible native `lib` or `rlib` units on macOS Arm64, GNU/Linux x64 or Arm64, or Windows x64 MSVC.
   Linux producers need Landlock ABI 3 or later.
   Omit `rustflags` or select the same explicit `-Ctarget-cpu` model in both jobs.
   Subrosa rejects `target-cpu=native` in the project with `SR1008`. Other accepted flags keep the unit local.
   A tracked script from a locked dependency can share its literal directives and generated files.
   The consumer checks the executable, source tree, observed reads and environment before it downloads those files.
   A different input requires a local run. Workspace scripts and procedural macro expansions stay local.
   Unverified native search paths, incremental state and custom backends prevent sharing.
   On macOS Arm64, the producer can also share executables and procedural macro libraries without debug information.
   These links require the same verified linker and SDK. A shared test binary still needs a test run.
   One `SR5080` gives the number of units for each reason. Report it with the records.
   The root `[env]` is part of each key. Give producers and consumers the same values.
   A release from rustup and the same release from Subrosa have one key. A file that changed after its installation gives another key.
4. Transfer that handoff to the signer. Set the same endpoint, verifier and stage contents.
   Use the same Subrosa build for all three jobs. The `team-v2` namespace starts empty after an upgrade.
   Create a fresh handoff. The signer rejects an older record with `SR5080`.
   Run `sr --format json store publish` with write access. Require exit 0. Report `remote-published.records`, including zero.
   Never sign pull request artifacts or execute project code in the signer.
5. In a fresh store, check `remote-cache.hits`, `bytes`, `lookup_us`, `transfer_us` and `verify_us` alongside [build counts](build.md).
   `SUBROSA_REMOTE_REQUIRED=true` makes unavailability fatal. The action enables this by default for team stores. The CLI defaults to local fallback.
   `--offline` skips the team store, even when it is required.
   A build with the store and a build without it share each result that this machine compiled. A result from the store serves only a build that names its signer.
   Inspect `SR5080` for local exclusions or exchange errors. Stop on a bad signature or digest.
