//! The variables of the shell in a build.
//!
//! The code of a build gets each variable of the shell that it asks for by name: a build script and each program that it
//! starts, a proc macro, `env!`, and `option_env!`. The name is then an input of the action, also when the shell does not
//! set it. An action starts with each name of its newest record. When its trace, its dep-info, or a directive then names
//! another one that the shell sets, the action starts again with it ([`Exec::lacks`]). So an action starts again only in
//! its first build, and a variable that no code asks for changes nothing. The run of a script ends at such a question
//! ([`Exec::lacked`]), so only its start runs again.
//!
//! Three kinds of names follow another rule:
//!
//! - **A credential**, by the words of its name ([`credential::named`]). No dependency gets one, and no macro gets one,
//!   because a trace does not say which macro asked. SR5086 names it in each build. The root `[env]` permits it. When
//!   `env!` of a member names one, the process of that compile holds it, so a macro of that crate can read it too. A token
//!   of a registry goes to no code.
//! - **A name of Cargo or of rustc** stays as the invocation sets it: an absent `CARGO_FEATURE_X` stays absent.
//! - **A name of the session**, such as `TERM`, goes to the script itself, to a macro, and to `env!`. A tool that a script
//!   starts or loads gets none, because the tools of the host ask for one at each start ([`session`]). A script gets no
//!   name that only macOS gives, because its libraries ask for one in the process of the script ([`macos`]).
//!
//! The build script of a dependency gets an entry of the root `[env]` in the same way: after a question for its name.
//! So does the compile of a library of a dependency, whose macros and their programs ask. An entry that names a
//! directory of the checkout then binds only the actions that read it, and a new value runs only these again. A shell,
//! `make` or Perl takes its environment with no question. An action that starts such a program gets each entry
//! ([`trace::TABLE`]), and a script starts again before that program runs. The names that a program reads with no
//! question that the tracer sees go to each action ([`on_request`]).
//!
//! An observed set holds each name with the digest of its value, and never the value. A name with `=` at its end stands for
//! the variable as subrosa alone gives it, which the shell never changes: one that a tool only read, or a credential that
//! the code did not get. No variable can have such a name.
//!
//! Rejected: the tracer answers a question with the value. A shell or `make` takes its environment with no question, so a
//! child would not get it.

use std::{
    borrow::Cow,
    cell::OnceCell,
    collections::{BTreeMap, BTreeSet},
    ffi::{OsStr, OsString},
    path::PathBuf,
};

use super::{
    HOST,
    action::{Exec, Miss, UnkeyedEnv, Value, keyed},
    link, trace,
};
use crate::{
    diagnostic::Diagnostic,
    digest::B3,
    engine::{
        Cx, Failure,
        inputs::{Shell, Variables},
    },
    format::credential,
    model::hash::FastSet,
    project::Root,
    sys::process::{same_variable, variable_name},
};

/// Variables that the login, the shell or the terminal gives to each program, and those that change only its messages. The
/// tools of the host read them at each start, so a read does not show that the code of a build needs one. A `*` at the end
/// takes each name with that start.
const SESSION: &[&str] = &[
    "CLICOLOR*",
    "COLORTERM",
    "COLUMNS",
    "FORCE_COLOR",
    "HOSTNAME",
    "LANG",
    "LANGUAGE",
    "LC_*",
    "LINES",
    "LOGNAME",
    "NO_COLOR",
    "OLDPWD",
    "PWD",
    "RUST_BACKTRACE",
    "RUST_LIB_BACKTRACE",
    "SHELL",
    "SHLVL",
    "TERM",
    "TERM_*",
    "TZ",
    "USER",
    "_",
];

/// The variables of the session that only this system gives.
#[cfg(unix)]
const SYSTEM: &[&str] = &[
    "COMMAND_MODE",
    "LaunchInstanceID",
    "OSLogRateLimit",
    "SECURITYSESSIONID",
    "XPC_*",
    "__CF*",
];

#[cfg(windows)]
const SYSTEM: &[&str] = &[
    "ALLUSERSPROFILE",
    "APPDATA",
    "COMPUTERNAME",
    "ComSpec",
    "CommonProgram*",
    // The shell of Git gives it, and `git` reads it.
    "HOME",
    "HOMEDRIVE",
    "HOMEPATH",
    "LOGONSERVER",
    "NUMBER_OF_PROCESSORS",
    "OS",
    "PATHEXT",
    "PROCESSOR_*",
    "PROMPT",
    "PSModulePath",
    "PUBLIC",
    "ProgramW6432",
    "SESSIONNAME",
    "USERDOMAIN*",
    "USERNAME",
];

