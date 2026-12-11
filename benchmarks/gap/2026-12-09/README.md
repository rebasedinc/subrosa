# December 9 performance follow-up

This study used a development build. [v0.1 release benchmarks](../../README.md)

subrosa built the correct ripgrep revision at all ten commits. Mitts did so at four.
Two Mac worktrees used 198.1 MB of physical storage with subrosa and 407.6 MB with Cargo.
The same subrosa files accounted for 314.3 MB when each clone counted its allocated blocks.
Mac per-file allocation, Windows warm checks, and Linux worktree writes still missed their targets.
[Native qualification](qualification.md)

The initial product baseline was `778878a`. The Linux x64 and Windows x64 diagnostic drivers ran at `39a2f15`.
The Mac used an M1 Pro. Linux used a c8i.xlarge. Windows used a c8i.2xlarge.
Each comparison ran once. A difference within 10% is inconclusive.

| Item | Investigation | Result |
| --- | --- | --- |
| L1 | Ten ripgrep commits | subrosa embedded all ten revisions. Mitts returned six old revisions. [Revision checks](replay.tsv) |
| L2 | First Windows worktree edit | subrosa took 1.290 s and Mitts took 1.442 s. subrosa compiled one action and reused 70. [Windows measurements](windows-x64.jsonl) |
| L3 | Alternative code generators | Forge and Flint replace LLVM. The owner excluded them from the default LLVM comparison. |
| L4 | Cold Mac check | Prefetched ripgrep took 3.10 s offline for 65 actions. The cause of the earlier 5.6 s sample remains unknown. |
| L5 | Missing environment input | A failed build script or proc macro reports the missing variable name and its declaration. The value stays private. |
| L7 | Windows rustls suite | The baseline rejected the result with SR5032. The corrected observer published all 532 passes. Eight tests had an ignore attribute. [Observer results](windows-observer.tsv) |
| L8 | Cold Windows check | Cargo took 8.190 s and subrosa took 8.724 s. The sample did not establish a Defender cost. |
| L9 | Warm Windows check | Cargo took 128.40 ms and subrosa took 61.85 ms. The ratio was 2.08 against a target of 10. |
| L10 | Linux semver edit and test | On one host, `86c7763` took 0.465 s and `778878a` took 0.493 s. Both optimized runs took 0.476 s. [Linux measurements](linux-x64.jsonl) |
| L11 | Windows host variation | Cargo varied by 12% across the December 8 hosts. subrosa varied by about 1%. |

At ripgrep commit `432976d`, the version of `grep-pcre2` changed.
subrosa built the library, ran the script that reads Git HEAD, then compiled and linked `rg`. [Revision checks](replay.tsv)

## Windows input verification

An SDK watcher recorded no writes during either rustls run. The baseline observer reported conflicting listings of five SDK directories.
An NTFS continuation used the first search filter. A named restart used the new filter.
subrosa now preserves the names from an early close and checks directory membership after a named restart.
It records attributes separately for each path. This lets a build script replace its own file with identical bytes. [Native search results](windows-cursor.tsv)

