//! Parsing the command line against the surface table.
//!
//! Grammar: `sr [options] <command> [<subcommand>] [options] [--] [args]`.
//! - Global options can be anywhere. The options of a command come after it.
//! - Long options are exact, with no abbreviations. They take values as `--name
//!   value` or `--name=value`. Short options take `-x value` or `-xvalue`.
//! - A separate value cannot start with `-`, because it reads as a missing
//!   value (SR0003). Attach it: `--name=-value` or `-x-value`.
//! - `--` ends the options. For a command that runs a program, each word after it goes to the program as it is.
//! - `sr <name> [args]` runs the extension `sr-<name>` from `PATH` when `<name>` names no command. Each word after
//!   `<name>` goes to the extension as it is.

use std::{
    ffi::{OsStr, OsString},
    path::{Path, PathBuf},
};

use super::surface::{Command, Opt, Surface, UNSTABLE};
use crate::{
    diagnostic::{Diagnostic, closest},
    project::import::table::{self, Disposition},
};

#[derive(Clone, Debug)]
pub(crate) struct Parsed {
    /// The command and subcommands, outermost first. Empty for a bare `sr`.
    pub(crate) commands: Vec<&'static Command>,
    /// Options in order, with their values.
    pub(crate) options: Vec<(&'static Opt, Option<String>)>,
    /// Positional arguments.
    pub(crate) args: Vec<String>,
    /// Each word after `--`, as it is, for a command that runs a program.
    pub(crate) rest: Vec<OsString>,
}

impl Parsed {
    pub(crate) fn flag(&self, long: &str) -> bool {
        self.options.iter().any(|(opt, _)| opt.long == long)
    }

    pub(crate) fn values<'p>(&'p self, long: &str) -> impl Iterator<Item = &'p str> {
        self.options
            .iter()
            .filter(move |(opt, _)| opt.long == long)
            .filter_map(|(_, value)| value.as_deref())
    }

    pub(crate) fn value(&self, long: &str) -> Option<&str> {
        self.values(long).next()
    }

    /// The name of the current command, such as `sr debug surface`.
    pub(crate) fn command_path(&self) -> String {
        command_path(&self.commands)
    }
}

/// `sr` followed by the names of `commands`, such as `sr debug surface`.
pub(crate) fn command_path(commands: &[&Command]) -> String {
    std::iter::once(crate::PROGRAM)
        .chain(commands.iter().map(|command| command.name))
        .collect::<Vec<_>>()
        .join(" ")
}

/// ` for `sr build`` after a diagnostic's message, or nothing at the top level.
fn for_context(commands: &[&Command]) -> String {
    if commands.is_empty() {
        String::new()
    } else {
        format!(" for `{}`", command_path(commands))
    }
}

/// The command named `word` under `parents` (the top-level commands when
/// `parents` is empty). Hidden commands are found but never suggested.
///
/// # Errors
///
/// Returns SR0001, suggesting the closest visible name.
pub(crate) fn find_command(
    surface: &'static Surface,
    parents: &[&'static Command],
    word: &str,
) -> Result<&'static Command, Diagnostic> {
    #[cfg(feature = "toolchain")]
    if let ([], "lint") = (parents, word) {
        return Ok(&super::surface::LINT);
    }
    // The editor preview: `sr lsp`, with `sr editor lsp` as its earlier name.
    #[cfg(feature = "editor")]
    match (parents, word) {
        ([], "lsp") => return Ok(&super::surface::LSP),
        ([root], "lsp") if root.name == "editor" => return Ok(&super::surface::LSP),
        ([root], "syntax") if root.name == "query" => return Ok(&super::surface::SYNTAX),
        ([root], "code") if root.name == "query" => return Ok(&super::surface::CODE),
        _ => {}
    }
    let choices = parents.last().map_or(surface.commands, |command| command.subcommands);
    if let Some(command) = choices.iter().find(|command| command.name == word) {
        return Ok(command);
    }
    let names = choices
        .iter()
        .filter(|command| !command.hidden)
        .map(|command| command.name);
    let mut diagnostic = Diagnostic::error("SR0001", format!("unknown command `{word}`{}", for_context(parents)));
    if let Some(suggestion) = closest(word, names) {
        diagnostic = diagnostic.help(format!("did you mean `{suggestion}`?"));
    }
    if parents.is_empty() && can_name(word) {
        diagnostic = match program(word) {
            Some(_) => diagnostic.help(format!(
                "to run the extension `sr-{word}`, write `{word}` first: `sr {word}`"
            )),
            None => diagnostic.note(format!("no program `sr-{word}` is on `PATH`")),
        };
    }
    Err(diagnostic.help(format!("run `{} --help` to list commands", command_path(parents))))
}

