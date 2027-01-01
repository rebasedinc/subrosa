# Share builds and test results between jobs

A fresh job can reuse a signed build or test pass. The signer decides which jobs the team can trust.

Use the same Subrosa build in all jobs. Publish again after the upgrade to `team-v3`.
The producer needs a locked compiler. Developers can use the same compiler release from rustup.
Linux producers also need Landlock ABI 3 or later to restrict file access.

1. Keep the signing seed in the signing job. Set `SUBROSA_REMOTE_SIGNING_KEY` there from a private secret.
   Run `sr store publish --verifier ci`. Give other jobs only the public verifier.
2. Set `SUBROSA_REMOTE` to the storage endpoint, a space and the verifier.
   For a shared directory, the endpoint looks like `dir:/mnt/team`.
3. For a push to a protected branch, use the [Subrosa action](run-ci.md) with `run: ci --locked`.
   Set a distinct `handoff` label for each producer.
4. After the checks pass, run the action in a separate signing job. Do not check out the project there.
   Use `run: store publish`, the same label and [`actions: read`](https://docs.github.com/en/rest/actions/artifacts) to retrieve the files.
   Keep write credentials and the seed out of builds and [pull requests](https://docs.github.com/en/actions/reference/security/secure-use).
5. Run `sr --format json ci --locked` on the same revision with an empty local store.
   Look for `remote-cache` with positive `hits` and for test cases with `reused.origin` equal to `team store`.
   Zero published records means the signer shared nothing. Check the producer log for exclusions under `SR5080`.

Subrosa checks the inputs of each result. A matching locked compiler can reuse signed version and host information.
A script can supply generated files and C or C++ objects.
On Windows, a fresh job can compile a registry build script locally and reuse its signed output without running the script.
A macro expansion needs matching inputs at the call site. A linked program needs a matching linker, SDK and runtime.
The [signing contract](../agents/store-publish.md) lists the requirements for guest libraries, lint results and format checks.

A test binary and its passes have separate checks. Processor capabilities and the available processor count must match.
On Linux, a changed environment variable can force a run. [Exclude a variable](explain-test-reuse.md#keep-a-variable-out-of-a-test) only if the tests and their children never use it.
Use [`sr why reuse`](explain-test-reuse.md) to check which inputs changed or tied a test to its checkout.
To run compiled tests on another host, [build a test bundle](test-bundle.md).
