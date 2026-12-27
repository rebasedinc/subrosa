//! Profiles: the codegen settings of each unit. A profile gives one set to each class of unit on each
//! target, from the built-in defaults and the `[profile]` tables of the root.

use std::io;

use crate::{
    diagnostic::Diagnostic,
    engine::{Cx, Failure, resource},
    format::cfg::Condition,
    model::{Interner, Names, Sym},
    project::{BUILTIN_PROFILES, Profile, ProfileSettings, TargetFlags},
    toolchain::Facts,
};

/// The codegen settings of a unit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Codegen {
    /// `0` to `3`, `s`, or `z`.
    pub opt_level: &'static str,
    /// `none`, `line-directives`, `line-tables`, `limited`, or `full`.
    pub debug: &'static str,
    /// The split debug layout of the profile. Each planned unit keeps only a supported layout.
    pub split_debuginfo: Option<&'static str>,
    /// `off`, `thin`, or `fat`.
    pub lto: &'static str,
    /// Codegen units. Zero lets rustc merge small units with its automatic count.
    pub codegen_units: u32,
    /// The target default before planning, then `unwind` or `abort`.
    pub panic: Option<&'static str>,
    /// Strip symbols.
    pub strip: bool,
    /// Integer overflow checks.
    pub overflow_checks: bool,
    /// `debug_assert!` and `cfg(debug_assertions)`.
    pub debug_assertions: bool,
    /// Keep frame pointers.
    pub frame_pointers: bool,
    /// The target linker shared by rustc and rustdoc.
    pub linker: Option<Sym>,
    /// Extra rustc flags, in order.
    pub rustflags: Vec<Sym>,
    /// Coverage instrumentation (`-C instrument-coverage`): the first-party class of the profile `coverage`.
    /// No manifest key sets it.
    pub coverage: bool,
}

impl Codegen {
    /// The compiler arguments in manifest order.
    pub(crate) fn flags<'a>(&self, names: &'a Interner) -> impl ExactSizeIterator<Item = &'a str> {
        self.rustflags.iter().map(move |&flag| names.text(flag))
    }

    /// Takes each key that `layer` sets. Its flags come after the flags before it, as symbols of `names`.
    ///
    /// # Errors
    ///
    /// The names cannot take a flag.
    pub(super) fn apply(&mut self, names: &Names, layer: &ProfileSettings) -> io::Result<()> {
        self.opt_level = layer.opt_level.unwrap_or(self.opt_level);
        self.debug = layer.debug.unwrap_or(self.debug);
        self.split_debuginfo = layer.split_debuginfo.or(self.split_debuginfo);
        self.lto = layer.lto.unwrap_or(self.lto);
        self.codegen_units = layer.codegen_units.unwrap_or(self.codegen_units);
        self.panic = layer.panic.or(self.panic);
        self.strip = layer.strip.unwrap_or(self.strip);
        self.overflow_checks = layer.overflow_checks.unwrap_or(self.overflow_checks);
        self.debug_assertions = layer.debug_assertions.unwrap_or(self.debug_assertions);
        self.frame_pointers = layer.frame_pointers.unwrap_or(self.frame_pointers);
        for flag in &layer.rustflags {
            self.rustflags.push(names.intern(flag)?);
        }
        Ok(())
    }
}

/// The classes of units, in the order of the settings that [`resolve`] and [`on`] give.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Class {
    /// A target unit of a member.
    FirstParty,
    /// A target unit of a third-party package.
    Dependency,
    /// A build script, a proc macro, or an input of one.
    Host,
}

/// The settings of the built-in profile `base`, and the defaults of its dependencies.
fn builtin(base: &str) -> (Codegen, ProfileSettings) {
    let debuggable = Codegen {
        opt_level: "0",
        debug: "full",
        split_debuginfo: None,
        lto: "off",
        codegen_units: 0,
        panic: None,
        strip: false,
        overflow_checks: true,
        debug_assertions: true,
        frame_pointers: false,
        linker: None,
        rustflags: Vec::new(),
        coverage: false,
    };
    let optimized = Codegen {
        opt_level: "3",
        debug: "none",
        overflow_checks: false,
        debug_assertions: false,
        ..debuggable.clone()
    };
    match base {
        "dev" | "test" => {
            let dependencies = ProfileSettings {
                opt_level: Some("1"),
                debug: Some("line-tables"),
                ..ProfileSettings::default()
            };
            (debuggable, dependencies)
        }
        "profiling" => {
            let profiling = Codegen {
                debug: "line-tables",
                frame_pointers: true,
                ..optimized
            };
            (profiling, ProfileSettings::default())
        }
        "dist" => {
            let dist = Codegen {
                lto: "fat",
                codegen_units: 1,
                strip: true,
                ..optimized
            };
            (dist, ProfileSettings::default())
        }
        // The settings of `cargo fuzz build` 0.13.2. Dependencies take them too.
        "fuzz" => {
            let fuzz = Codegen {
                debug: "line-tables",
                codegen_units: 1,
                overflow_checks: true,
                debug_assertions: true,
                ..optimized
            };
            (fuzz, ProfileSettings::default())
        }
        // `release` and `bench`.
        _ => (optimized, ProfileSettings::default()),
    }
}

