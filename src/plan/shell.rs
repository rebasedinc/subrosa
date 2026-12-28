//! What the shell asks of Cargo and a run leaves out. subrosa reads no variable of Cargo, so a run could pass where Cargo
//! fails. A value that asks for a check stops the run (SR4037), and the error gives its native forms. A run that makes
//! the check already takes the variable. One warning (SR4004) names each variable that adds no check: those that
//! [`table`] marks, and those of a flag, a profile, or a target that this module reads.

use std::{io, iter};

use super::{Codegen, Request, profile};
use crate::{
    diagnostic::Diagnostic,
    format::toml::{key, quote, string_array},
    model::{Names, hash::FastMap},
    project::{
        Settings,
        import::table::{self, setter},
        rustflags::{self, Placed},
    },
    toolchain::{Facts, Sanitizer, Selection},
};

/// The variable that names the toolchain of a proxy of rustup, such as `cargo`.
const RUSTUP: &str = "RUSTUP_TOOLCHAIN";

/// The variables that Cargo sets for a child, such as a build script, and the variable of its proxy.
const CHILD: [&str; 6] = [
    "CARGO_ENCODED_RUSTFLAGS",
    "RUSTC",
    "RUSTC_WORKSPACE_WRAPPER",
    "RUSTC_WRAPPER",
    "RUSTDOC",
    RUSTUP,
];

/// The keys of a profile of Cargo that change only the speed or the output of a build.
const PROFILE: [&str; 10] = [
    "codegen-backend",
    "codegen-units",
    "debug",
    "incremental",
    "lto",
    "opt-level",
    "rpath",
    "split-debuginfo",
    "strip",
    "trim-paths",
];

/// A run that the variables of the shell reach.
pub(crate) struct Run<'r> {
    settings: &'r Settings,
    /// What the run builds.
    request: &'r Request,
    /// The settings of a first-party crate in the profile of the run.
    codegen: Codegen,
    /// The flags of that crate: those of the profile, those of each `[target]` entry that holds, and each cfg of the
    /// profile.
    flags: Vec<String>,
    /// The facts of the target.
    facts: &'r Facts,
    toolchain: &'r Selection,
    /// Whether the run starts tests or benches.
    tests: bool,
    /// Whether the project is a trial, which takes the toolchain of rustup and the target directory of Cargo.
    trial: bool,
}

/// One part of a variable.
struct Asked {
    variable: String,
    /// The part, as the message of an error names it.
    what: String,
    loss: Loss,
}

/// What a run loses with a value that subrosa does not read.
enum Loss {
    /// Nothing: the run does it already.
    None,
    /// No check, with the note of the native home of a flag.
    Speed(Option<String>),
    /// A check: the option that makes it in this run, and what makes it in the root manifest.
    Check(Option<String>, Option<String>),
}

/// The two forms of `name = value` in the table `table` of the root manifest.
fn form(table: &str, name: &str, value: &str) -> Loss {
    Loss::Check(
        Some(format!("--set '{table}.{name}={value}'")),
        Some(format!("`{name} = {value}` in `[{table}]`")),
    )
}

impl<'r> Run<'r> {
    /// The run of `request` in a project with `settings`, for the target of `facts` with the toolchain of `toolchain`.
    /// `None` when no profile has the name of the request.
    ///
    /// # Errors
    ///
    /// The names cannot take a flag.
    pub(crate) fn new(
        names: &Names,
        (settings, request): (&'r Settings, &'r Request),
        (facts, toolchain): (&'r Facts, &'r Selection),
        (tests, trial): (bool, bool),
    ) -> io::Result<Option<Self>> {
        let profiles = &settings.profiles;
        let Some((_, [codegen, ..], _)) = profile::resolve(names, profiles, &request.profile)? else {
            return Ok(None);
        };
        let held = (settings.targets.iter()).filter(|entry| facts.holds(&entry.condition, &|_, _| false));
        let flags = (codegen.flags(&names.read()).map(str::to_owned))
            .chain(held.flat_map(|entry| entry.rustflags.iter().cloned()))
            .chain(profile::cfgs(profiles, &request.profile).map(|cfg| format!("--cfg={cfg}")))
            .collect();
        Ok(Some(Self {
            settings,
            request,
            codegen,
            flags,
            facts,
            toolchain,
            tests,
            trial,
        }))
    }

