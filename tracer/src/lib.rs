//! The tracer of subrosa (observed execution).
//!
//! Each build of `sr` embeds its observer libraries. On Unix a private loader link names the record prefix and
//! image token. The initializer restores the caller's loader entry and reads the settings of its tree.
//! Windows passes the settings directly to the suspended image. A nested sr loads its own observer.
//!
//! Each image writes one record at `<prefix><token>`. The token of
//! the first image is `0`, and the token of the child `n` of the image `t` is `t.n`. On Windows, a process of subrosa takes
//! the token `p<ID>-<creation time>` instead, which it reads itself. An image whose record exists already
//! got its token from an image that started it through no call of this library. It takes the name `<token>~<pid>`, and
//! the record of `<token>` names it. The image maps its record into its memory, so a kill loses no event that it wrote
//! (`record.rs`). A record is a header, then a sequence of events, each in a frame of its own. The flags of the header
//! also say whether the image read the realtime clock and whether it requested system entropy that it did not serve,
//! which no event repeats. A test run serves each request for system entropy from the stream of its seed
//! (`entropy.rs`).
//! Each event is a tag byte, then fields that each end with a NUL byte:
//!
//! | Tag | Fields | Event |
//! | --- | --- | --- |
//! | `H` | name, program | The image starts |
//! | `R` | path | It opened the path to read |
//! | `o` | index, size, change time, open time, path | It opened the path to read, and the open gave the identity of its file. Each number has 8 bytes and no NUL byte |
//! | `L` | path | It listed the directory |
//! | `l` | as `o` | It listed the directory, and the open gave the identity of the directory |
//! | `S` | path | It examined the path, which exists |
//! | `m` | operation, length, result, path | It received native file metadata or an error |
//! | `g` | API, class, status, capacity, flags, path | The image could not validate this Windows metadata reply |
//! | `v` | operation, length, result, path | It received metadata from an open the validator cannot repeat |
//! | `A` | path | It looked for the path, which does not exist |
//! | `D` | path | It looked for the path, which the host does not let it reach |
//! | `U` | path | It looked for the path, which exists, and its rights refused the process |
//! | `W` | path | It wrote, created, renamed, or removed the path |
//! | `w` | path | As `W`: it made a directory at the path (Unix) |
//! | `y` | path | As `W`: it made a link at the path, or an entry that can be or hold one (Unix) |
//! | `u` | as `o` | It opened the path to read it and to change it. The open has an event `W` too |
//! | `V` | path | The host refused its write of the path: the rights of the path, or a write rule. On Windows this library holds the rule of a rename check (`windows::refuses`) |
//! | `K` | path | It gave the file of the path another name (a hard link): it read the path and moved its change time |
//! | `E` | name | It read the variable, or can list the environment of a script that lacks a part of it (`[env]`) |
//! | `e` | name | Code that it loaded after its start read the variable, or can list the environment (an empty name) |
//! | `j` | path | It loaded this library after its start, and the library can call another one outside the system |
//! | `N` | address | It made a socket that can reach past the tree (`socket`), used one with the address, or looked up a name |
//! | `Q` | name | It searched `PATH` for the program `name` |
//! | `P` | token, directory, program, count, arguments, optional interpreter | It started the child `token` in `directory`. A fork has no program |
//! | `X` | token, directory, program, count, arguments, optional interpreter | It became another program, the image `token` |
//! | `F` | token | The start of the image `token` failed |
//! | `C` | name | An image took the record `name` with the token of this image |
//! | `G` | prefix | It started a child under the trace of another subrosa, whose records have the prefix |
//! | `O` | prefix | That subrosa gave what the child did, in the events before this one |
//! | `Z` | | The image ended |
//! | `-` | path | No event: a call that could write the path changed nothing, and the host did not refuse it |
//!
//! Each path is absolute. A path under a prefix of `SUBROSA_TRACE_SKIP` (one on each line) is not recorded. The prefixes
//! before the empty line name the directories in which the run makes its files. A link there can lead to an input, so a
//! path that leaves each prefix through one is recorded as its form outside.
//! Bit 7 of the operation of `m` and `v` marks a reply that code which the image loaded after its start received, as
//! a proc macro that rustc loads does (`metadata::LATER`).
//!
//! A socket that can stay inside the tree of the run has events of fixed fields with no NUL byte: `I` (it made a socket
//! of the internet), `Y` (the socket listens), `J` (it connected), `T` (an accept gave it), `B` (it closes), and `M` (the
//! process of the peer of a Unix stream socket). `src/format/trace.rs` gives their fields (`socket.rs`).
//!
//! A subrosa that this library traces, such as one that a test case starts, traces its own runs, so this library does
//! not enter them. It reads the records of each run, then gives its observations to this library through the exported
//! function `sr_observe`, which writes them into the record of that subrosa and closes the `G` of the run with `O`
//! (`record.rs`). A `G` that no `O` closes keeps the result of the run of this trace.
//!
//! On Unix, a static program, a macOS SIP program, or a set-user-ID program can load no tracer.
//! Such programs write no record. An unobserved child stops reuse of a build script. On Linux, subrosa starts in place
//! of a static program, a Go program, or a program that AppArmor confines, and writes its record (see
//! `unix::supervised`). Windows fails the action if injection fails.

// subrosa runs the tracer only as a library in other processes, so it has no unit test: its tests build through subrosa.
#![no_std]
#![cfg(all(
    any(target_os = "linux", target_os = "macos", windows),
    any(target_arch = "x86_64", target_arch = "aarch64"),
    not(test)
))]
#![expect(
    unsafe_code,
    reason = "the tracer takes the place of C library calls in each process of an action"
)]
#![expect(
    clippy::missing_safety_doc,
    reason = "each function that takes the place of a C function keeps the contract of that function"
)]

/// The portable compression function of BLAKE3: a copy of the text `rscrypto::hashes::expert::BLAKE3_PORTABLE_SOURCE`,
/// which a test of subrosa keeps equal to that text. So the copy keeps the format of rscrypto.
#[rustfmt::skip]
#[expect(dead_code, reason = "the text holds each flag of BLAKE3, and the stream of a test run takes four")]
mod blake3;
#[cfg(windows)]
mod case;
#[cfg(target_os = "linux")]
mod elf;
mod entropy;
mod hash;
#[cfg(windows)]
mod inject;
#[cfg(target_os = "macos")]
mod macho;
pub mod metadata;
mod names;
mod record;
#[cfg(unix)]
mod session;
mod socket;
#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
mod wtf8;