/// The names of the build interface of Cargo that only a script gets. A compile asks the shell for one, as with Cargo.
const SCRIPT: [&str; 6] = ["DEBUG", "HOST", "NUM_JOBS", "OPT_LEVEL", "PROFILE", "TARGET"];

/// Whether the variable `name` belongs to the session of a person and not to a build ([`SESSION`]).
pub(super) fn session(name: &str) -> bool {
    listed(SESSION, name) || listed(SYSTEM, name)
}

/// Whether only macOS gives the variable `name`. Its libraries ask for such a name in the process of a program: each `fork`
/// asks for `XPC_SERVICE_NAME`, which has one value in a shell and another one in an editor.
pub(super) fn macos(name: &str) -> bool {
    cfg!(target_os = "macos") && listed(SYSTEM, name)
}

/// Whether `list` holds the variable `name`, as [`SESSION`] writes its names.
fn listed(list: &[&str], name: &str) -> bool {
    let equal = |name: &str, known: &str| name == known || (cfg!(windows) && name.eq_ignore_ascii_case(known));
    list.iter().any(|known| match known.strip_suffix('*') {
        Some(start) => name.get(..start.len()).is_some_and(|name| equal(name, start)),
        None => equal(name, known),
    })
}

/// Whether an action of [`Exec::requests`] gets the entry `name` of the root `[env]` only after a question for it. A
/// credential has its own rule. The loader, rustc, and a C toolchain also run where no record shows their questions, so
/// each action gets each name that they read.
fn on_request(name: &str) -> bool {
    const STARTS: &[&str] = &["DYLD_", "LD_", "RUST"];
    const ENDS: &[&str] = &["_DEPLOYMENT_TARGET", "_INCLUDE_PATH"];
    const NAMES: &[&str] = &[
        "CPATH",
        "DEVELOPER_DIR",
        "LIBRARY_PATH",
        "SDKROOT",
        "SOURCE_DATE_EPOCH",
        "TOOLCHAINS",
        "ZERO_AR_DATE",
    ];
    !session(name)
        && !(credential::secret(name) || credential::named(name))
        && !STARTS.iter().any(|start| name.starts_with(start))
        && !ENDS.iter().any(|end| name.ends_with(end))
        && !NAMES.contains(&name)
        && !HOST.iter().any(|known| same_variable(known, name))
}

/// The name of the variable that `known` of an observed set stands for.
pub(super) fn name(known: &str) -> &str {
    known.strip_suffix('=').unwrap_or(known)
}

/// SR5086 for each pair of a package and a credential of `withheld` that the shell `variables` of a build at `root` sets.
pub(super) fn warnings<'w>(
    withheld: impl Iterator<Item = &'w (String, String)>,
    variables: &Variables,
    root: &Root,
) -> Vec<Diagnostic> {
    let token = |name: &str| (variables.tokens.iter()).any(|(known, _)| same_variable(known, name));
    let withheld: BTreeSet<_> = withheld
        .filter(|(_, name)| variables.exact(name).is_some() || token(name))
        .collect();
    let file = match root.trial {
        Some(_) => ".cargo/config.toml",
        None => crate::MANIFEST,
    };
    let warning = |(package, name): &(String, String)| {
        let message = format!("`{package}` asks for the credential `{name}` of the shell and gets no value");
        let warning = Diagnostic::warning("SR5086", message);
        if credential::secret(name) {
            return warning.note("no code of a build gets a token of a registry");
        }
        warning
            .note("the code of a dependency and a proc macro get no credential of the shell")
            .help(format!(
                "to permit it in one run, pass `--set 'env.{name}=\"<value>\"'`"
            ))
            .help(format!(
                "a value that is no secret can be in `[env]` of `{file}` of the root"
            ))
    };
    withheld.into_iter().map(warning).collect()
}

/// An entry of the root `[env]` by its name. The commit of a checkout with none has no value.
pub(super) type Entry<'e> = (&'e OsStr, Option<&'e OsString>);

/// What decides each variable of the process of one action.
struct Environment<'e> {
    exec: &'e Exec<'e>,
    index: usize,
    /// Whether the action runs a build script, and whether its package is a member of the workspace.
    run: bool,
    member: bool,
    /// Each entry of the root `[env]` that the action does not get ([`Exec::unasked`]).
    unasked: Vec<Entry<'e>>,
    tools: OnceCell<Vec<(String, Option<PathBuf>)>>,
    invocation: OnceCell<UnkeyedEnv>,
}

