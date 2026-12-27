//! The keys of the configuration of the machine.

use super::ConfigKey;

pub(super) const KEYS: &[ConfigKey] = &[
    ConfigKey {
        name: "store",
        summary: "The directory of the store: outputs, their records, and engine state. The default is `subrosa` in the \
                  cache directory of the user. An empty value keeps no state",
        env: Some("SUBROSA_STORE"),
    },
    ConfigKey {
        name: "advisory-trust",
        summary: "The advisory verifier key, first trusted sequence and approved HTTPS sources, separated by spaces",
        env: None,
    },
    ConfigKey {
        name: "advisory-dir",
        summary: "The absolute directory of the signed advisory note and its archives outside the project",
        env: None,
    },
    ConfigKey {
        name: "link-trust",
        summary: "The public release verifier, expected target triple and toolchain SHA-256 digest, separated by spaces",
        env: None,
    },
    ConfigKey {
        name: "review-trust",
        summary: "The sorted comma-separated review criteria and up to 32 auditor verifier keys, separated by spaces",
        env: None,
    },
    ConfigKey {
        name: "review-dir",
        summary: "The absolute directory of signed reviews outside the project. Name each file `<archive-sha256>.note`",
        env: None,
    },
    ConfigKey {
        name: "remote",
        summary: "The team record endpoint and public verifier key, separated by a space",
        env: Some("SUBROSA_REMOTE"),
    },
    ConfigKey {
        name: "remote-required",
        summary: "Fail the build when the configured team store is unavailable",
        env: Some("SUBROSA_REMOTE_REQUIRED"),
    },
    ConfigKey {
        name: "verify-sample",
        summary: "Rebuild one in N team hits on protected producers. The default is 1/64",
        env: Some("SUBROSA_VERIFY_SAMPLE"),
    },
    ConfigKey {
        name: "remote-stage",
        summary: "The private handoff directory for a protected branch build and its separate signing job",
        env: Some("SUBROSA_REMOTE_STAGE"),
    },
    ConfigKey {
        name: "jobs",
        summary: "The most actions and tool threads that run at once. The default is the available parallelism",
        env: Some("SUBROSA_JOBS"),
    },
    ConfigKey {
        name: "generated-paths",
        summary: "Source names for generated files in local incremental builds. The default `versioned` keeps compiler work when \
                  the output directory changes. `canonical` gives the same displayed name across generations",
        env: Some("SUBROSA_GENERATED_PATHS"),
    },
    ConfigKey {
        name: "index",
        summary: "The index of the `crates-io` registry: the URL of a sparse index, or a directory in its \
                  layout. An empty value names none",
        env: Some("SUBROSA_INDEX"),
    },
    ConfigKey {
        name: "dist",
        summary: "The dist of Rust: its URL, by default `https://static.rust-lang.org/dist`, a mirror of it, or a \
                  directory in its layout. `subrosa.lock` records the build toolchain from its channel \
                  manifest. subrosa installs that toolchain from the dist when no machine key names it and rustup \
                  holds no `rustc` of it with the standard library of the host and each component of the root \
                  `[toolchain] components`. A toolchain of rustup takes only the standard library of another target \
                  from the dist. An empty value names none",
        env: Some("SUBROSA_DIST"),
    },
    ConfigKey {
        name: "releases",
        summary: "The URL of the releases of sr on GitHub, or a directory with the signed archives of one release. \
                  The default is the releases of `github.com/rebasedinc/subrosa`",
        env: Some("SUBROSA_RELEASES"),
    },
    ConfigKey {
        name: "toolchains.<name>",
        summary: "The sysroot of a local toolchain, such as a build of the compiler, for the toolchain `<name>` \
                  that `subrosa.lock` records, for the channel `<name>`, or for the custom toolchain `<name>`. Its \
                  identity is local",
        env: None,
    },
    ConfigKey {
        name: "tls-roots",
        summary: "A PEM bundle of the roots that TLS trusts, in place of the store of the host",
        env: Some("SUBROSA_TLS_ROOTS"),
    },
    ConfigKey {
        name: "registries.<name>.mirror",
        summary: "The URL of a sparse index that subrosa reads in place of the index of the registry `<name>` of \
                  `[registries]`, with its archives. A mirror never changes a lock",
        env: None,
    },
    ConfigKey {
        name: "registries.<name>.log",
        summary: "The checksum log URL and verifier key for this registry. Append a quorum and witness keys to require \
                  independent signatures for each version that enters the lock",
        env: None,
    },
    ConfigKey {
        name: "registries.<name>.credential-provider",
        summary: "The credential provider of the registry `<name>`, as Cargo runs it (protocol v1): a program \
                  and its arguments, `cargo:token-from-stdout` and a program, a keychain of Cargo, or \
                  `cargo:token`, which reads only the token variable of the registry",
        env: None,
    },
    ConfigKey {
        name: "net-driver",
        summary: "`epoll` takes the readiness driver of Linux in place of io_uring. Other hosts have one driver. \
                  `sr query config` names the driver in use, and why",
        env: Some("SUBROSA_NET_DRIVER"),
    },
    ConfigKey {
        name: "store-size",
        summary: "The most physical bytes of the store: a whole number and `KiB`, `MiB`, `GiB`, or `TiB`, or `0`. \
                  The default is the larger of a quarter of the filesystem and the working set of a day, at most \
                  twice that working set. Past 95% of it, a build frees space until the store is at 90%, and a \
                  sweep at the close ends at four fifths of it. Only a worktree where a command runs keeps its \
                  outputs past it. Each other worktree gives back its outputs and its `target/**/deps/`, oldest use \
                  first",
        env: Some("SUBROSA_STORE_SIZE"),
    },
    ConfigKey {
        name: "store-free",
        summary: "The least free bytes of the filesystem of the store: a whole number and `KiB`, `MiB`, `GiB`, or \
                  `TiB`, or `0`. The default is 2% of the filesystem, from 1 GiB to 4 GiB. Below it, a command \
                  sweeps the store first. Below half of it, a build frees space, and below a quarter of it, a build \
                  waits while it can free space, and then fails",
        env: Some("SUBROSA_STORE_FREE"),
    },
    ConfigKey {
        name: "publish-wait",
        summary: "The longest wait of `sr publish` and `sr yank` for the index to show each change: a whole \
                  number of seconds and `s`. The default is `60s`, and `0s` waits for nothing",
        env: Some("SUBROSA_PUBLISH_WAIT"),
    },
    ConfigKey {
        name: "offline",
        summary: "`true` uses no network: subrosa reads only what the store holds, and names each item that it lacks \
                  (SR7007). `--offline` sets it for one run",
        env: Some("SUBROSA_OFFLINE"),
    },
];
