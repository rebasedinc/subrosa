//! The surface table: each command, option, environment variable, and
//! diagnostic code of `sr`.
//!
//! Help, completions, the machine-readable surface dump, and `sr explain` come
//! from these tables. The parser accepts only what
//! they list. To add a flag, add a row here and handle the flag where it acts:
//! `dispatch` for commands, `early_value` and `ColorChoice::parse` for
//! `--format` and `--color`.
//!
//! Diagnostic codes are `SR` and four digits.

mod codes;
mod commands;
mod env;
mod keys;

pub(super) use codes::TOOLCHAIN_CODES;
#[cfg(feature = "toolchain")]
pub(super) use commands::LINT;
pub(super) use commands::{BUNDLE, CONTEXT, LOCKED};
#[cfg(feature = "editor")]
pub(super) use commands::{CODE, LSP, SYNTAX};
pub(crate) use commands::{COLOR, FORMAT, HELP, JOBS, OFFLINE, SET, TRACE, UNSTABLE, VERSION};

use crate::diagnostic::Diagnostic;

/// A group of commands in help output. Help lists the groups in this order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Group {
    /// Commands that start a project, or move it from and to Cargo.
    Project,
    /// Commands that build, check, and run the code of a project.
    Build,
    /// Commands that show the facts of a project and their causes.
    Inspect,
    /// Commands that select and fetch the dependencies.
    Dependencies,
    /// Commands that give packages to a registry.
    Publish,
    /// Understanding `sr` and its output.
    Help,
    /// The shell, the state of a workspace, and the store of the machine.
    Setup,
    /// Hidden tools for developing `sr` itself.
    Debug,
}

impl Group {
    /// The heading used in help.
    pub(crate) fn heading(self) -> &'static str {
        match self {
            Self::Project => "Project",
            Self::Build => "Build",
            Self::Inspect => "Inspect",
            Self::Dependencies => "Dependencies",
            Self::Publish => "Publish",
            Self::Help => "Help",
            Self::Setup => "Setup",
            Self::Debug => "Debug",
        }
    }
}

/// A command or subcommand.
#[derive(Debug)]
pub(crate) struct Command {
    /// The word typed on the command line.
    pub(crate) name: &'static str,
    /// One line for command lists and the help title, of at most [`commands::SUMMARY`] bytes.
    pub(crate) summary: &'static str,
    /// What the help of the command adds to the summary, as sentences. Empty when the summary says it all.
    pub(crate) detail: &'static str,
    /// Where help lists it.
    pub(crate) group: Group,
    /// Left out of help and completions (still documented in the surface dump).
    pub(crate) hidden: bool,
    /// Options specific to this command.
    pub(crate) options: &'static [Opt],
    /// Positional arguments, in order.
    pub(crate) args: &'static [Arg],
    /// Subcommands. A command with subcommands takes no positional arguments.
    pub(crate) subcommands: &'static [Command],
}

/// Whether the global option `opt` applies below the top-level command `root`. The words after `sr cargo` are a Cargo
/// command line, and Cargo has only these three of the global options.
pub(crate) fn applies(root: &str, opt: &Opt) -> bool {
    root != "cargo" || matches!(opt.long, "help" | "color" | "offline")
}

/// An option such as `--format <format>`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Opt {
    /// The long name, without dashes.
    pub(crate) long: &'static str,
    pub(crate) short: Option<char>,
    /// The value placeholder for options that take a value.
    pub(crate) value: Option<&'static str>,
    /// The allowed values, if the set is closed.
    pub(crate) values: &'static [&'static str],
    /// Whether it may be given more than once (each value is kept).
    pub(crate) repeatable: bool,
    /// One line of help.
    pub(crate) summary: &'static str,
}

/// A positional argument.
#[derive(Debug)]
pub(crate) struct Arg {
    /// The placeholder, such as `code`.
    pub(crate) name: &'static str,
    /// One line of help.
    pub(crate) summary: &'static str,
    pub(crate) required: bool,
    /// The allowed values, if the set is closed.
    pub(crate) values: &'static [&'static str],
    /// Whether it takes each word after `--` as it is, also a word that is not UTF-8: the arguments of a program.
    pub(crate) rest: bool,
    /// Whether it takes each further word too: one or more names.
    pub(crate) many: bool,
}

