//! Capabilities: what a toolchain can do. Each one derives from the identity and the installed
//! components, so no capability runs a process.

use crate::{
    digest::Sink,
    format::{
        semver::Version,
        state::{Decoder, Persist, Writer},
    },
};

enum Needs {
    /// The rustc change that added it: its release cycle, its merge date, and whether it needs the nightly channel.
    Change {
        cycle: u64,
        merged: &'static str,
        nightly: bool,
    },
    /// An installed component of the host, and whether it needs the nightly channel.
    Component { name: &'static str, nightly: bool },
    /// A program in `lib/rustlib/<host>/bin/gcc-ld` of the sysroot: a C driver that takes it as its linker.
    Wrapper { name: &'static str },
}

/// Each capability with what it needs. The index of a row is its bit, so rows are only ever added.
const SCHEMA: [(&str, Needs); 16] = [
    // rust-lang/rust#62766
    (
        "json-artifacts",
        Needs::Change {
            cycle: 38,
            merged: "2019-07-30",
            nightly: false,
        },
    ),
    // rust-lang/rust#123501
    (
        "check-cfg",
        Needs::Change {
            cycle: 79,
            merged: "2024-04-16",
            nightly: false,
        },
    ),
    // rust-lang/rust#73945
    (
        "unused-externs",
        Needs::Change {
            cycle: 53,
            merged: "2021-04-04",
            nightly: true,
        },
    ),
    // rust-lang/rust#117435: the parallel front end.
    (
        "threads",
        Needs::Change {
            cycle: 75,
            merged: "2023-11-06",
            nightly: true,
        },
    ),
    // rust-lang/rust#81746
    (
        "cranelift",
        Needs::Component {
            name: "rustc-codegen-cranelift-preview",
            nightly: true,
        },
    ),
    // rust-lang/rust#67074: `--extern priv:`.
    (
        "private-deps",
        Needs::Change {
            cycle: 41,
            merged: "2019-12-11",
            nightly: true,
        },
    ),
    // rust-lang/rust#135656
    (
        "hint-mostly-unused",
        Needs::Change {
            cycle: 89,
            merged: "2025-06-19",
            nightly: true,
        },
    ),
    // rust-lang/rust#115358
    (
        "debuginfo-compression",
        Needs::Change {
            cycle: 74,
            merged: "2023-09-09",
            nightly: true,
        },
    ),
    // rust-lang/rust#133138
    (
        "target-modifiers",
        Needs::Change {
            cycle: 86,
            merged: "2025-02-03",
            nightly: false,
        },
    ),
    // What the fact collector needs. The collector in the store, which `rustc-dev` built, counts too.
    (
        "rustc-dev",
        Needs::Component {
            name: "rustc-dev",
            nightly: false,
        },
    ),
    // The lld of the toolchain, through `-B <gcc-ld> -fuse-ld=lld`.
    ("lld", Needs::Wrapper { name: "ld.lld" }),
    // The lld of the toolchain as an MSVC linker: `rust-lld`, which the `lld-link` wrapper runs.
    ("lld-link", Needs::Wrapper { name: "lld-link" }),
    // rust-lang/rust#115717: the stable spelling of `--json=unused-externs-silent`.
    (
        "unused-externs-silent",
        Needs::Change {
            cycle: 79,
            merged: "2024-04-15",
            nightly: false,
        },
    ),
    // rust-lang/rust#137096: `--test-runtool` and `--test-runtool-arg` of rustdoc, which run each doctest through a
    // runner.
    (
        "test-runtool",
        Needs::Change {
            cycle: 88,
            merged: "2025-04-25",
            nightly: false,
        },
    ),
    // rust-lang/rust#87320: `-Zremap-cwd-prefix`, which names no path of the root in the arguments of a compile.
    (
        "remap-cwd-prefix",
        Needs::Change {
            cycle: 57,
            merged: "2021-09-16",
            nightly: true,
        },
    ),
    // rust-lang/rust#163436
    (
        "embed-metadata",
        Needs::Change {
            cycle: 101,
            merged: "2026-10-19",
            nightly: false,
        },
    ),
];

/// The capabilities of one toolchain: a bit for each row of the schema.
#[derive(Clone, Copy, Debug)]
pub struct Capabilities(u32);

/// A stable or beta compiler has every change of its cycle. A nightly has the changes merged before its date.
fn contains_change(release: &Version, date: Option<&str>, cycle: u64, merged: &str) -> bool {
    release.major == 1
        && (release.minor > cycle
            || release.minor == cycle
                && (!matches!(release.pre.as_str(), "nightly" | "dev") || date.is_some_and(|date| date > merged)))
}

/// rust-lang/rust#139453 gives Linux split debug files unique names across incremental sessions.
pub(crate) fn unique_dwo(release: &Version, date: Option<&str>) -> bool {
    contains_change(release, date.filter(|&date| date != "unknown"), 88, "2025-04-11")
}

/// Rustdoc accepts stable source maps from rust-lang/rust#155307 onward.
pub(crate) fn rustdoc_remap(release: &Version, date: Option<&str>) -> bool {
    contains_change(release, date.filter(|&date| date != "unknown"), 97, "2026-05-22")
}

impl Capabilities {
    /// What a toolchain can do. `release` and `date` come from `rustc -vV`. `components` lists the installed
    /// components, one on each line, and `wrappers` the programs of `gcc-ld`.
    pub(super) fn of(
        release: &Version,
        date: Option<&str>,
        host: &str,
        (components, wrappers): (&str, &[&str]),
    ) -> Self {
        let nightly = matches!(release.pre.as_str(), "nightly" | "dev");
        let installed = |name: &str| {
            components
                .lines()
                .any(|line| line.strip_prefix(name).and_then(|rest| rest.strip_prefix('-')) == Some(host))
        };
        let mut bits = 0;
        for (bit, (_, needs)) in SCHEMA.iter().enumerate() {
            let has = match *needs {
                Needs::Change {
                    cycle,
                    merged,
                    nightly: only,
                } => (nightly || !only) && contains_change(release, date, cycle, merged),
                Needs::Component { name, nightly: only } => (nightly || !only) && installed(name),
                Needs::Wrapper { name } => (wrappers.iter()).any(|wrapper| wrapper.trim_end_matches(".exe") == name),
            };
            bits |= u32::from(has) << bit;
        }
        Self(bits)
    }

    /// The name of each capability, and whether this toolchain has it, in schema order.
    pub fn each(self) -> impl Iterator<Item = (&'static str, bool)> {
        (SCHEMA.iter().enumerate()).map(move |(bit, (name, _))| (*name, self.0 >> bit & 1 == 1))
    }
}

impl Persist for Capabilities {
    fn encode(&self, e: &mut Writer<'_, impl Sink>) {
        e.u32(self.0);
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        d.u32().map(Self)
    }
}