impl<'e> Environment<'e> {
    fn invocation(&self) -> &UnkeyedEnv {
        self.invocation.get_or_init(|| self.exec.unkeyed_env(self.index))
    }

    /// The value of the entry `name` of the root `[env]` that the action does not get.
    fn unasked(&self, name: &str) -> Option<Value> {
        let same = |known: &OsStr| known.to_str().is_some_and(|known| same_variable(known, name));
        self.unasked
            .iter()
            .find(|(known, _)| same(known))
            .map(|(_, value)| value.cloned())
    }

    /// The variable `name` as subrosa gives it, `Some(None)` when it leaves the variable unset, or `None` when it does not
    /// decide. `path` also takes a value that names a path of the worktree ([`UnkeyedEnv::paths`]).
    fn own(&self, name: &str, path: bool) -> Option<Value> {
        if self.unasked(name).is_some() {
            return None;
        }
        let find = |known: &[(String, Value)]| {
            let found = known.iter().find(|(known, _)| same_variable(known, name));
            found.map(|(_, value)| value.clone())
        };
        let tools = || self.tools.get_or_init(|| self.exec.xcode_vars(self.index));
        (self.exec.given(name))
            .or_else(|| link::xcode_var(tools(), name))
            .or_else(|| match self.run {
                // A program that asks for no name can list each entry, so a new one runs the script of a dependency again.
                true => (!self.member && name == trace::TABLE).then(|| {
                    let names: Vec<_> = self.exec.requested(self.index).map(|(name, _)| name).collect();
                    Some(names.join(OsStr::new("=")))
                }),
                false => {
                    let known = self.invocation();
                    find(&known.selected).or_else(|| path.then(|| find(&known.paths)).flatten())
                }
            })
    }

    /// The name of an observed set for the variable `name`, after the code of the action asked for it, or `None` when the
    /// invocation decides the variable. With `late`, only code that its process loaded after the start asked, as a macro is
    /// ([`trace::Trace::asked_by_code`]).
    fn asked(&self, name: &str, late: bool) -> Option<String> {
        let upper = match cfg!(windows) {
            true => Cow::Owned(name.to_ascii_uppercase()),
            false => Cow::Borrowed(name),
        };
        // `RUSTC_BOOTSTRAP` changes the language of each crate, so only the root `[env]` can set it. A token of Cargo is a
        // credential that each script asks for in vain.
        let interface = crate::project::interface(&upper) && !SCRIPT.contains(&&*upper) || upper == "RUSTC_BOOTSTRAP";
        let closed = || {
            !variable_name(name)
                || interface && !credential::secret(name)
                || self.invocation().set.iter().any(|known| same_variable(known, name))
        };
        if self.own(name, !late).is_none() && closed() {
            return None;
        }
        let refused = credential::secret(name) || credential::named(name) && (!self.member || late && !self.run);
        Some(if refused { format!("{name}=") } else { name.to_owned() })
    }

    /// The digest that `known`, a name of an observed set, has now.
    async fn now(&self, cx: &mut Cx<'_>, known: &String) -> Result<Option<B3>, Failure> {
        let (name, alone) = (name(known), known.ends_with('='));
        match (self.own(name, !alone), self.unasked(name)) {
            (Some(value), _) => Ok(keyed(&value)),
            // The run of the set got the entry, and the next start gets it too ([`Exec::declared`]).
            (None, Some(entry)) => Ok(keyed(&entry)),
            (None, None) if alone => Ok(None),
            (None, None) => Ok(*cx.get::<Shell>(known).await?),
        }
    }

    /// As [`Exec::lacks`].
    fn lacks<'n>(&self, cx: &Cx<'_>, asked: impl IntoIterator<Item = (&'n String, bool)>) -> bool {
        let mut wanted = self.exec.wanted.borrow_mut();
        let wanted = wanted.entry(self.index).or_default();
        let before = wanted.len();
        for (name, late) in asked {
            if wanted.iter().any(|known| same_variable(known, name)) {
                continue;
            }
            // The table with no `=` at its end shows a program that asked for no name. With one, code listed the names.
            if self.unasked(name).is_some() || name == trace::TABLE && !self.unasked.is_empty() {
                wanted.insert(name.clone());
                continue;
            }
            if self.own(name, !late).is_some() {
                continue;
            }
            match self.asked(name, late) {
                Some(refused) if refused.ends_with('=') => {
                    let package = self.exec.named(self.index).package.clone();
                    self.exec.withheld.borrow_mut().insert((package, name.clone()));
                }
                Some(name) if cx.environment().exact(&name).is_some() => {
                    wanted.insert(name);
                }
                _ => {}
            }
        }
        wanted.len() > before
    }
}

