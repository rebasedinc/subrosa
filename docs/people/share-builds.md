# Share library builds between jobs

A team store lets a fresh job reuse a verified Rust library. The signing job decides which builds other jobs can trust.

The producer needs a locked compiler. A developer can keep rustup, because the same release from rustup takes the same records.
Linux producers also need Landlock ABI 3 or later to restrict file access.

1. Keep the seed in the signing job. Set `SUBROSA_REMOTE_SIGNING_KEY` there from a private secret.
   Run `sr store publish --verifier ci`. Give other jobs only the public verifier.
2. Set `SUBROSA_REMOTE` to the storage endpoint, a space and the verifier.
   For a shared directory, the endpoint looks like `dir:/mnt/team`.
3. For a push to a protected branch, use the [Subrosa action](run-ci.md) with `run: build --release --locked`.
   Set a distinct `handoff` label for each producer.
4. After the build succeeds, run the same action in a separate signing job. Do not check out the project there.
   Use `run: store publish`, the same label and [`actions: read`](https://docs.github.com/en/rest/actions/artifacts) to retrieve the files.
   Keep write credentials and the seed out of builds and [pull requests](https://docs.github.com/en/actions/reference/security/secure-use).
5. Build the same revision with an empty local store. Use `sr --format json build --release --locked`.
   Look for `remote-cache` with positive `hits`. Zero published records means the signer shared nothing.
   `SR5080` in the log of the producer counts the units that it left out, for each reason.

The store shares eligible native libraries. Binaries and test passes stay separate.
To run compiled tests on another host, [build a test bundle](test-bundle.md).
