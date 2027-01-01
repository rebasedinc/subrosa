# sr store publish

Publish signed build records only from an authorized signing job after a protected branch push in GitHub Actions.

1. Keep `SUBROSA_REMOTE_SIGNING_KEY` (64 hex digits) in the signer.
   `sr --format json store publish --verifier NAMESPACE` returns `remote-verifier.verifier` without publishing.
2. Set `SUBROSA_REMOTE` to `ENDPOINT VERIFIER` with one space. Use `dir:/absolute/path` for a directory.
   `SUBROSA_REMOTE_BLOBS` can name a separate blob endpoint. Give consumers read access only.
3. Give each protected build a private `SUBROSA_REMOTE_STAGE` directory. Require a locked compiler and enforced input restrictions.
   Use macOS Arm64, GNU/Linux x64 or Arm64, or Windows x64 MSVC. Linux producers need Landlock ABI 3 or later.
   Match the compiler, target libraries, flags and root `[env]` across jobs. Use an explicit CPU model.
   Subrosa rejects `target-cpu=native` with `SR1008`. Incremental state, custom backends and unverified search paths keep results local.
   For signed version and host queries, match the locked distribution, compiler binary, libraries, host and query arguments.
   The signer counts these records in `remote-published.records`. Only action hits count in `remote-cache.hits`.
   For Rust libraries, match the lock domain and package sources. This includes guest libraries and libraries built from Rust sources.
   A workspace or dependency script can share directives, generated files and native objects.
   The consumer verifies the executable, tools, headers, library inputs, observed reads and variables before transfer.
   On Windows, expect a local link for the script. A different executable prevents reuse of the script result.
   The managed MSVC linker omits the program database for build scripts and procedural macros when no linked code needs debug information.
   A macro expansion also requires matching inputs at the call site and a complete compiler trace.
   For host programs, test binaries and procedural macros, match the linker, SDK and runtime.
   Use macOS Arm64 without debug information or GNU/Linux with the supported GCC driver and Rust LLD.
   Verify [test passes](test.md), lint results and [format checks](fmt.md) separately. A shared binary alone proves no pass.
   Inspect each `SR5080` for local exclusions. Report the counts by reason.
   When a restricted compile fails, check the compiler notes in `SR5080` for missing inputs.
   A local compile can succeed without a record for the signer.
4. Transfer that handoff to the signer. Set the same endpoint, verifier and stage contents.
   Use the same Subrosa build for all three jobs. The `team-v3` namespace starts empty after an upgrade.
   Create a fresh handoff. The signer rejects an older record with `SR5080`.
   Run `sr --format json store publish` with write access. Require exit 0. Report `remote-published.records`, including zero.
   Never sign pull request artifacts or execute project code in the signer.
5. In a fresh store, check `remote-cache.hits`, `bytes`, `lookup_us`, `transfer_us` and `verify_us` alongside [build counts](build.md).
   `SUBROSA_REMOTE_REQUIRED=true` makes unavailability fatal. The action enables this by default for team stores. The CLI defaults to local fallback.
   `--offline` skips the team store, even when it is required.
   A build with the store and a build without it share each result that this machine compiled. A result from the store serves only a build that names its signer.
   Inspect `SR5080` for local exclusions or exchange errors. Stop on a bad signature or digest.
