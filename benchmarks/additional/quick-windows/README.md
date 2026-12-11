# Repeated default workflows on Windows x64

This study used a development build. [v0.1 release benchmarks](../../README.md)

subrosa executable BLAKE3 digest `33f623964b3839cacbc6224e66cc7f377ba9a932f2952c82cc6789b225d7fe22`.

The Windows runner used the corrected worktree reservation. It rebuilt the executable from the candidate's product sources.
The rebuilt executable has a different digest from the daily run.

Each trial invoked the same single-pair command from the daily suite. Both tools used the default project settings.
Each invocation restarts the tool order. A multi-trial command alternates the tool order. The tables give median values across completed invocations.
Each cell gives the comparison tool first and subrosa second. Disk writes cover the whole device. A dash marks a missing or incompatible counter.

[Commands, host, counters, and individual trials](pairs.jsonl.gz)

| Workflow | Completed | Command exits in trial order |
| --- | ---: | --- |
| edit | 3 | 0, 0, 0 |
| build | 3 | 0, 0, 0 |
| test | 3 | 0, 0, 0 |
| worktree | 3 | 0, 0, 0 |
| release | 3 | 0, 0, 0 |
| replay | 2 | 0, 0 |

| Workflow | Measurement | Comparison | Pairs | Wall seconds | CPU seconds | Peak MiB | Device writes (MiB) |
| --- | --- | --- | ---: | ---: | ---: | ---: | ---: |
| edit | ripgrep body edit | cargo | 3 | 1.414 / 1.249 | 1.844 / 1.516 | 279.7 / 203.9 | 56.3 / 61.1 |
| edit | ripgrep signature edit | cargo | 3 | 1.871 / 1.809 | 2.469 / 2.391 | 283.5 / 265.1 | 71.9 / 76.7 |
| build | ripgrep cold build, defaults | cargo | 3 | 12.761 / 12.080 | 46.891 / 49.969 | 1362.1 / 1114.2 | 332.6 / 422.7 |
| build | ripgrep warm no-op build, defaults | cargo | 3 | 0.123 / 0.143 | 0.125 / 0.078 | 13.0 / 6.8 | 0.5 / 1.1 |
| build | ripgrep clean rebuild, defaults | cargo | 3 | 11.603 / 0.260 | 46.375 / 0.203 | 1379.6 / 7.3 | 264.8 / 1.2 |
| build | ripgrep edit, build, defaults | cargo | 3 | 1.400 / 1.301 | 1.625 / 1.703 | 282.3 / 197.3 | 56.1 / 61.1 |
| test | semver cold test, defaults | cargo | 3 | 12.962 / 13.687 | 50.781 / 52.391 | 1491.3 / 1216.1 | 294.3 / 347.0 |
| test | semver warm test, defaults | cargo | 3 | 0.538 / 0.648 | 1.031 / 0.703 | 653.8 / 185.7 | 3.0 / 2.0 |
| test | semver warm test with no reuse, defaults | cargo | 3 | 0.534 / 0.462 | 1.094 / 0.938 | 646.7 / 277.5 | 1.9 / 1.7 |
| test | semver edit, test, defaults | cargo | 3 | 1.327 / 0.896 | 3.125 / 1.766 | 649.8 / 235.7 | 34.0 / 16.0 |
| worktree | ripgrep worktree 1 build | cargo | 3 | 13.151 / 11.944 | 46.766 / 49.859 | 1402.9 / 1175.2 | 346.6 / 421.1 |
| worktree | ripgrep worktree 2 build | cargo | 3 | 11.890 / 1.040 | 45.594 / 0.359 | 1397.0 / 14.6 | 261.7 / 36.5 |
| worktree | ripgrep worktree 2, first edit in a new worktree | cargo | 3 | 1.313 / 2.607 | 1.484 / 4.469 | 279.8 / 289.1 | 56.3 / 77.0 |
| worktree | ripgrep worktree 2, edit again | cargo | 3 | 1.326 / 1.221 | 1.422 / 1.641 | 283.4 / 199.7 | 56.0 / 61.1 |
| worktree | ripgrep worktree 2, undo | cargo | 3 | 1.312 / 0.083 | 1.547 / 0.094 | 279.7 / 7.2 | 55.9 / 35.5 |
| worktree | ripgrep worktree 1, branch switch to a built commit | cargo | 3 | 1.335 / 0.106 | 1.391 / 0.094 | 279.4 / 7.2 | 56.1 / 1.3 |
| worktree | ripgrep worktree 1, build from an empty target/ | cargo | 3 | 11.665 / 0.271 | 45.594 / 0.234 | 1386.6 / 7.0 | 255.0 / 0.3 |
| release | ripgrep cold build, release | cargo | 3 | 25.336 / 26.086 | 136.906 / 140.234 | 1478.7 / 1199.1 | 230.4 / 306.0 |
| replay | ripgrep replay 324f7efe5ce92da0c938291fb69a8027cc2b12a8 | cargo | 2 | 12.436 / 11.616 | 45.852 / 48.680 | 1412.5 / 1114.7 | 327.9 / 393.9 |
| replay | ripgrep replay d5b85d44057ff729a89be9c6549958c45d95aa99 | cargo | 2 | 0.121 / 2.534 | 0.125 / 4.648 | 13.1 / 294.7 | 1.2 / 77.0 |
| replay | ripgrep replay e988d4b6182dbd62d9cba636a37140d6885360dc | cargo | 2 | 10.920 / 10.299 | 37.578 / 40.883 | 1080.6 / 1108.6 | 262.7 / 350.1 |
| replay | ripgrep replay f03c67e94f311aff0a24858f71bbc53dcd567422 | cargo | 2 | 1.429 / 2.542 | 1.688 / 4.609 | 280.3 / 295.4 | 57.0 / 76.5 |
| replay | ripgrep replay 28c687d630f1491ccdea078a9be56b4cdc124519 | cargo | 2 | 5.614 / 4.757 | 8.281 / 8.938 | 438.3 / 427.0 | 115.5 / 122.0 |
| replay | ripgrep replay 40ffc6e0bd990ba6e56702ed1ec519b7ad96a1e7 | cargo | 2 | 5.127 / 4.342 | 6.047 / 6.242 | 294.6 / 289.4 | 94.7 / 101.2 |
| replay | ripgrep replay 41e0ae702bcbd47b093a33ee73f1497aa4ed20d6 | cargo | 2 | 4.706 / 3.847 | 7.258 / 7.547 | 421.2 / 389.0 | 99.1 / 106.7 |
| replay | ripgrep replay 432976d69cdff36d5a0d6845b093cf3f67262b43 | cargo | 2 | 0.487 / 2.602 | 0.383 / 4.836 | 129.9 / 289.6 | 3.2 / 78.8 |
| replay | ripgrep replay 576005b322c41174bb21d76122b1411e5d983402 | cargo | 2 | 4.480 / 3.626 | 5.797 / 6.242 | 301.5 / 294.8 | 86.3 / 92.9 |
| replay | ripgrep replay d798261924bbf0327d5477884032779dfd7c2f22 | cargo | 2 | 0.125 / 2.587 | 0.109 / 4.445 | 13.0 / 292.3 | 0.5 / 161.7 |
| replay | ripgrep replay total | cargo | 2 | 45.445 / 48.752 | 113.117 / 137.070 | 1412.5 / 1114.7 | 1047.9 / 1560.8 |

The lease ended before the driver returned a result for replay trial 3.