The traced ripgrep check reused all 71 actions and verified 3,721 native metadata inputs. An earlier trace charged 47.1 ms across four native lookup jobs. Jobs can overlap.
A directory listing can return stale attributes or the attributes of a symbolic link.
NTFS can combine changes while a writer holds its handle open. The release design assigns a verified file watcher to the v0.2 coordinator.
[Windows directory search](https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-findfirstfilew) · [NTFS change records](https://learn.microsoft.com/en-us/windows/win32/fileio/change-journal-records)

A native test checked 3,224 headers from Windows SDK 10.0.28000.0. It rotated the order of the three methods across groups.
Two workers took 200.813 ms using full paths and 446.206 ms using 14 open parent directories.
Eight workers took 60.753 ms using full paths. Every method returned identical metadata for every header.
These times cover metadata calls in the test program. The end-to-end 10× target remains open. [Windows SDK measurements](windows-native.json)

A full-build comparison compiled both worker counts. The driver imported the same workspace twice and stopped with SR3001.
The run produced no paired warm measurement. [Windows build comparison](windows-warm-comparison.json)

The corrected Windows comparison used one executable and two independent worktrees. Both warm checks reused all 71 actions.

| Warm ripgrep check | Wall time | Process CPU time |
| --- | ---: | ---: |
| Cargo | 89.93 ms | 15.63 ms |
| subrosa, two I/O workers | 51.97 ms | 46.88 ms |
| subrosa, eight I/O workers | 42.11 ms | 156.25 ms |

Eight workers saved 9.86 ms and used 3.33 times the subrosa process CPU. The wall-time ratio against Cargo reached 2.14.
The product keeps two workers. [Paired Windows checks](windows-warm-verified.json)

## L6. Twelve worktrees

The original 100-crate study reported 356 subrosa starts and 250 Mitts starts. Seven crates accounted for 97 of the 106 apparent extra starts. [Original study](../linux-x64/20261209T001932Z-46759/baselines/linux-c8i-2xlarge/study.jsonl)

The first Linux study counted 17 subrosa actions for `ntapi` 0.4.3. Four compiled Rust code and thirteen ran build scripts.
A workspace build script receives its worktree path. Linux native code can read that environment without calling a traced function.
subrosa therefore keeps that script result in its own worktree. Both package libraries compiled once. [Linux process environment](https://linuxman7.org/linux/man-pages/man7/environ.7.html)

The previous Mitts counter omitted build-script compilers. A Mac compiler wrapper recorded two library compiles and two build-script compiles with Mitts caching enabled.
The corrected study counted four compiler starts for Mitts and four for subrosa. [Compiler launch record](macos-compiler-count.json)

On Linux, flushing writes after prefetch separated 117,477,376 allocated source bytes from the build.
The builds wrote 7,806,976 device bytes with subrosa, 2,187,264 with Mitts, and 23,588,864 with Cargo.
After writeback, workspace state occupied 1,302,528 bytes, final outputs occupied 1,400,832 bytes, and temporary files occupied zero bytes.
Before writeback, temporary files occupied 8,478,720 bytes. Directory totals can count a hard link in multiple areas. [Device writes](linux-writes.tsv) · [Store inventory](linux-store-phases.tsv)

Linux charged 12,627,968 write bytes to the subrosa processes and 11,071,488 to Mitts.
Linux also recorded 1,060,864 canceled write bytes for subrosa and 10,326,016 for Mitts.
The process counters and the device counters measure different events. [Writeback measurements](linux-writes.tsv)

A second Linux x64 run traced all 12 clients. Both tools compiled the two libraries and the two build-script executables once.
subrosa ran the workspace build script 12 times and the registry build script once.
Compiler output paths received 7,499,704 bytes in write calls. Workspace state received 1,049,411 bytes.
The 63 nonempty state files had distinct contents. The trace counts successful writes and excludes mapped writes and filesystem metadata.
The earlier device counters include physical writes. The difference against Mitts remains open. [Linux file writes and compiler launches](linux-x64-native.json)

## L12. Mac lock generation

The original benchmark measured 0.509 s for Cargo and 2.470 s for subrosa. It retained the subrosa fuzz lock and timed only Cargo's primary workspace.
Network route also mattered. Two registry addresses delivered the same bytes in 0.448 s and 1.854 s.

The corrected benchmark removes both locks and measures both workspaces when the import declares a fuzz workspace.
On one fixed live registry address, Cargo generated both locks in 2.377 s. subrosa generated both in 0.550 s.
Cargo used two TLS connections and subrosa used one. Both fuzz locks added `libfuzzer-sys 0.4.13`.
A local origin with 60 ms latency and a shared 2 MiB/s response limit honored HTTP validators. Cargo took 2.351 s and subrosa took 2.053 s. [Network measurements](macos-network.tsv)

On December 9, `cargo xtask lab quick lock` generated both locks through the ordinary live registry route.
Cargo took 2.422 s and subrosa took 0.617 s. The wall-time ratio was 3.925 against a target of 1. [Mac quick benchmarks](macos-quick.jsonl)

## L13. Mac worktree storage

The measurement includes both worktrees' targets and the subrosa store. It counts each physical APFS block once.
The retained uncompressed contents contain at least 217,563,136 bytes of distinct nonzero pages. Half of Cargo's footprint was 203,816,960 bytes.
Sharing identical uncompressed pages cannot reach that target for this workload. [Earlier measurements](macos-worktree.jsonl) · [Compression measurements](macos-compression.tsv)

subrosa uses AppleArchive to compress private libraries, metadata, and build-script executables before publication.
It verifies the bytes, permissions, and space saving before it installs a file. Released metadata keeps its inode. [AppleArchive](https://developer.apple.com/documentation/applearchive?language=objc)

| Two ripgrep worktrees | Physical bytes | First build | First build CPU |
| --- | ---: | ---: | ---: |
| Cargo reference | 407,633,920 | — | — |
| subrosa without compression | 247,132,160 | 4.693 s | 26.958 s |
| subrosa archive pilot | 201,068,544 | 5.326 s | 28.903 s |
| subrosa release candidate | 198,111,232 | 5.293 s | 29.507 s |

The focused run used `e3687c9`. The ratio of physical bytes was 2.06. subrosa accounted for 314,277,888 bytes across individual files. The per-file allocation and the physical allocation each fell by 49,020,928 bytes. Compression added 0.600 s to the first build.
The two source edits took 0.538 s and 0.538 s with compression. They took 0.557 s and 0.546 s without it.
Each edit compiled one action and reused 64. Changing the commit also reran the build script that reads HEAD.
Each warm build reused all 65 actions. All three subrosa stores verified 215 records and 124 trees. [Paired worktree runs](macos-publication-pilot.json) · [Release candidate](macos-publication.json)

The canonical `cargo xtask lab quick worktree` run used `040d1a6`. Cargo allocated 436.4 MB across files and subrosa allocated 314.3 MB.
The allocation ratio was 1.389 against a target of 2. APFS counted 407.0 MB and 198.1 MB in physical blocks.
That ratio was 2.055. Including the tool homes raised the physical ratio to 2.252. The per-file target required a further 96.1 MB saving. [Mac quick benchmarks](macos-quick.jsonl)

A later trial compressed private incremental files and attempted to compress signed executables. File allocation reached 278.3 MB and physical storage reached 162.1 MB.
The file allocation ratio was 1.569, leaving 60.0 MB above the target. The first edit took 1.026 s and the next took 0.908 s.
The qualified build took 0.564 s and 0.573 s for those edits. The trial missed both edit targets against Cargo.
One retained signed executable fell from 14.67 MB to 4.33 MB. Its bytes, permissions, owner, group, and extended attributes matched. Its signature verified.
The release keeps its earlier compression policy. [Rejected storage trial](macos-incremental-trial.json) · [Qualified Mac results](macos-quick.jsonl)
