# Subrosa compared with Cargo

[Read the v0.2 phase comparisons](raw/v0.2/comparisons.md) for Linux x64, Linux Arm64, and Windows x64 at `04f0ce2`.

## Subrosa v0.1 compared with Cargo

A win takes over 10% less elapsed time than Cargo. A loss takes over 10% more. A tie falls within that band.
Each daily phase ran once. The ranking counts the ten-checkpoint replay once, using its total. It excludes comparisons between two Subrosa configurations.

| Platform | Daily workflows | Ranked phases | Wins | Ties | Losses |
| --- | --- | --- | --- | --- | --- |
| macOS Arm64 | 12/12 | 31 | 22 | 7 | 2 |
| Linux x64 | 10/12 | 29 | 17 | 11 | 1 |
| Linux Arm64 | 1/12 | 4 | 4 | 0 | 0 |
| Windows x64 | 0/12 | 0 | 0 | 0 | 0 |

## Cold project builds

Four of ten projects completed on the M1 Pro. The remote cold suite completed zero of thirty project pairs. Each cell gives Cargo first and Subrosa second.

| Project | Elapsed (s) | CPU (s) | Peak memory (MiB) | Host writes (MiB) |
| --- | --- | --- | --- | --- |
| semver | 1.257 / 0.736 | 1.01 / 0.85 | 105.7 / 65.7 | 10.4 / 7.5 |
| ripgrep | 6.519 / 5.906 | 30.14 / 31.64 | 764.2 / 601.5 | 269.4 / 279.0 |
| tokio | 7.001 / 4.374 | 20.84 / 15.17 | 629.6 / 520.7 | 241.7 / 130.8 |
| image | 14.519 / 13.606 | 65.74 / 70.01 | 1093.2 / 903.6 | 709.0 / 511.2 |

Semver and Tokio exceeded the 10% threshold. Ripgrep and image finished within 10%. These four projects give no full-corpus ranking.

## Limits

On the M1, the cold ripgrep check took 5.000 s with Cargo and 7.155 s with Subrosa.
The cold release build took 14.742 s with Cargo and 16.734 s with Subrosa.
On Linux x64, editing and testing semver took 352 ms with Cargo and 428 ms with Subrosa.
Windows produced no release timing pair. Both tools passed the `+crt-static` flag check with different compilers.
The v0.1 campaign produced no Bevy CI runner-minute comparison or new measurements against other build tools.

[All release measurements](README.md) · [Raw samples](raw/v0.1/measurements.jsonl) · [Earlier competitor comparisons](hero/README.md) · [Earlier cold-build study](raw/2026-12-10/additional/follow-up.md)
