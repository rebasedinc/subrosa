# Windows x64 exclusions

The Windows driver started all 18 commands. It accepted 16 and exited with status 1.
The [command receipts](windows-c8i-2xlarge/steps.jsonl) include both failures.
Neither failed command supplied a timing pair or a disk comparison.

## Zed

Subrosa stopped while preparing Git sources for [Zed 76659a5](https://github.com/zed-industries/zed/tree/76659a55a8c10ed355a070f8764a0b1733e3c115).
It reported [SR8005 for two dependencies](windows-c8i-2xlarge/cold-zed-errors.txt) before the build timer started.

The [Git reader](https://github.com/rebasedinc/subrosa/blob/04f0ce2e76efcfd96709e2a202fbfe6ba9185adc/src/vcs/git.rs#L413-L449) requests each commit and the file objects with `git cat-file --batch --buffer`.
The [process supervisor](https://github.com/rebasedinc/subrosa/blob/04f0ce2e76efcfd96709e2a202fbfe6ba9185adc/src/sys/process/mod.rs#L1394-L1396) reported incomplete output after Git exited with status zero.
The log does not identify which output stream remained incomplete or why.

After the benchmark, Git 2.56.1.windows.1 read both commits directly from the retained Subrosa store with network access to Git origins disabled.
Each revision matched the [Zed lockfile](https://github.com/zed-industries/zed/blob/76659a55a8c10ed355a070f8764a0b1733e3c115/Cargo.lock).
The check verified each object ID, type, declared length and record boundary.
It found no missing objects or trailing bytes. [Direct Git results](windows-c8i-2xlarge/zed-objects.json)

| Dependency | Revision | File objects | Batch bytes |
| --- | --- | ---: | ---: |
| nvim-rs | `764dd270c642f77f10f3e19d05cc178a6cbe69f3` | 61 | 214,887 |
| wasm_thread | `0cf96c7708dfb97ccf3da50347e25edcf75d6937` | 33 | 68,701 |

## Iggy

The Windows host passed the static `hwloc` check. Both tools fetched sources for [Iggy 71f2961](https://github.com/apache/iggy/tree/71f29618ba04917fded0ef5cd085c206fef0ee49).
Rust 1.98.0 rejected the server build under Subrosa with [SR5003](windows-c8i-2xlarge/cold-iggy-errors.txt).

The pinned [journal source](https://github.com/apache/iggy/blob/71f29618ba04917fded0ef5cd085c206fef0ee49/core/journal/src/file_storage.rs#L24) imports `std::os::fd::AsFd`.
The [message bus](https://github.com/apache/iggy/blob/71f29618ba04917fded0ef5cd085c206fef0ee49/core/message_bus/src/fd_transfer.rs#L37) imports `std::os::unix::io`.
The Windows target lacks these Unix interfaces. The comparison keeps the pinned project and package unchanged.