/// An environment variable `sr` reads.
#[derive(Debug)]
pub(crate) struct EnvVar {
    pub(crate) name: &'static str,
    pub(crate) summary: &'static str,
}

/// A configuration key (overview §12.5).
#[derive(Debug)]
pub(crate) struct ConfigKey {
    /// The key, as written in the machine config file and `--set`.
    pub(crate) name: &'static str,
    pub(crate) summary: &'static str,
    /// The environment variable that sets it, if any.
    pub(crate) env: Option<&'static str>,
}

/// A diagnostic code.
#[derive(Debug)]
pub(crate) struct Code {
    /// The code, such as `SR0002`.
    pub(crate) code: &'static str,
    /// One line, used as the title of `sr explain`.
    pub(crate) summary: &'static str,
    /// The full explanation shown by `sr explain`.
    pub(crate) explanation: &'static str,
}

/// A legacy form: a form of Cargo that subrosa takes for 12 months. Each use warns with its code,
/// which names the way of subrosa and its gain. The first release 12 months after `since` removes the form.
#[derive(Debug)]
pub(crate) struct Legacy {
    /// The form, as a manifest holds it.
    pub(crate) form: &'static str,
    /// The code of its warning.
    pub(crate) code: &'static str,
    /// The release of subrosa that adds it.
    pub(crate) since: &'static str,
    /// The way of subrosa and its gain. `<name>` is the name of the use.
    pub(crate) way: &'static str,
}

impl Legacy {
    pub(crate) fn warning(&self, message: String, note: &str, name: &str) -> Diagnostic {
        Diagnostic::warning(self.code, message)
            .note(note)
            .note(self.removal())
            .help(self.way.replace("<name>", name))
    }

    /// The release that removes the form.
    pub(crate) fn removal(&self) -> String {
        format!(
            "the first release 12 months after subrosa {} removes the legacy form {}",
            self.since, self.form
        )
    }
}

/// Everything on the surface. Passed explicitly so tests can use their own.
#[derive(Debug)]
pub(crate) struct Surface {
    /// The top-level commands.
    pub(crate) commands: &'static [Command],
    /// Options every command accepts.
    pub(crate) global_options: &'static [Opt],
    /// Options that every command accepts, and that help and completions leave out. The surface dump lists them.
    pub(crate) hidden_options: &'static [Opt],
    pub(crate) env: &'static [EnvVar],
    pub(crate) keys: &'static [ConfigKey],
    pub(crate) codes: &'static [Code],
    /// The legacy forms. Each one is with the code that warns of it.
    pub(crate) legacy: &'static [Legacy],
}

impl Code {
    /// Its title, as `sr explain` gives it: `SR0002: <summary>`.
    pub(crate) fn title(&self) -> String {
        format!("{}: {}", self.code, self.summary)
    }
}

impl Surface {
    /// The code entry for `code`, matched case-insensitively.
    pub(crate) fn code(&self, code: &str) -> Option<&'static Code> {
        self.codes
            .iter()
            // The editor codes are `SR83xx`. The others belong to the native linter.
            .chain(
                TOOLCHAIN_CODES
                    .iter()
                    .filter(|entry| match entry.code.starts_with("SR83") {
                        true => cfg!(feature = "editor"),
                        false => cfg!(feature = "toolchain"),
                    }),
            )
            .find(|entry| entry.code.eq_ignore_ascii_case(code))
    }
}

/// The real surface of `sr`.
pub(crate) static SURFACE: Surface = Surface {
    commands: commands::COMMANDS,
    global_options: &[HELP, VERSION, FORMAT, COLOR, SET, OFFLINE, JOBS, TRACE],
    // `-Z` names no gate until subrosa has an unstable feature (SR0008).
    hidden_options: &[UNSTABLE],
    env: env::ENV,
    keys: keys::KEYS,
    codes: codes::CODES,
    legacy: &[crate::exec::CARGO_TESTS, crate::project::GLOBAL_CFG],
};