impl Exec<'_> {
    fn environment(&self, index: usize) -> Environment<'_> {
        let (unit, run) = self.lowering.unit(index);
        Environment {
            exec: self,
            index,
            run,
            member: self.units.units[unit].member(),
            unasked: self.unasked(index),
            tools: OnceCell::new(),
            invocation: OnceCell::new(),
        }
    }

    /// Whether action `index` gets an entry of the root `[env]` only after a question: it runs the build script of a
    /// dependency, or it compiles a library of one that can load a macro. A compile that links gets each entry, because
    /// a question of its linker is none of its code.
    pub(super) fn requests(&self, index: usize) -> bool {
        let (unit, run) = self.lowering.unit(index);
        let library = || {
            index < self.lowering.len()
                && self.lowering.expands[unit]
                && !crate::toolchain::lower::linked(&self.units.units[unit])
        };
        !self.units.units[unit].member() && (run || library())
    }

    /// Each entry of the root `[env]` that action `index` gets only after a question ([`Exec::requests`],
    /// [`on_request`]). The key of its invocation holds none of them. So its result serves each checkout and each
    /// commit, and each value and each project whose entries it does not read.
    pub(super) fn requested(&self, index: usize) -> impl Iterator<Item = Entry<'_>> {
        let (requests, run) = (self.requests(index), self.lowering.unit(index).1);
        let entries = (self.entries.iter()).map(|(name, value)| (name.as_os_str(), Some(value)));
        let revisions =
            (self.revisions.iter().filter(move |_| !run)).map(|(name, value)| (OsStr::new(name), value.as_ref()));
        (entries.chain(revisions)).filter(move |(name, _)| requests && name.to_str().is_some_and(on_request))
    }

    /// Whether action `index` gets each entry, because a program that it starts asks for no name.
    fn whole(&self, index: usize) -> bool {
        let wanted = self.wanted.borrow();
        wanted.get(&index).is_some_and(|wanted| wanted.contains(trace::TABLE))
    }

    /// Each entry of [`Exec::requested`] that action `index` does not get, because no code asked for it.
    pub(super) fn unasked(&self, index: usize) -> Vec<Entry<'_>> {
        if self.whole(index) {
            return Vec::new();
        }
        let wanted = self.wanted.borrow();
        let asked = |name: &OsStr| {
            let same = |known: &String| name.to_str().is_some_and(|name| same_variable(known, name));
            wanted.get(&index).is_some_and(|wanted| wanted.iter().any(same))
        };
        self.requested(index).filter(|(name, _)| !asked(name)).collect()
    }

    /// Whether action `index` must start again: its code asked for a variable that the shell or the root `[env]` sets and
    /// that the action did not get at its start. Each such name goes into its next start ([`Exec::declared`]), so it can
    /// lack no name two times. `asked` gives each name, and whether only late code asked for it.
    pub(super) fn lacks<'n>(
        &self,
        cx: &Cx<'_>,
        index: usize,
        asked: impl IntoIterator<Item = (&'n String, bool)>,
    ) -> bool {
        self.environment(index).lacks(cx, asked)
    }

    /// Each variable of the shell or of the root `[env]` that the run `index` of a build script does not get, although it gets
    /// one that it asks for ([`Exec::lacks`]). The tracer ends the run at its first question for one, and [`trace::TABLE`]
    /// stands for that of a program which asks for no name. A name of the session is none, because the question of a tool
    /// for one does not count. After one second of runs that ended so, the next run gets only the table: it goes to its end
    /// and finds each other name. So late questions repeat at most one whole run.
    pub(super) fn lacked(&self, cx: &Cx<'_>, index: usize) -> Vec<String> {
        const SPENT: u64 = 1_000_000;
        let environment = self.environment(index);
        let early = environment.run && self.spent.get(&index).is_none_or(|spent| *spent < SPENT);
        let gets = |name: &str| {
            name.is_ascii()
                && !session(name)
                && !name.starts_with("SUBROSA_")
                && environment.own(name, true).is_none()
                && environment.asked(name, false).is_some_and(|name| !name.ends_with('='))
        };
        let table = (environment.run && !environment.unasked.is_empty()).then(|| trace::TABLE.to_owned());
        let entries = environment
            .unasked
            .iter()
            .filter_map(|(name, _)| Some(name.to_str()?.to_owned()));
        let names = cx.environment().vars.keys().filter(|name| gets(name)).cloned();
        (table.into_iter())
            .chain(entries.chain(names).filter(|_| early))
            .collect()
    }

    /// Each credential that action `index` asked for and did not get, as the variables `env` of its observed set show, with
    /// its package. The group of a doc request has one record for many packages, and the compile of each one asks for the
    /// same names, so it gives none.
    pub(super) fn withheld(&self, index: usize, env: &[(String, Option<B3>)]) -> Vec<(String, String)> {
        let group = index >= self.lowering.len() && !self.local_doc(index);
        (env.iter().filter(|(_, value)| value.is_none() && !group))
            .filter_map(|(known, _)| known.strip_suffix('=').filter(|name| credential::named(name)))
            .map(|name| (self.named(index).package.clone(), name.to_owned()))
            .collect()
    }

    /// The variables of the shell that action `index` gets at its start: each one of `names`, which its newest record
    /// holds, and each one that an earlier start lacked.
    pub(super) fn declared<'n>(
        &self,
        cx: &Cx<'_>,
        index: usize,
        names: impl IntoIterator<Item = &'n String>,
    ) -> Vec<(String, OsString)> {
        self.lacks(cx, index, names.into_iter().map(|name| (name, false)));
        let wanted = self.wanted.borrow();
        (wanted.get(&index).into_iter().flatten())
            .filter(|name| self.given(name).is_none())
            .filter_map(|name| Some((name.clone(), cx.environment().exact(name)?)))
            .collect()
    }

    /// The digest that each of `names`, the names of an observed set of action `index`, has now.
    pub(super) async fn env_now(
        &self,
        cx: &mut Cx<'_>,
        index: usize,
        names: &[String],
    ) -> Result<Vec<(String, Option<B3>)>, Failure> {
        let environment = self.environment(index);
        let mut env = Vec::with_capacity(names.len());
        for name in names {
            env.push((name.clone(), environment.now(cx, name).await?));
        }
        Ok(env)
    }

    /// The variables that the run of action `index` in `miss` observed, or `None` when it lacks one ([`Exec::lacks`]): each
    /// one of `named`, which its dep-info, a directive, or an error names, each one that `trace` shows its code asked for,
    /// and each one of `read`, which its tools read or a program of it can list.
    pub(super) async fn variables(
        &self,
        cx: &mut Cx<'_>,
        (index, miss): (usize, &Miss),
        named: &[String],
        trace: Option<&trace::Trace>,
        read: FastSet<String>,
    ) -> Result<Option<Vec<(String, Option<B3>)>>, Failure> {
        let environment = self.environment(index);
        let traced = (trace.into_iter().flat_map(|trace| &trace.asked_by_code)).filter(|(name, _)| trace::keyed(name));
        // A program that a macro starts also asks for an entry, or it asks for no name.
        let requests = self.requests(index);
        let programs = (trace.into_iter().flat_map(|trace| &trace.variables))
            .filter(|name| requests && *name == trace::TABLE || environment.unasked(name).is_some());
        let asked: Vec<(&String, bool)> = (named.iter().chain(programs).map(|name| (name, false)))
            .chain(traced.map(|(name, late)| (name, *late)))
            .collect();
        if environment.lacks(cx, asked.iter().copied()) {
            return Ok(None);
        }
        let mut env = BTreeMap::new();
        let listed = environment.run || read.contains("");
        let got = (miss.declared.iter().filter(|_| listed)).map(|(name, _)| (name, false));
        for (name, late) in asked.into_iter().chain(got) {
            if !env.contains_key(name)
                && let Some(known) = environment.asked(name, late)
            {
                let value = environment.now(cx, &known).await?;
                // A record that holds a value which its process did not get gives a wrong result to a later build.
                assert!(
                    value.is_none()
                        || environment.own(name, !late).is_some()
                        || miss.declared.iter().any(|(got, _)| same_variable(got, name)),
                    "the process of an observed set got each variable of the shell in it"
                );
                env.insert(known, value);
            }
        }
        for name in read {
            if trace::keyed(&name) && !env.contains_key(&name) && environment.own(&name, false).is_some() {
                let known = format!("{name}=");
                let value = environment.now(cx, &known).await?;
                env.insert(known, value);
            }
        }
        Ok(Some(env.into_iter().collect()))
    }
}