    /// Judges each variable of `vars` that Cargo reads and subrosa does not. Gives SR4004 for those that add no check. A
    /// tool that the run installs is no part of the project, so its build is no check.
    ///
    /// # Errors
    ///
    /// SR4037 for each value that asks for a check that the run does not make.
    pub(crate) fn judge(&self, vars: &FastMap<String, String>) -> Result<Option<Diagnostic>, Vec<Diagnostic>> {
        let (mut errors, mut ignored, mut homes) = (Vec::new(), Vec::new(), Vec::new());
        for Asked { variable, what, loss } in self.asked(vars) {
            match loss {
                Loss::None => continue,
                Loss::Check(run, root) if self.request.tool.is_none() => {
                    errors.push(self.unmade(&variable, &what, run, root));
                    continue;
                }
                Loss::Check(..) => {}
                Loss::Speed(home) => homes.extend(home),
            }
            let name = format!("`{variable}`");
            if !ignored.contains(&name) {
                ignored.push(name);
            }
        }
        if !errors.is_empty() {
            return Err(errors);
        }
        Ok((!ignored.is_empty()).then(|| {
            let warning = Diagnostic::warning("SR4004", format!("this run ignores {}", ignored.join(", ")))
                .note("none of them adds a check to a run of Cargo");
            homes.into_iter().fold(warning, Diagnostic::note)
        }))
    }

    /// SR4037 for the part `what` of `variable`, with the option `run` that makes the check in this run, and the text
    /// `root` that makes it in the root manifest.
    fn unmade(&self, variable: &str, what: &str, run: Option<String>, root: Option<String>) -> Diagnostic {
        let mut error = Diagnostic::error(
            "SR4037",
            format!("`{variable}` asks for {what}, which this run does not take"),
        )
        .note(
            "a run of Cargo takes it and subrosa does not read the variable, so this run could pass where Cargo fails",
        );
        if run.is_none() && root.is_none() {
            return error.help("subrosa has no form of it: unset the variable, and make this check with Cargo");
        }
        let file = if self.trial { ", after `sr import`" } else { "" };
        error.help.extend(run.map(|run| format!("for this run, pass `{run}`")));
        (error.help).extend(root.map(|root| format!("in the root `subrosa.toml`{file}, write {root}")));
        if variable == RUSTUP {
            error = error.help("to compile with the toolchain of the project, unset the variable");
        }
        error
    }