/// The name of the extension that `args` starts with: a first word that can name one and names no command
/// of `surface`. When `sr-<name>` is on `PATH`, subrosa reads no word after the name.
pub(crate) fn extension<'a>(surface: &Surface, args: &'a [OsString]) -> Option<&'a str> {
    let name = args.first()?.to_str()?;
    #[cfg(feature = "toolchain")]
    if name == super::surface::LINT.name {
        return None;
    }
    #[cfg(feature = "editor")]
    if name == super::surface::LSP.name {
        return None;
    }
    (can_name(name) && !surface.commands.iter().any(|command| command.name == name)).then_some(name)
}

/// The program of the extension `name`: the file `sr-<name>` in a directory of `PATH`.
pub(crate) fn program(name: &str) -> Option<PathBuf> {
    crate::sys::process::found(format!("{}-{name}", crate::PROGRAM))
}

/// Whether `word` can name an extension: one file name that does not start with `-`. Thus `program` reads only `PATH`.
fn can_name(word: &str) -> bool {
    !word.starts_with('-') && Path::new(word).file_name() == Some(OsStr::new(word))
}

/// SR0006 when the current command's next argument is required but was not
/// given.
pub(crate) fn missing_argument(parsed: &Parsed) -> Option<Diagnostic> {
    let missing = parsed
        .commands
        .last()
        .and_then(|command| command.args.get(parsed.args.len()))
        .filter(|arg| arg.required)?;
    Some(
        Diagnostic::error(
            "SR0006",
            format!("`{}` needs <{}>", parsed.command_path(), missing.name),
        )
        .help(format!("run `{} --help` for its usage", parsed.command_path())),
    )
}

/// Parses `args` (without the program name).
///
/// # Errors
///
/// Returns the first usage problem as a coded diagnostic.
pub(crate) fn parse(surface: &'static Surface, args: &[OsString]) -> Result<Parsed, Diagnostic> {
    let mut parsed = Parsed {
        commands: Vec::new(),
        options: Vec::new(),
        args: Vec::new(),
        rest: Vec::new(),
    };
    let mut only_args = false;
    let mut index = 0;
    while let Some(raw) = args.get(index) {
        index += 1;
        let Some(token) = raw.to_str() else {
            return Err(Diagnostic::error(
                "SR0010",
                format!("argument {raw:?} is not valid UTF-8"),
            ));
        };
        if only_args || token == "-" || !token.starts_with('-') {
            positional(surface, &mut parsed, token)?;
            continue;
        }
        if token == "--" {
            if parsed
                .commands
                .last()
                .and_then(|command| command.args.last())
                .is_some_and(|arg| arg.rest)
            {
                parsed.rest = args[index..].to_vec();
                break;
            }
            only_args = true;
            continue;
        }
        let (opt, inline_value) = find_option(surface, &parsed, token)?;
        let value = match (opt.value, inline_value) {
            (None, None) => None,
            (None, Some(_)) => {
                return Err(Diagnostic::error(
                    "SR0005",
                    format!("`--{}` does not take a value", opt.long),
                ));
            }
            (Some(_), Some(value)) => Some(value),
            (Some(placeholder), None) => {
                let next = args
                    .get(index)
                    .and_then(|next| next.to_str())
                    .filter(|next| !next.starts_with('-'));
                let Some(next) = next else {
                    return Err(Diagnostic::error("SR0003", format!("`--{}` needs a value", opt.long))
                        .help(format!("write `--{} <{placeholder}>`", opt.long)));
                };
                index += 1;
                Some(next.to_owned())
            }
        };
        if let Some(value) = &value
            && !opt.values.is_empty()
            && !opt.values.contains(&value.as_str())
        {
            return Err(
                Diagnostic::error("SR0004", format!("`{value}` is not a valid value for `--{}`", opt.long))
                    .help(format!("use one of: {}", opt.values.join(", "))),
            );
        }
        if !opt.repeatable && parsed.flag(opt.long) {
            return Err(Diagnostic::error(
                "SR0009",
                format!("`--{}` is given more than once", opt.long),
            ));
        }
        parsed.options.push((opt, value));
    }
    refuse_gates(&parsed)?;
    Ok(parsed)
}

/// SR0008 for the first `-Z` of `parsed`: subrosa has no unstable gate. The help gives the way of subrosa of the `-Z`
/// of Cargo of that name.
fn refuse_gates(parsed: &Parsed) -> Result<(), Diagnostic> {
    let Some(gate) = parsed.value(UNSTABLE.long) else {
        return Ok(());
    };
    let mut diagnostic = Diagnostic::error("SR0008", format!("`-Z {gate}` names no gate of subrosa"));
    if let Some(row) = table::config(&["unstable", gate]) {
        diagnostic = diagnostic.help(format!("the `-Z {gate}` of Cargo: {}", row.sr));
    }
    Err(diagnostic)
}