/// The defaults of host units in each built-in profile: they compile fast, unwind, and take no LTO. Thus profiles
/// with the same checks share them. A build script, a proc macro, and their inputs take them in each request. So does a
/// proc-macro member that the request names, also under `--target`. Cargo gives such a member, and each host unit under
/// `--target`, the debug information of the target profile.
/// `[profile.<name>.host] debug` declares more.
fn host() -> ProfileSettings {
    ProfileSettings {
        opt_level: Some("0"),
        debug: Some("none"),
        lto: Some("off"),
        codegen_units: Some(0),
        panic: Some("unwind"),
        strip: Some(false),
        ..ProfileSettings::default()
    }
}

/// The settings of each unit of a package, by its name, from the farthest profile of the chain. They come after the
/// settings of the class of the unit.
pub(crate) type Packages = Vec<(String, Vec<ProfileSettings>)>;

/// The built-in profile that `name` starts from, the settings of each [`Class`] in it, and its settings of each package.
/// `None` when no profile has the name. A key takes the first value in this order: the table of the package in the
/// profile, then in each profile that it inherits. Next comes the profile's class table, then inherited class tables.
/// Next comes the built-in profile's class default. Then come `[profile.<name>]` and its inherited profiles. The built-in
/// profile comes last. The load rejects an `inherits` that does not lead to a built-in profile. Each flag is a symbol of
/// `names`. The chain of the built-in `coverage` goes on with `test`, and its first-party class is instrumented.
/// So a coverage run shares each dependency and host unit with a test run.
///
/// # Errors
///
/// The names cannot take a flag.
pub(crate) fn resolve(
    names: &Names,
    profiles: &[Profile],
    name: &str,
) -> io::Result<Option<(&'static str, [Codegen; 3], Packages)>> {
    let Some((base, coverage, chain)) = chain(profiles, name) else {
        return Ok(None);
    };
    let (mut first, dependencies) = builtin(base);
    for profile in &chain {
        first.apply(names, &profile.own)?;
    }
    let class = |defaults: &ProfileSettings, table: fn(&Profile) -> &ProfileSettings| {
        let mut codegen = first.clone();
        codegen.apply(names, defaults)?;
        for profile in &chain {
            codegen.apply(names, table(profile))?;
        }
        io::Result::Ok(codegen)
    };
    let dependency = class(&dependencies, |profile| &profile.deps)?;
    let host = class(&host(), |profile| &profile.host)?;
    first.coverage = coverage;
    let mut packages: Packages = Vec::new();
    for (package, settings) in chain.iter().flat_map(|profile| &profile.packages) {
        match packages.iter_mut().find(|(held, _)| held == package) {
            Some((_, layers)) => layers.push(settings.clone()),
            None => packages.push((package.clone(), vec![settings.clone()])),
        }
    }
    Ok(Some((base, [first, dependency, host], packages)))
}

/// The cfgs of the profile `name`, which each crate of the target compiles with: those of each profile that it inherits,
/// then its own. Each one comes once.
pub(crate) fn cfgs<'p>(profiles: &'p [Profile], name: &str) -> impl Iterator<Item = &'p str> {
    let chain = chain(profiles, name).map_or_else(Vec::new, |(_, _, chain)| chain);
    let mut seen = Vec::new();
    (chain.into_iter().flat_map(|profile| &profile.cfg).map(String::as_str)).filter(move |cfg| {
        let new = !seen.contains(cfg);
        seen.push(*cfg);
        new
    })
}

/// The built-in profile that `name` starts from, whether its first-party class is instrumented, and the declared table
/// of `name` and of each profile that it inherits, from the built-in profile down. `None` when no profile has the name.
/// The chain of the built-in `coverage` goes on with `test`.
pub(crate) fn chain<'p>(profiles: &'p [Profile], name: &str) -> Option<(&'static str, bool, Vec<&'p Profile>)> {
    let mut chain = Vec::new();
    let (mut next, mut coverage) = (name, false);
    let base = loop {
        let declared = profiles.iter().find(|profile| profile.name == next);
        chain.extend(declared);
        if next == "coverage" {
            (next, coverage) = ("test", true);
            continue;
        }
        if let Some(&base) = BUILTIN_PROFILES.iter().find(|&&builtin| builtin == next) {
            break base;
        }
        next = declared?.inherits.as_deref()?;
    };
    chain.reverse();
    Some((base, coverage, chain))
}

/// The flags of `cargo fuzz build` 0.13.2 that the first-party and dependency classes of the profile `fuzz` take, in
/// its order.
const FUZZ: [&str; 8] = [
    "-Cpasses=sancov-module",
    "-Cllvm-args=-sanitizer-coverage-level=4",
    "-Cllvm-args=-sanitizer-coverage-inline-8bit-counters",
    "-Cllvm-args=-sanitizer-coverage-pc-table",
    "-Cllvm-args=-sanitizer-coverage-trace-compares",
    "--cfg",
    "fuzzing",
    "-Cllvm-args=-simplifycfg-branch-fold-threshold=0",
];