    /// Each part of each variable of `vars` that Cargo reads in this run.
    fn asked(&self, vars: &FastMap<String, String>) -> Vec<Asked> {
        // A proxy of rustup, such as `rust-analyzer`, counts its depth for its child.
        let (cargo, proxy) = (vars.contains_key("CARGO"), vars.contains_key("RUST_RECURSION_COUNT"));
        let set = |name: &str| {
            let value = vars.get(name).filter(|value| !value.trim().is_empty())?;
            let child = (cargo && CHILD.contains(&name)) || (proxy && name == RUSTUP);
            (!child).then_some(value.as_str())
        };
        // Of the variables that set one key, Cargo takes the first that is set.
        let first = |names: &[String]| names.iter().find_map(|name| Some((name.clone(), set(name)?)));
        let target = |name: &str| setter(&format!("target.{}.{name}", self.facts.target));
        let mut asked = Vec::new();
        let mut ask = |variable: String, what: String, loss| asked.push(Asked { variable, what, loss });

        let docs = self.request.docs.is_some();
        for (name, of) in [("RUSTFLAGS", "rustflags"), ("RUSTDOCFLAGS", "rustdocflags")] {
            let encoded = format!("CARGO_ENCODED_{name}");
            let names = [
                encoded.clone(),
                name.to_owned(),
                target(of),
                setter(&format!("build.{of}")),
            ];
            let Some((variable, value)) = first(&names).filter(|_| docs || of == "rustflags") else {
                continue;
            };
            let words: Vec<&str> = match variable == encoded {
                true => value.split('\x1f').collect(),
                false => value.split_whitespace().collect(),
            };
            let flags = || rustflags::placed(words.iter().copied());
            let denies = self.denies("warnings", "deny")
                || flags()
                    .any(|flag| matches!(flag.name, "D" | "deny" | "F" | "forbid") && flag.value == Some("warnings"));
            for flag in flags() {
                let words = &words[flag.args.clone()];
                let loss = self.flag(&flag, words, denies);
                ask(variable.clone(), format!("`{}`", words.join(" ")), loss);
            }
        }
        let warnings = setter("build.warnings");
        if let Some(value) = set(&warnings) {
            let loss = match value {
                "deny" => self.lint("warnings", "deny"),
                _ => Loss::Speed(None),
            };
            ask(warnings, "`warnings = \"deny\"`".to_owned(), loss);
        }
        // An explicit `--target` goes over the variable, as in Cargo.
        let (triple, wanted) = (setter("build.target"), self.request.target.as_ref());
        if let Some(value) = set(&triple).filter(|value| *value != self.facts.target)
            && (wanted.is_none() || wanted == self.settings.default_target.as_ref())
        {
            let root = format!("`default-target = {}`", quote(value));
            let loss = Loss::Check(Some(format!("--target {value}")), Some(root));
            ask(triple, format!("the target `{value}`"), loss);
        }
        let profiles = self.profiles();
        let of_profile = |name: &str| {
            let names: Vec<String> = (profiles.iter())
                .map(|profile| setter(&format!("profile.{profile}.{name}")))
                .collect();
            first(&names)
        };
        for (name, held) in [
            ("panic", quote(self.panic())),
            ("overflow-checks", self.codegen.overflow_checks.to_string()),
            ("debug-assertions", self.codegen.debug_assertions.to_string()),
        ] {
            if let Some((variable, value)) = of_profile(name) {
                let value = if name == "panic" {
                    quote(value)
                } else {
                    value.to_owned()
                };
                ask(
                    variable,
                    format!("`{name} = {value}`"),
                    self.setting(name, &value, &held),
                );
            }
        }
        for name in PROFILE {
            for (variable, _) in [of_profile(name), of_profile(&format!("build-override.{name}"))]
                .into_iter()
                .flatten()
            {
                ask(variable, String::new(), Loss::Speed(None));
            }
        }
        let runner = target("runner");
        if let Some(value) = set(&runner).filter(|_| self.tests) {
            let words: Vec<&str> = value.split_whitespace().collect();
            let held = (self.settings.targets.iter())
                .any(|entry| entry.runner == words && self.facts.holds(&entry.condition, &|_, _| false));
            let loss = match held {
                true => Loss::None,
                false => form(
                    &format!("target.{}", key(&self.facts.target)),
                    "runner",
                    &string_array(words),
                ),
            };
            ask(runner, format!("the runner `{value}`"), loss);
        }
        let linker = target("linker");
        if set(&linker).is_some() {
            ask(linker, String::new(), Loss::Speed(None));
        }
        if let Some(value) = set(RUSTUP).filter(|value| !self.trial && !self.compiles_with(value)) {
            let root = format!("`channel = {}` in `[toolchain]`", quote(value));
            ask(
                RUSTUP.to_owned(),
                format!("the toolchain `{value}`"),
                Loss::Check(None, Some(root)),
            );
        }
        for (tool, name) in [("rustc", "RUSTC"), ("rustdoc", "RUSTDOC")] {
            let found = first(&[name.to_owned(), setter(&format!("build.{tool}"))]);
            if let Some((variable, value)) = found.filter(|(_, value)| *value != tool && (docs || tool == "rustc")) {
                let root = "the name of its toolchain as `channel` in `[toolchain]`".to_owned();
                ask(
                    variable,
                    format!("the program `{value}`"),
                    Loss::Check(None, Some(root)),
                );
            }
        }
        let mut names: Vec<&String> = vars.keys().collect();
        names.sort_unstable();
        for name in names {
            let read = self.trial && table::alias(name) == Some("build.target-dir");
            if !read && set(name).is_some() && table::variable(name).is_some_and(|row| row.speed) {
                ask(name.clone(), String::new(), Loss::Speed(None));
            }
        }
        asked
    }