fn positional(surface: &'static Surface, parsed: &mut Parsed, token: &str) -> Result<(), Diagnostic> {
    let choices: &'static [Command] = match parsed.commands.last() {
        None => surface.commands,
        Some(command) => command.subcommands,
    };
    // Once a command takes arguments, words are arguments, not commands.
    if choices.is_empty() || !parsed.args.is_empty() {
        let command = parsed.commands.last();
        // The words of a program come only after `--`.
        let limit = command.map_or(0, |command| {
            match command.args.iter().any(|arg| arg.many && !arg.rest) {
                true => usize::MAX,
                false => command.args.iter().filter(|arg| !arg.rest).count(),
            }
        });
        if parsed.args.len() >= limit {
            return Err(Diagnostic::error(
                "SR0005",
                format!("unexpected argument `{token}`{}", for_context(&parsed.commands)),
            )
            .help(format!("run `{} --help` for its usage", parsed.command_path())));
        }
        if let Some(arg) = command.and_then(|command| command.args.get(parsed.args.len()))
            && !arg.values.is_empty()
            && !arg.values.contains(&token)
        {
            return Err(
                Diagnostic::error("SR0004", format!("`{token}` is not a valid <{}>", arg.name))
                    .help(format!("use one of: {}", arg.values.join(", "))),
            );
        }
        parsed.args.push(token.to_owned());
        return Ok(());
    }
    let command = find_command(surface, &parsed.commands, token)?;
    parsed.commands.push(command);
    Ok(())
}

