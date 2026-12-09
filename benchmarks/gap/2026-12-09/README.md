# December 9 performance follow-up

Subrosa produced the checked-out ripgrep revision at all ten commits. Mitts produced it at four.
The Windows first edit built one action and reused 70. The Windows warm check and macOS worktree storage still missed their targets.

The product baseline was `778878a`. The Linux x64 and Windows x64 drivers recorded diagnostics at `39a2f15`.
The Mac used an M1 Pro. Linux used a c8i.xlarge. Windows used a c8i.2xlarge.
Each distinct comparison ran once. A difference within 10% is inconclusive.

## Build and test time

| Item | Workload | Result |
| --- | --- | --- |
| L1 | Ten ripgrep commits | Subrosa embedded the current revision ten times. Mitts reused six obsolete binaries. The times cover different work. |
| L2 | First worktree edit | Windows took 1.290 s with Subrosa and 1.442 s with Mitts. One action compiled `rg`. The other 70 reused their outputs. |
| L3 | Alternative code generators | Forge and Flint use a different code generator. The original comparison with LLVM remains in the December 8 report. |
| L4 | Mac cold check | An offline check of prefetched ripgrep took 3.10 s for 65 actions. No other Rust compilation ran. The cause of the earlier 5.6 s sample remains unknown. |
| L5 | Missing shell variables | A failing build script or proc macro reports the missing variable name and its declaration. The diagnostic omits the value. |
| L7 | Windows rustls suite | The baseline rejected 532 passing tests with SR5032. On the same host the corrected observer published all 532 passes. Eight tests were ignored. |
| L8 | Windows cold check | Cargo took 8.190 s. Subrosa took 8.724 s. The sample does not establish a scanner cost. |
| L9 | Windows warm check | Cargo took 128.40 ms. Subrosa took 61.85 ms. The ratio was 2.08 against a target of 10. |
| L10 | Linux semver edit and test | On one host, `86c7763` took 0.465 s and `778878a` took 0.493 s. With optimized dependencies both took 0.476 s. |
| L11 | Windows host variation | The two December 8 hosts differed by 12% for Cargo and about 1% for Subrosa. The edit comparison remains inconclusive. |

At ripgrep commit `432976d`, the version of `grep-pcre2` changed from 0.1.9 to 0.1.10.
Subrosa compiled the library, ran the script that reads Git HEAD, and compiled and linked `rg`.
Another edit with an observable result took 1.797 s with Subrosa and 1.847 s with Cargo on Windows.
On Linux the same edit took 0.448 s and 0.490 s. [Commit-by-commit results](replay.tsv), [Windows samples](windows-x64.jsonl), [Linux samples](linux-x64.jsonl)

The Windows SDK watcher recorded no changes during either rustls run. The baseline observer reported conflicting listings of five SDK directories.
The corrected observer tracks the start of each scan and preserves the entries observed before an early close.
In an untraced NTFS call, a continuation kept the first filter. A named restart selected the new filter.
A restart from `one.txt` to an absent file returned `STATUS_NO_MORE_FILES`. The same call found an existing second file.
Subrosa checks directory membership for a named restart. [Native call results](windows-cursor.tsv)
MSVC searches keep file attributes by path. A build script can replace its own file with identical bytes and retain its result.
An experimental combined digest rejected that case on Windows. The observer keeps directory membership and file metadata separate.
The first corrected observer recorded 3,731 native metadata inputs in a traced warm ripgrep check.
That check took 57 ms internally. The original timed comparison used a different host.
[Windows qualification](windows-observer.tsv), [Microsoft directory query contract](https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/ntifs/nf-ntifs-ntquerydirectoryfile)

## Twelve worktrees

L6 measured twelve fresh checkouts of `ntapi` 0.4.3 on Linux.
The first report counted 17 Subrosa actions. Four compiled Rust code. Thirteen ran build scripts.
Mitts reported two compiler starts. Its counter covers different work from the original Subrosa counter.
The Subrosa builds took 0.269 s. The Mitts builds took 0.418 s.

The first Subrosa sample attributed 119,623,680 device bytes to the build. Prefetch had already allocated 117,477,376 bytes of sources.
Draining device writes between phases gave 7,806,976 build bytes for Subrosa, 2,187,264 for Mitts and 23,588,864 for Cargo.
Linux charged 12,627,968 bytes to Subrosa and its waited-for children. It reported 1,060,864 cancelled bytes separately.
The remaining difference with Mitts is real for this sample. This crate alone cannot establish the total for 100 crates. [Phase measurements](linux-writes.tsv)

## Lock generation

L12 measured 0.509 s for Cargo and 2.470 s for Subrosa against the live registry.
A fresh local HTTP/2 mirror took 0.2615 s for Cargo and 0.1304 s for Subrosa.
The resolvers selected 49 and 61 package versions respectively.
Two CDN addresses served the same 3,556,928 bytes in 0.448 s and 1.854 s.
Both transfers used one HTTP/2 connection. The route of the original run remains unknown. [Network measurements](macos-network.tsv)

## Worktree storage

L13 counts the targets of both tools and their build stores. The original Subrosa store and targets occupied 276,193,280 distinct bytes on APFS.
The store now shares matching pages between successive linked executables. The measured targets and store occupied 247,185,408 distinct bytes.
Cargo occupied 407,633,920 distinct bytes. The physical ratio was 1.65 against the target of 2.
The per-file allocation ratio was 1.20. APFS can report the same allocation for multiple clones. [Worktree samples and binary digest](macos-worktree.jsonl)

The Mac’s built-in filesystem compression copied a 17,936,038-byte compiler dependency graph without changing its bytes.
Both files occupied 17,936,384 bytes. This operation gave no storage saving on the test volume.
