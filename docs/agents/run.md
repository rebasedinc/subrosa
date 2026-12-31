# sr run

Build and execute a program with `sr --format json run --locked -p PACKAGE -- ARGS...`.
Apply the [shared options](build-inputs.md). Confirm permission to execute the program and its side effects.

Select a binary with `--bin NAME` or an example with `--example NAME`.
Otherwise use the package default or sole binary. Resolve missing or ambiguous executables (`SR4006`) explicitly.
Arguments after `--` belong to the program.

Check the build and expected artifact. Preserve `stdout` and `stderr` records in order. Decode `text` or `base64` per chunk.
Join the bytes of each stream, because two `base64` records can hold one split character.
Require the expected program output, process status and final `exit.code`. A Unix signal can produce `exit.signal`.
A successful compile can precede a nonzero program exit.