/// The option named by `token`, and its value if written as `--name=value`
/// or `-xvalue`.
fn find_option(
    surface: &'static Surface,
    parsed: &Parsed,
    token: &str,
) -> Result<(&'static Opt, Option<String>), Diagnostic> {
    let command_options = parsed.commands.last().map_or(&[][..], |command| command.options);
    let all = || {
        (surface.global_options.iter())
            .chain(surface.hidden_options)
            .chain(command_options)
    };
    let found = if let Some(long) = token.strip_prefix("--") {
        let (name, value) = long
            .split_once('=')
            .map_or((long, None), |(name, value)| (name, Some(value.to_owned())));
        all().find(|opt| opt.long == name).map(|opt| (opt, value))
    } else {
        let mut chars = token.chars().skip(1);
        let short = chars.next();
        let rest: String = chars.collect();
        all()
            .find(|opt| opt.short.is_some() && opt.short == short)
            .and_then(|opt| match (opt.value, rest.is_empty()) {
                (_, true) => Some((opt, None)),
                (Some(_), false) => Some((opt, Some(rest))),
                (None, false) => None,
            })
    };
    found.ok_or_else(|| {
        let name = token.split('=').next().unwrap_or(token);
        let mut diagnostic = Diagnostic::error(
            "SR0002",
            format!("unknown option `{name}`{}", for_context(&parsed.commands)),
        );
        let command = parsed.commands.first().map_or("", |command| command.name);
        let row = table::flag(command, name);
        if let Some(row) = row.filter(|row| matches!(row.disposition, Disposition::Invocation)) {
            diagnostic = diagnostic.help(format!("subrosa writes the `{name}` of Cargo as `{}`", row.sr));
        } else if let Some(row) = row.filter(|row| matches!(row.disposition, Disposition::Unsupported)) {
            diagnostic = diagnostic.help(format!("subrosa takes no `{name}` of Cargo: {}", row.sr));
        } else if let Some(suggestion) = closest(name.trim_start_matches('-'), all().map(|opt| opt.long)) {
            diagnostic = diagnostic.help(format!("did you mean `--{suggestion}`?"));
        }
        diagnostic.help(format!(
            "run `{} --help` for the options it accepts",
            parsed.command_path()
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::super::surface::{Arg, COLOR, Code, EnvVar, Group, HELP};
    use super::*;

    const JOBS: Opt = Opt {
        long: "jobs",
        short: Some('j'),
        value: Some("n"),
        values: &[],
        repeatable: false,
        summary: "",
    };

    static TEST: Surface = Surface {
        commands: &[
            Command {
                name: "build",
                summary: "",
                detail: "",
                group: Group::Help,
                hidden: false,
                options: &[JOBS],
                args: &[Arg {
                    name: "target",
                    summary: "",
                    required: false,
                    values: &[],
                    rest: false,
                    many: false,
                }],
                subcommands: &[],
            },
            Command {
                name: "store",
                summary: "",
                detail: "",
                group: Group::Help,
                hidden: false,
                options: &[],
                args: &[],
                subcommands: &[Command {
                    name: "gc",
                    summary: "",
                    detail: "",
                    group: Group::Help,
                    hidden: false,
                    options: &[],
                    args: &[],
                    subcommands: &[],
                }],
            },
        ],
        global_options: &[HELP, COLOR],
        hidden_options: &[UNSTABLE],
        env: &[EnvVar { name: "X", summary: "" }],
        keys: &[],
        codes: &[Code {
            code: "SR0001",
            summary: "",
            explanation: "",
        }],
        legacy: &[],
    };

    fn parse_words(words: &[&str]) -> Result<Parsed, Diagnostic> {
        let args: Vec<OsString> = words.iter().map(OsString::from).collect();
        parse(&TEST, &args)
    }

    fn error(words: &[&str]) -> Diagnostic {
        parse_words(words).expect_err("should fail")
    }

    /// Contract: the parser reads short and long options in each
    /// form (`-j8`, `-j 8`, `--color auto`, `--color=never`) and global options
    /// before the command. Each word after `--` is an argument. Expected values
    /// are derived by hand from these rules. Catches a word after `--` read as
    /// an option, and an extra argument accepted.
    #[test]
    fn commands_options_and_arguments() {
        let parsed = parse_words(&["--color=never", "build", "-j", "8", "x86", "--", "--not-an-option"]);
        let err = parsed.expect_err("two positional arguments");
        assert_eq!(err.code, "SR0005");

        let parsed = parse_words(&["build", "-j8", "--color", "auto", "x86"]).unwrap();
        assert_eq!(parsed.command_path(), "sr build");
        let options: Vec<(&str, Option<&str>)> = parsed
            .options
            .iter()
            .map(|(opt, value)| (opt.long, value.as_deref()))
            .collect();
        assert_eq!(options, [("jobs", Some("8")), ("color", Some("auto"))]);
        assert_eq!(parsed.args, ["x86"]);

        let parsed = parse_words(&["build", "--", "-weird-target"]).unwrap();
        assert_eq!(parsed.args, ["-weird-target"]);
    }

    /// Contract: each usage error has its own code from the surface table, and
    /// an unknown command or option suggests the closest name. A flag of Cargo
    /// that subrosa writes another way names the form of subrosa. Expected codes come from
    /// that table. Catches an abbreviated option accepted, a repeated option
    /// accepted, a missing suggestion, and `--frozen` with no form of subrosa.
    #[test]
    fn usage_errors_are_coded_with_suggestions() {
        let unknown = error(&["biuld"]);
        assert_eq!(unknown.code, "SR0001");
        assert_eq!(unknown.help[0], "did you mean `build`?");
        let option = error(&["build", "--jbos", "2"]);
        assert_eq!(option.code, "SR0002");
        assert_eq!(option.message, "unknown option `--jbos` for `sr build`");
        assert_eq!(option.help[0], "did you mean `--jobs`?");
        assert_eq!(error(&["build", "--jo", "2"]).code, "SR0002", "no abbreviations");
        let frozen = error(&["build", "--frozen"]);
        assert_eq!(frozen.code, "SR0002");
        assert_eq!(
            frozen.help[0],
            "subrosa writes the `--frozen` of Cargo as `--locked --offline`"
        );
        assert_eq!(error(&["build", "--jobs"]).code, "SR0003");
        assert_eq!(error(&["--color", "rainbow"]).code, "SR0004");
        assert_eq!(error(&["build", "--help=yes"]).code, "SR0005");
        assert_eq!(error(&["build", "-j", "1", "-j", "2"]).code, "SR0009");
        assert_eq!(error(&["store", "compact"]).code, "SR0001");
    }

    /// Contract: subrosa has no unstable gate, so each `-Z` is SR0008, with the way of subrosa of the `-Z` of Cargo of
    /// that name. Catches a `-Z` that a command takes. Oracle: the help of the `unstable` row of the Cargo table.
    #[test]
    fn each_gate_is_refused() {
        let other = error(&["-Z", "other", "store", "gc"]);
        assert_eq!(other.code, "SR0008");
        assert_eq!(
            other.help,
            ["the `-Z other` of Cargo: subrosa takes no flag of a nightly Cargo"]
        );
    }

    /// Contract: an argument that is not UTF-8 fails with SR0010. The parser
    /// never changes it to a lossy string. Catches a lossy conversion that runs
    /// the command on changed input.
    #[cfg(unix)]
    #[test]
    fn non_utf8_arguments_are_rejected() {
        use std::os::unix::ffi::OsStringExt;
        let err = parse(&TEST, &[OsString::from_vec(vec![0xff])]).unwrap_err();
        assert_eq!(err.code, "SR0010");
    }
}