    /// What the run loses with `flag`, whose arguments are `words`. With `denies`, a lint at `warn` fails a run too.
    fn flag(&self, flag: &Placed<'_>, words: &[&str], denies: bool) -> Loss {
        let speed = || {
            let home = flag.home.as_ref().map(rustflags::home);
            Loss::Speed(Some(home.unwrap_or_else(|| {
                // With `--target`, Cargo gives the flag to no build script and no macro. Those take the flags of a profile.
                let of = match self.request.target {
                    Some(_) => format!("`[target.{}]`", self.facts.target),
                    None => "a profile".to_owned(),
                };
                format!("the home of `{}` is the `rustflags` of {of}", words.join(" "))
            })))
        };
        let Some(value) = flag.value else {
            return speed();
        };
        let (name, setting) = value.split_once('=').unwrap_or((value, "yes"));
        let name = name.replace('_', "-");
        let on = !matches!(setting, "n" | "no" | "off" | "false");
        match (flag.name, &*name) {
            ("D" | "deny", _) => self.lint(value, "deny"),
            ("F" | "forbid", _) => self.lint(value, "forbid"),
            ("W" | "warn" | "force-warn", _) if denies => self.lint(value, "warn"),
            ("cfg", _) => self.cfg(value),
            ("C" | "codegen", "panic") => self.setting("panic", &quote(setting), &quote(self.panic())),
            ("C" | "codegen", "overflow-checks") => {
                self.setting(&name, &on.to_string(), &self.codegen.overflow_checks.to_string())
            }
            ("C" | "codegen", "debug-assertions") => {
                self.setting(&name, &on.to_string(), &self.codegen.debug_assertions.to_string())
            }
            // `native` is a fact of one machine, so no project names it.
            ("C" | "codegen", "target-cpu") if setting == "native" => {
                self.extended(flag, &["-C", "target-cpu=<name of the CPU>"])
            }
            ("Z", "sanitizer") if self.request.sanitizer.is_some_and(|held| held.as_str() == setting) => Loss::None,
            ("Z", "sanitizer") => {
                let known = Sanitizer::ALL.iter().any(|known| known.as_str() == setting);
                Loss::Check(known.then(|| format!("--sanitize {setting}")), None)
            }
            ("L" | "l" | "remap-path-prefix" | "remap-path-scope", _) | ("Z", "threads") => speed(),
            ("C" | "codegen", _) if rustflags::output_policy(&name) => speed(),
            _ if flag.home.is_some() => speed(),
            _ => self.extended(flag, words),
        }
    }

    /// What the run loses with `lint` at `level`.
    fn lint(&self, lint: &str, level: &str) -> Loss {
        if self.denies(lint, level) {
            return Loss::None;
        }
        let lint = lint.replace('-', "_");
        match lint.split_once("::") {
            Some((tool, name)) => form(&format!("lints.{tool}"), name, &quote(level)),
            None => form("lints", &lint, &quote(level)),
        }
    }

    /// Whether the root lints hold `lint` at `level` or above.
    fn denies(&self, lint: &str, level: &str) -> bool {
        let lint = lint.replace('-', "_");
        let (tool, name) = lint
            .split_once("::")
            .map_or((None, &*lint), |(tool, name)| (Some(tool), name));
        let rank = |level: &str| match level {
            "forbid" => 3,
            "deny" => 2,
            "warn" | "force-warn" => 1,
            _ => 0,
        };
        (self.settings.lints.iter())
            .any(|held| held.tool == tool && held.name == name && rank(held.level) >= rank(level))
    }

