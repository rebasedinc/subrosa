# Native qualification

The December 9 release run found a diagnostic difference after all four native gates passed.
Fuzzing passed all 40 targets. Three of four one-hour soaks passed.
The full benchmark follows a successful run on the merged product. [Native records](release-b2f3d06.json)

## Release run on `b2f3d06`

| Platform | Workspace tests passed | Corpus cases passed | Gate seconds |
| --- | ---: | ---: | ---: |
| macOS Arm64 | 1,347 | 269 | 379 |
| Linux x64 | 1,338 | 269 | 554 |
| Linux Arm64 | 1,337 | 269 | 552 |
| Windows x64 | 1,226 | 269 | 921 |

Two additional Windows tests passed in a password logon. Fuzzing ran 780,256 inputs with seed 1.
Each soak used a separate Linux Arm64 machine. A comparison checked the result against a clean build. [Native records](release-b2f3d06.json)

| Soak seed | Result | Completed steps | Clean comparisons in completed run |
| --- | --- | ---: | ---: |
| 1 | Diagnostic difference at step 2,029 | 2,029 | — |
| 2 | Passed | 4,883 | 483 |
| 3 | Passed | 4,441 | 482 |
| 4 | Passed | 4,331 | 482 |

Seed 1 passed the same 35 tests in both stores. Both commands returned exit code 1 for the same injected compile error.
The reused store also reported SR5005 for `cast`, `half`, `zmij`, and `criterion`.
The pinned Linux compiler puts its output path in split debug files and library archives.

Removing the invocation index reproduced the warning locally. The original soak did not record when the index went missing.
The performance branch can recover a missing index from retained result records. It checks the recorded inputs again before it reuses an output.
A changed source or environment still requires a fresh result.

## Invocation index recovery on `040d1a6`

| Platform | Workspace tests passed | Corpus cases passed | Gate seconds |
| --- | ---: | ---: | ---: |
| macOS Arm64 | 1,347 | 269 | 612 |
| Linux x64 | 1,338 | 269 | 563 |
| Linux Arm64 | 1,337 | 269 | 587 |
| Windows x64 | 1,226 | 269 | 933 |

Both Windows password-logon tests passed. The Mac gate formatted two files before it tested them.
Commit `040d1a6` contains that formatting. The three remote gates used the committed tree. [Native gates](gates-040d1a6.json)

After the invocation index went missing, a single-library Linux cross-build recovered its output with zero compiler starts.
The 64-action criterion build reused 51 actions and ran 13. Both completed without SR5005.
With unchanged source files, the ordinary warm build reused 60 of 64 actions. Removing both the index and workspace state gave the same result.
The build script invoked `ar`, which supplied no observation record. The script and three dependent compiles ran in each case.
The regression tests also changed the observed inputs and checked that subrosa compiled again. [Recovery results](split-debug-recovery.json)

A native Linux Arm64 replay used the original semver commit and seed. Its first 2,029 events matched the original event digest.
It completed 2,030 steps and 236 comparisons against clean builds. The test comparison at step 2,029 passed.
After collection, the store occupied 8,091,865,088 physical bytes against its 10,120,985,600-byte budget. The run stopped at the requested step. [Seed 1 replay](native-seed1-replay.json)

## Duplicate script output on `fd168ab`

Two versions of a build script can emit different directives and leave the same empty output directory.
subrosa kept one copy of the directory. In that case, the recovery change also dropped the new invocation index from the disk flush.
The corrected order keeps the index in the flush and publishes it before its result.

The integration test held the machine service's flush and checked its manifest. It failed on `040d1a6` and passed on `fd168ab`.
All five related tests passed. The Windows x64 and Linux x64 test targets type-checked on the Mac.
The full Mac gate passed 1,347 workspace tests and 269 corpus cases in 407 seconds. [Flush verification](publication-flush.json)

## Combined performance and team-store changes

The Mac gate on `3368b7e` passed 1,351 workspace tests and 270 corpus cases in 528 seconds.
The Windows x64 and Linux x64 test targets type-checked on the Mac.