/// The flag that cargo-fuzz 0.13.2 adds after the sanitizer for a target whose triple holds `-linux-`.
const STACK_DEPTH: &str = "-Cllvm-args=-sanitizer-coverage-stack-depth";

/// A profile on one target of a build.
pub(super) struct OnTarget {
    /// The settings of each [`Class`].
    pub(super) classes: [Codegen; 3],
    /// The [`Packages`] of the profile, by their symbols.
    pub(super) packages: Vec<(Sym, Vec<ProfileSettings>)>,
    /// Whether no host table of its chain sets `debug`. A host library then takes the `debug` of a target library of its
    /// crate whose other settings but `lto` are equal.
    pub(super) deferred: bool,
}

/// The profile `name` of `profiles` on the target of `facts`. A target takes the flags of each of `entries` (`[target]`)
/// whose condition holds on it, in the order of the manifest, after the flags of the profile. A condition names platform
/// facts alone. Then the first-party and dependency classes take the flags of subrosa, and the host class takes none. In a
/// profile based on `fuzz`, they take [`FUZZ`]. On a target with a sanitizer, they take `-Zsanitizer=<kind>`. A `fuzz`
/// profile on a triple that holds `-linux-` then takes [`STACK_DEPTH`], as cargo-fuzz adds it.
///
/// # Errors
///
/// [`unknown`], two linkers for the target, and a full table of names.
pub(super) fn on(
    cx: &Cx<'_>,
    (entries, profiles): (&[TargetFlags], &[Profile]),
    name: &str,
    (facts, unique_dwo): (&Facts, bool),
) -> Result<OnTarget, Failure> {
    let resolved = resolve(cx.names(), profiles, name).map_err(resource)?;
    let (base, mut classes, packages) = resolved.ok_or_else(|| unknown(name))?;
    let fuzz = base == "fuzz";
    let linker = target_linker(entries, facts)?.map(|name| cx.intern(name)).transpose()?;
    let flags: Vec<Sym> = (entries.iter())
        .filter(|entry| facts.holds(&entry.condition, &|_, _| false))
        .flat_map(|entry| entry.rustflags.iter().map(|flag| cx.intern(flag)))
        .collect::<Result<_, _>>()?;
    let sanitized = facts.sanitizer.map(|kind| format!("-Zsanitizer={}", kind.as_str()));
    let deep = (fuzz && facts.target.contains("-linux-")).then_some(STACK_DEPTH);
    let ours: Vec<Sym> = (FUZZ.iter().filter(|_| fuzz).copied())
        .chain(sanitized.as_deref())
        .chain(deep)
        .map(|flag| cx.intern(flag))
        .collect::<Result<_, _>>()?;
    let aborts = facts.has("panic", Some("abort"));
    // Older Linux compilers reuse split debug names across edits. Keep their default debug data in each object.
    let embedded = (!unique_dwo && facts.has("target_os", Some("linux")))
        .then(|| facts.split_debuginfo(Some("off")))
        .flatten();
    for codegen in &mut classes {
        // `unwind` is the default of the target, as in Cargo. The libraries of a target that aborts cannot unwind.
        codegen.panic = if aborts {
            Some("abort")
        } else {
            codegen.panic.or(Some("unwind"))
        };
        codegen.split_debuginfo = facts.split_debuginfo(codegen.split_debuginfo).or(embedded);
        codegen.linker = linker;
        codegen.rustflags.extend_from_slice(&flags);
    }
    for codegen in &mut classes[..2] {
        codegen.rustflags.extend_from_slice(&ours);
    }
    Ok(OnTarget {
        classes,
        packages: (packages.into_iter())
            .map(|(package, layers)| Ok((cx.intern(&package)?, layers)))
            .collect::<Result<_, Failure>>()?,
        deferred: chain(profiles, name)
            .is_some_and(|(_, _, chain)| chain.iter().all(|profile| profile.host.debug.is_none())),
    })
}

/// SR4003 for the name of no profile.
pub(super) fn unknown(name: &str) -> Failure {
    vec![Diagnostic::error("SR4003", format!("no profile is named `{name}`"))]
}

/// An exact target selects its linker first. Otherwise only one matching platform can select a linker.
fn target_linker<'a>(entries: &'a [TargetFlags], facts: &Facts) -> Result<Option<&'a str>, Failure> {
    let mut matching = entries.iter().filter_map(|entry| {
        let program = entry.linker.as_deref()?;
        facts
            .holds(&entry.condition, &|_, _| false)
            .then_some((&entry.condition, program))
    });
    if let Some((_, program)) = matching
        .clone()
        .find(|(condition, _)| matches!(condition, Condition::Target(_)))
    {
        return Ok(Some(program));
    }
    match (matching.next(), matching.next()) {
        (Some((first, _)), Some((second, _))) => Err(vec![
            Diagnostic::error(
                "SR1003",
                format!("two platform conditions select a linker for `{}`", facts.target),
            )
            .note(format!("`{first}` and `{second}` both match"))
            .help("set the linker on the exact target or use disjoint conditions"),
        ]),
        (first, _) => Ok(first.map(|(_, program)| program)),
    }
}