    /// The panic strategy of the run.
    fn panic(&self) -> &'static str {
        match self.facts.has("panic", Some("abort")) {
            true => "abort",
            false => self.codegen.panic.unwrap_or("unwind"),
        }
    }

    /// What the run loses with `value` for the key `name` of its profile, which holds `held`.
    fn setting(&self, name: &str, value: &str, held: &str) -> Loss {
        match value == held {
            true => Loss::None,
            false => form(&format!("profile.{}", key(&self.request.profile)), name, value),
        }
    }

    /// Whether a crate of the project compiles with `flag` in this run.
    fn holds(&self, flag: &Placed<'_>) -> bool {
        // A codegen option has two spellings, and `_` in its name is `-`.
        let plain = |flag: &Placed<'_>| {
            let value = flag.value.unwrap_or_default();
            let (option, setting) = value.split_once('=').unwrap_or((value, ""));
            match flag.name {
                "C" | "codegen" => ("C".to_owned(), option.replace('_', "-"), setting.to_owned()),
                name => (name.to_owned(), option.to_owned(), setting.to_owned()),
            }
        };
        rustflags::placed(self.flags.iter().map(String::as_str)).any(|held| plain(&held) == plain(flag))
    }

    /// What the run loses with the cfg `cfg`. A profile that gives it to each crate makes a run of its own with it.
    fn cfg(&self, cfg: &str) -> Loss {
        let gives = |name: &str| profile::cfgs(&self.settings.profiles, name).any(|held| held == cfg);
        let global = |flag: Placed<'_>| flag.name == "cfg" && flag.value == Some(cfg);
        let profile = &self.request.profile;
        if gives(profile) || rustflags::placed(self.flags.iter().map(String::as_str)).any(global) {
            return Loss::None;
        }
        if let Some(own) = (self.settings.profiles.iter()).find(|own| gives(&own.name)) {
            return Loss::Check(Some(format!("--profile {}", own.name)), None);
        }
        let own = (self.settings.profiles.iter()).find(|own| own.name == *profile);
        let list = |held: &[String]| string_array(held.iter().map(String::as_str).chain([cfg]));
        let name: String = cfg.chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
        let table = format!("profile.{}", key(&name));
        Loss::Check(
            Some(format!(
                "--set 'profile.{}.cfg={}'",
                key(profile),
                list(own.map_or(&[], |own| &own.cfg))
            )),
            Some(format!(
                "`inherits = {}` and `cfg = {}` in `[{table}]`, and pass `--profile {name}`",
                quote(profile),
                list(&[])
            )),
        )
    }

    /// What the run loses with `flag`, whose form adds `words` to the `rustflags` of its profile. A form sets the whole
    /// list, so it keeps the flags of the profile.
    fn extended(&self, flag: &Placed<'_>, words: &[&str]) -> Loss {
        if self.holds(flag) {
            return Loss::None;
        }
        let profile = &self.request.profile;
        let own = (self.settings.profiles.iter()).find(|own| own.name == *profile);
        let held = own.map_or(&[][..], |own| &own.own.rustflags);
        let list = held.iter().map(String::as_str).chain(words.iter().copied());
        form(&format!("profile.{}", key(profile)), "rustflags", &string_array(list))
    }

    /// The names of the profiles of Cargo that the run takes, from the nearest one. `cargo test` takes `test`, which
    /// inherits `dev`, and `cargo bench` takes `bench`, which inherits `release`.
    fn profiles(&self) -> Vec<&str> {
        let parent = |name: &&str| {
            let declared = (self.settings.profiles.iter()).find(|profile| profile.name == **name);
            declared.and_then(|profile| profile.inherits.as_deref())
        };
        // The load rejects a profile that inherits itself.
        let mut names: Vec<&str> = iter::successors(Some(&*self.request.profile), parent).collect();
        let tested = match names.last() {
            Some(&"dev") if self.tests => Some("test"),
            Some(&"release") if self.tests => Some("bench"),
            _ => None,
        };
        names.splice(0..0, tested);
        names
    }

    /// Whether the run compiles with the toolchain that rustup names `name`.
    fn compiles_with(&self, name: &str) -> bool {
        let host = crate::toolchain::host().map(|host| format!("-{host}"));
        let name = host.and_then(|host| name.strip_suffix(&*host)).unwrap_or(name);
        let pin = self.toolchain.pin.as_ref();
        self.toolchain.channel.as_deref().unwrap_or("stable") == name
            || pin.is_some_and(|pin| pin.channel == name || pin.release.to_string() == name)
    }
}
