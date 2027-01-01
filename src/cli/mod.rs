//! The command line: parse against the surface table, run, render.
//!
//! Status and diagnostics go to stderr, results to stdout. With
//! `--format json`, stdout carries JSON records only, each tagged with its
//! `type`, help and completion scripts included, and nothing is decorated.
//! `records` holds the record types.

pub(crate) mod args;
mod cargo;
mod ci;
mod complete;
mod edit;
mod editor;
mod evidence;
mod export;
mod fmt;
mod github;
mod help;
mod import;
mod junit;
#[cfg(feature = "toolchain")]
mod lint;
mod live;
mod lock;
#[cfg(feature = "editor")]
mod lsp;
mod package;
mod plan;
mod program;
mod publish;
mod query;
mod records;
mod release;
pub mod render;
mod report;
pub use report::report_panics;
mod skill;
mod store;
pub(crate) mod surface;
pub mod term;
mod timings;
mod toolchain;
mod tools;
mod width_table;

use std::{
    ffi::OsString,
    fmt::Write as _,
    io::{self, IsTerminal, Read, Write},
    path::{Path, PathBuf},
    pin::Pin,
    process::{self, ExitCode},
    sync::{OnceLock, atomic::Ordering},
    time::{Duration, Instant},
};

use crate::{
    diagnostic::{Diagnostic, Severity},
    engine::{
        Engine,
        inputs::{Variables, unreadable},
    },
    exec::Class,
    ops::query::{Moved, Worker},
    sys::rt,
    toolchain::Mode,
};
use args::Parsed;
use surface::{Command, Opt, SURFACE, Surface};
use term::{ColorChoice, Style};

/// How results and diagnostics are written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Format {
    /// For people.
    Human,
    /// JSON records, one per line, on stdout.
    Json,
}

/// What a run produced besides its stdout: text for stderr, and the exit code.
#[derive(Debug, Default)]
pub(crate) struct Output {
    /// Written to stderr after stdout.
    pub(crate) stderr: String,
    pub(crate) code: u8,
    /// The summary line of an operation, or the message of its last error: the last program status report.
    pub(crate) summary: String,
    /// The program of `sr run`, which runs in place of subrosa once its output is written.
    pub(crate) program: Option<Program>,
}

/// A child process and the optional lock that keeps its tool or Rust installation in the store.
#[derive(Debug)]
pub struct Program {
    command: process::Command,
    guard: Option<crate::sys::fs::Lock>,
}

/// How `sr` ends: with an exit code, or with a program in its place: that of `sr run`, or an extension.
#[derive(Debug)]
pub enum Exit {
    /// The exit code of subrosa.
    Code(ExitCode),
    /// The program, which runs once the runtime of subrosa ends.
    Run(Box<Program>),
    /// An interrupt stopped the command, so subrosa ends as its signal ends a process.
    Interrupted,
}

/// Bytes of stdout buffered before a write. Results stream through it, so no command retains its whole output.
const STDOUT_BUFFER: usize = 64 * 1024;
/// Bytes of human stderr text that a command holds before it writes them after the results of stdout (see [`spill`]).
const STDERR_BUFFER: usize = 64 * 1024;

pub(crate) const EXIT_OK: u8 = 0;
pub(crate) const EXIT_FAILED: u8 = 1;
/// Exit code for usage and configuration errors, where nothing ran.
pub(crate) const EXIT_USAGE: u8 = 2;
/// Whether this `sr` is a run-only build (`deny.toml` targets). No release includes one yet. It runs the tests of a
/// bundle and checks shard records, and SR0019 refuses each other command that does work.
const RUN_ONLY: bool = cfg!(any(
    target_arch = "riscv64",
    target_arch = "powerpc64",
    target_arch = "s390x"
));

/// Runs `sr` with `args` (without the program name) and writes the result, or gives the extension that `args` names.
/// An interrupt stops the command and discards its unwritten output. The trace ends either way.
pub async fn main(runtime: &rt::Context, args: &[OsString]) -> Exit {
    use rt::coordinator;
    let (worker, args) = match args {
        [role, id, command @ ..] if role == coordinator::WORKER => (Some(id), command),
        _ => (None, args),
    };
    let mut stop = None;
    // The ordinary dispatch handles help, usage errors and private edits directly.
    let parsed = args
        .iter()
        .any(|word| word == "editor" || word == "build" || word == "check")
        .then(|| args::parse(&SURFACE, args).ok())
        .flatten()
        .filter(|p| !p.flag(surface::HELP.long) && !p.flag(surface::VERSION.long));
    let draft = parsed
        .as_ref()
        .filter(|p| p.command_path() == "sr editor check")
        .and_then(|p| editor::argument(p, true).ok()?.1);
    let (mut caller, mut part) = (None, Worker::Never);
    if let Some(p) = parsed
        .as_ref()
        .filter(|p| matches!(p.command_path().as_str(), "sr build" | "sr check") && !p.flag("plan") && !p.flag("edits"))
        && crate::sys::process::own()
    {
        if let Some(id) = worker {
            caller = crate::sys::process::build_caller(id);
            if let Some(&[_, _, size, ref started @ ..]) = caller.as_deref() {
                static MOVED: OnceLock<Moved> = OnceLock::new();
                let started = started.first().map(|started| started.cast_signed());
                match crate::sys::process::sent_state(runtime, size).await {
                    Ok(state) => part = Worker::Continues(MOVED.get_or_init(|| Moved::new(state, started))),
                    Err(cause) => return Exit::Code(error(args, &unworked(&cause))),
                }
            }
        } else if rt::independent() {
            // One process writes the trace. Another worker would repeat the output of the earlier builds.
            if [surface::TRACE.long, "all-contexts", "msrv"]
                .iter()
                .any(|long| p.flag(long))
                || p.value("target") == Some(crate::exec::UNIVERSAL)
            {
                return match runtime.interruptible(worked(runtime, Duration::ZERO, None)).await {
                    None => Exit::Interrupted,
                    Some(Ok(code)) => Exit::Code(code.into()),
                    Some(Err(failed)) => Exit::Code(error(args, &failed)),
                };
            }
            part = Worker::Offered;
        }
    }
    let limit = draft.as_ref().map_or(coordinator::LIMIT, |draft| draft.timeout);
    let mut deadline = std::pin::pin!(rt::sleep(limit));
    if worker.is_some() && caller.is_none()
        || draft.is_some() && std::env::var_os("SUBROSA_COORDINATOR").as_deref() == Some("1".as_ref())
    {
        let failed = |cause: io::Error| {
            Exit::Code(error(
                args,
                &Diagnostic::error("SR5004", format!("cannot run the coordinator worker: {cause}")),
            ))
        };
        if let Some(id) = worker {
            let Some(id) = id
                .to_str()
                .and_then(|value| value.parse().ok())
                .filter(|_| draft.is_some())
            else {
                return failed(io::Error::other("invalid coordinator request"));
            };
            match coordinator::worker(&id) {
                Ok(receiver) => stop = Some(receiver),
                Err(cause) => return failed(cause),
            }
        } else if crate::sys::process::own() {
            let request = async {
                let client = match coordinator::client().await {
                    Ok(client) => client,
                    Err(cause) => {
                        let warning = Diagnostic::warning("SR5004", format!("cannot reach the coordinator: {cause}"))
                            .help("subrosa will check this draft without the coordinator");
                        editor_notice(args, warning).await;
                        return None;
                    }
                };
                Some(crate::sys::process::coordinated(runtime, args, &client.id).await)
            };
            match runtime.interruptible(rt::until(deadline.as_mut(), request)).await {
                None => return Exit::Interrupted,
                Some(Err(())) => return expired(args, limit).await,
                Some(Ok(Some(Ok(code)))) => return Exit::Code(code),
                Some(Ok(Some(Err(cause)))) => return failed(cause),
                // No service accepted the request. The ordinary command still owns all its input.
                Some(Ok(None)) => {}
            }
        }
    }
    if let Some(selected) = cargo::selected(args) {
        return match runtime.interruptible(rt::boxed(|| cargo::run(runtime, selected))).await {
            Some(exit) => Exit::Code(exit),
            None => Exit::Interrupted,
        };
    }
    if let Some(program) = args::extension(&SURFACE, args).and_then(args::program) {
        return extension(runtime, program, &args[1..]).await;
    }
    let (environment, format) = (rendering(args, caller.as_deref(), part), format(args));
    // A wait that work starts says so at once (SR5048).
    runtime.notify(move |notice| live::warn(notice, environment, format));
    // Each write takes the lock of stdout, so another thread can write between two writes.
    let mut stdout = io::BufWriter::with_capacity(STDOUT_BUFFER, io::stdout());
    let trace = early_value(args, &surface::TRACE).map(|path| (path, runtime.start_trace(Path::new(path))));
    let operation = run(runtime, &SURFACE, args, environment, &mut stdout);
    let output = if caller.is_some() {
        Ok(runtime
            .interruptible(rt::until(crate::sys::process::disconnected(), operation))
            .await
            .and_then(Result::ok))
    } else if let Some(ref mut stop) = stop {
        Ok(rt::until(stop.next(), operation).await.ok())
    } else if draft.is_some() {
        runtime.interruptible(rt::until(deadline, operation)).await.transpose()
    } else {
        Ok(runtime.interruptible(operation).await)
    };
    let stopped = trace.and_then(|(path, started)| {
        let error = started.err().or_else(|| runtime.end_trace());
        error.map(|error| (path, error))
    });
    match output {
        Ok(Some(mut output)) => {
            if let Some((path, error)) = stopped {
                let warning = Diagnostic::warning("SR0015", format!("cannot write the trace `{path}`: {error}"));
                report(&mut output.stderr, &mut stdout, &warning, format, environment);
            }
            if live::WORKING.load(Ordering::Acquire) {
                let state = if output.code == EXIT_OK { "done" } else { "error" };
                output.stderr.push_str(&term::status(state, None, &output.summary));
            }
            let code = finish(stdout, &mut output);
            match output.program {
                Some(program) => Exit::Run(Box::new(program)),
                None => Exit::Code(code),
            }
        }
        stopped => {
            // The bytes that the command wrote into its store count for the next sweep.
            crate::store::keep_growth();
            drop(stdout.into_parts());
            if stopped.is_err() {
                expired(args, limit).await
            } else {
                Exit::Interrupted
            }
        }
    }
}

/// The reader can stop on either stream. Keep a failed stream out of the other stream's path.
async fn editor_notice(args: &[OsString], diagnostic: Diagnostic) {
    let (format, environment) = (format(args), environment(args));
    let write = rt::request_io("sr-draft-notice", move || {
        let mut stderr = String::new();
        report(&mut stderr, &mut io::stdout(), &diagnostic, format, environment);
        emit(&mut io::stderr(), stderr.as_bytes());
        Ok(())
    });
    // An unavailable stream cannot report the failure. Keep the command status.
    drop(write.await);
}

async fn expired(args: &[OsString], limit: std::time::Duration) -> Exit {
    let message = if limit == rt::coordinator::LIMIT {
        "the editor request exceeded 15 minutes".to_owned()
    } else {
        format!("the editor request exceeded {} ms", limit.as_millis())
    };
    let notice = editor_notice(args, Diagnostic::error("SR5004", message));
    // The same full pipe can also block this last notice.
    rt::until(rt::sleep(limit.min(rt::coordinator::HANDSHAKE)), notice)
        .await
        .unwrap_or_default();
    Exit::Code(ExitCode::FAILURE)
}

/// Gives the extension `program`, with each word of `args` as it is. `SUBROSA` names the subrosa that runs, and
/// `SUBROSA_ROOT` the root of the project of the working directory. Outside a project, `SUBROSA_ROOT` is unset. A new engine finds
/// the root, so the start reads no state and no store. SR5004 when subrosa cannot find its own path.
async fn extension(runtime: &rt::Context, program: PathBuf, args: &[OsString]) -> Exit {
    let mut command = process::Command::new(&program);
    command.args(args);
    let mut engine = Engine::new(runtime, Variables::default());
    match crate::project::find(runtime, &mut engine, Path::new(".")).await {
        Ok(root) if root.trial.is_none() => command.env("SUBROSA_ROOT", &*root.dir),
        _ => command.env_remove("SUBROSA_ROOT"),
    };
    match std::env::current_exe() {
        Ok(sr) => {
            command.env("SUBROSA", sr);
            Exit::Run(Box::new(Program { command, guard: None }))
        }
        Err(failed) => {
            let message = format!(
                "cannot run `{}`: subrosa cannot find its own path: {failed}",
                program.display()
            );
            Exit::Code(error(&[], &Diagnostic::error("SR5004", message)))
        }
    }
}

/// Ends subrosa or launches its final program. JSON mode streams the output of `sr run`.
pub fn end(args: &[OsString], exit: Exit) -> ExitCode {
    match exit {
        Exit::Code(code) => code,
        Exit::Interrupted => crate::sys::rt::end_interrupted(),
        Exit::Run(program) => {
            let Program { command, guard } = *program;
            let path = Path::new(command.get_program()).display().to_string();
            // An extension owns each word after its name, so subrosa reads none of them.
            let own = args::extension(&SURFACE, args).map_or(args, |_| &[]);
            let failed = match format(own) {
                Format::Human if guard.is_some() => match program::tool(command) {
                    Ok(code) => return code,
                    Err(error) => error,
                },
                Format::Human => crate::sys::process::replace(command),
                Format::Json => match program::run(command) {
                    Ok(code) => return code,
                    // A consumer that closed stdout ended the stream.
                    Err(error) if error.kind() == io::ErrorKind::BrokenPipe => return ExitCode::SUCCESS,
                    Err(error) => error,
                },
            };
            error(
                own,
                &Diagnostic::error("SR5004", format!("cannot run `{path}`: {failed}")),
            )
        }
    }
}

/// Reports a failure that prevents a command from starting.
pub fn error(args: &[OsString], diagnostic: &Diagnostic) -> ExitCode {
    let mut stderr = String::new();
    let mut stdout = io::stdout().lock();
    report(&mut stderr, &mut stdout, diagnostic, format(args), environment(args));
    finish(
        stdout,
        &mut Output {
            stderr,
            code: EXIT_FAILED,
            ..Output::default()
        },
    )
}

/// The output format selected before full argument parsing.
fn format(args: &[OsString]) -> Format {
    match early_value(args, &surface::FORMAT) {
        Some("json") => Format::Json,
        _ => Format::Human,
    }
}

/// Reads terminal facts once for a command line.
fn environment(args: &[OsString]) -> Environment {
    rendering(args, None, Worker::Never)
}

/// Runs this command in a build worker, which writes to the streams of this process. The worker takes the time that the
/// command `ran` and the last status report from here, and goes on with the session that `moved`. Gives its exit code.
/// SR5004 when it does not run.
async fn worked(runtime: &rt::Context, ran: Duration, moved: Option<Moved>) -> Result<u8, Diagnostic> {
    let flags = terminal_flags() | (u8::from(live::WORKING.swap(false, Ordering::AcqRel)) << 3);
    let mut facts = vec![flags.into(), u64::try_from(ran.as_micros()).unwrap_or(u64::MAX)];
    let sent = moved.and_then(|Moved { state, started }| {
        let state = state.into_inner()?;
        facts.push(state.len() as u64);
        facts.extend(started.map(i64::cast_unsigned));
        Some(state)
    });
    (crate::sys::process::build_worker(runtime, &facts, sent).await).map_err(|cause| unworked(&cause))
}

fn unworked(cause: &io::Error) -> Diagnostic {
    Diagnostic::error("SR5004", format!("cannot run the build worker: {cause}"))
}

/// Check the caller's actual handles. The worker only sees pipes, including on a Windows console.
fn terminal_flags() -> u8 {
    let terminal = io::stderr().is_terminal();
    let stdout = io::stdout().is_terminal();
    #[cfg(windows)]
    let (stdout, ansi) = (
        stdout && crate::sys::terminal_escapes(&io::stdout()),
        terminal && crate::sys::terminal_escapes(&io::stderr()),
    );
    #[cfg(not(windows))]
    let ansi = terminal;
    u8::from(stdout) | (u8::from(terminal) << 1) | (u8::from(ansi) << 2)
}

/// The environment of the command `args`, with the part `worker` of a build worker in it. In that worker, `caller`
/// holds the facts that [`worked`] gave.
fn rendering(args: &[OsString], caller: Option<&[u64]>, worker: Worker<'static>) -> Environment {
    let color = ColorChoice::parse(early_value(args, &surface::COLOR).unwrap_or("auto")).unwrap_or(ColorChoice::Auto);
    // The variables of the terminal. `Variables::of_process` reads those of an operation.
    let env = |name: &str| std::env::var_os(name);
    let human = format(args) == Format::Human;
    let actions = human && env("GITHUB_ACTIONS").is_some_and(|value| value == "true");
    let (flags, before) = match caller {
        Some(&[flags, before, ..]) => (flags, before),
        _ => (terminal_flags().into(), 0),
    };
    let (stdout, terminal, ansi) = (flags & 1 != 0, flags & 2 != 0, flags & 4 != 0);
    live::WORKING.fetch_or(flags & 8 != 0, Ordering::AcqRel);
    let live = !actions && ansi && env("TERM").is_none_or(|term| term != "dumb");
    Environment {
        stdout_color: color.enabled(stdout, env),
        stderr_color: color.enabled(ansi, env),
        width: term::width(env("COLUMNS").as_deref().and_then(std::ffi::OsStr::to_str)),
        live,
        plain_progress: human
            && !live
            && (actions || terminal && !ansi || env("CI").is_some_and(|value| value == "true")),
        accent: human && live && env("COLORTERM").is_some_and(|value| value == "truecolor" || value == "24bit"),
        cases: false,
        check: None,
        github: actions.then(|| {
            let summary = env("GITHUB_STEP_SUMMARY").filter(|path| !path.is_empty());
            github::Github::process(summary.map(PathBuf::from))
        }),
        worker,
        before: Duration::from_micros(before),
    }
}

/// Writes the rest of stdout, then stderr, and returns the exit code.
fn finish(mut stdout: impl Write, output: &mut Output) -> ExitCode {
    written(&mut stdout, &mut output.stderr);
    ExitCode::from(output.code)
}

/// Writes command output. A failed output stream does not change the command result.
fn emit(out: &mut impl Write, bytes: &[u8]) {
    drop(out.write_all(bytes));
}

/// Writes a formatted line under the command output policy of [`emit`].
fn emit_line(out: &mut impl Write, args: std::fmt::Arguments<'_>) {
    drop(writeln!(out, "{args}"));
}

/// Writes the results that `stdout` holds, then the text of `stderr`, and empties `stderr`. Returns whether stdout is
/// open. A closed pipe (`sr help | head`) is not an error worth reporting, and stderr has nowhere else to go, so a
/// closed stdout drops the text.
fn written(stdout: &mut impl Write, stderr: &mut String) -> bool {
    let open = stdout.flush().is_ok();
    if open {
        emit(&mut io::stderr(), stderr.as_bytes());
    }
    stderr.clear();
    open
}

/// [`written`], when `stderr` holds more than [`STDERR_BUFFER`] bytes. So a command holds a bounded part of its human
/// text, also with thousands of diagnostics, and each text still comes after each result that stdout got before it.
fn spill(stdout: &mut impl Write, stderr: &mut String) {
    if stderr.len() > STDERR_BUFFER {
        written(stdout, stderr);
    }
}

/// [`written`], then the bytes of the file at `path` as they are, in parts of [`STDERR_BUFFER`] bytes, then a line
/// break when they end with none. So no output of a test run is in memory whole. A file that subrosa cannot read gives what
/// subrosa read of it.
fn streamed(stdout: &mut impl Write, stderr: &mut String, path: &Path) {
    let file = written(stdout, stderr)
        .then(|| std::fs::File::open(path).ok())
        .flatten();
    let Some(mut file) = file else {
        return;
    };
    let (mut part, mut last) = (vec![0; STDERR_BUFFER], b'\n');
    let mut out = io::stderr().lock();
    while let Ok(read @ 1..) = file.read(&mut part) {
        if out.write_all(&part[..read]).is_err() {
            return;
        }
        last = part[read - 1];
    }
    if last != b'\n' {
        emit(&mut out, b"\n");
    }
}

/// Facts about the terminal, decided once so `run` stays deterministic.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Environment {
    pub(crate) stdout_color: bool,
    pub(crate) stderr_color: bool,
    /// The wrap width.
    pub(crate) width: usize,
    /// Whether stderr supports a live progress line.
    pub(crate) live: bool,
    /// Whether a plain output stream gets progress during a slow operation.
    pub(crate) plain_progress: bool,
    /// Whether the live terminal supports the true-color accent.
    pub(crate) accent: bool,
    /// Whether the user asked for the output of each test.
    pub(crate) cases: bool,
    /// The required check of `sr ci` that owns this output.
    pub(crate) check: Option<&'static str>,
    /// The GitHub output of human output, when `GITHUB_ACTIONS` is `true`.
    pub(crate) github: Option<&'static github::Github>,
    /// The part of the build worker in `sr build` and `sr check`.
    pub(crate) worker: Worker<'static>,
    /// The time that the command ran before this process took it.
    pub(crate) before: Duration,
}

impl Environment {
    /// When an operation that starts now started, with the time that another process of the command ran.
    fn started(&self) -> Instant {
        let now = Instant::now();
        now.checked_sub(self.before).unwrap_or(now)
    }
}

/// Parses and runs a command line against `surface`. Results stream into `stdout`.
/// A write error, such as a closed pipe, ends the output without failing the command.
pub(crate) async fn run(
    runtime: &rt::Context,
    surface: &'static Surface,
    args: &[OsString],
    environment: Environment,
    stdout: &mut impl Write,
) -> Output {
    let format = format(args);
    let mut output = Output {
        code: EXIT_OK,
        ..Output::default()
    };
    let parsed = match args::parse(surface, args) {
        Ok(parsed) => parsed,
        Err(diagnostic) => {
            report(&mut output.stderr, stdout, &diagnostic, format, environment);
            output.code = EXIT_USAGE;
            return output;
        }
    };
    let environment = Environment {
        cases: parsed.flag("no-capture"),
        ..environment
    };
    match dispatch(
        runtime,
        surface,
        &parsed,
        format,
        environment,
        stdout,
        (&mut output.stderr, &mut output.program),
    )
    .await
    {
        Ok(()) => output.summary = output.stderr.lines().last().unwrap_or_default().to_owned(),
        Err((diagnostics, code)) => {
            reports(&diagnostics, format, environment, (stdout, &mut output.stderr));
            // A terminal names the explanation of the failure one time, as rustc does. GitHub output stays short,
            // and a usage error names its help.
            if format == Format::Human
                && code != EXIT_USAGE
                && environment.github.is_none()
                && let Some(error) = diagnostics
                    .iter()
                    .rfind(|diagnostic| matches!(diagnostic.severity, Severity::Error))
            {
                writeln!(output.stderr, "Run `sr explain {}` for the explanation.", error.code).unwrap_or_default();
            }
            output.code = code;
            output.summary = diagnostics.last().map_or_else(
                || output.stderr.lines().last().unwrap_or_default().to_owned(),
                |last| last.message.clone(),
            );
        }
    }
    if let Some(github) = environment.github {
        let command: Vec<&str> = parsed.commands.iter().map(|command| command.name).collect();
        if let Some(warning) = github.summary(&command.join(" "), output.code) {
            report(&mut output.stderr, stdout, &warning, format, environment);
        }
        output.stderr.push_str(&github.notice());
    }
    output
}

async fn dispatch(
    runtime: &rt::Context,
    surface: &'static Surface,
    parsed: &Parsed,
    format: Format,
    environment: Environment,
    stdout: &mut impl Write,
    output: (&mut String, &mut Option<Program>),
) -> Result<(), Failed> {
    let text = respond(runtime, surface, parsed, format, environment, stdout, output).await?;
    emit(stdout, text.as_bytes());
    Ok(())
}

/// The text of a command. Commands with large results stream them into `stdout` and return no text.
/// Operations add their summary line to `stderr`. `sr run` gives its program to `program`.
async fn respond(
    runtime: &rt::Context,
    surface: &'static Surface,
    parsed: &Parsed,
    format: Format,
    environment: Environment,
    stdout: &mut impl Write,
    (stderr, program): (&mut String, &mut Option<Program>),
) -> Result<String, Failed> {
    let style = Style {
        color: environment.stdout_color,
    };
    if parsed.flag(surface::VERSION.long) {
        return Ok(match format {
            Format::Human => match crate::REVISION {
                Some(revision) => format!("{} {} ({revision})\n", crate::NAME, crate::VERSION),
                None => format!("{} {}\n", crate::NAME, crate::VERSION),
            },
            Format::Json => records::version(),
        });
    }
    let help = |commands: &[&Command]| match format {
        Format::Human => help::render(surface, commands, crate::VERSION, style, environment.width),
        Format::Json => records::help(surface, commands),
    };
    if parsed.flag(surface::HELP.long) {
        return Ok(help(&parsed.commands));
    }
    if parsed.commands.is_empty() {
        return Ok(match format {
            Format::Human => help::start(style, environment.width),
            Format::Json => records::help(surface, &[]),
        });
    }
    // After the help return, so `sr explain --help` shows help.
    if let Some(diagnostic) = args::missing_argument(parsed) {
        return Err(fail(diagnostic, EXIT_USAGE));
    }
    let command = parsed.commands.iter().map(|command| command.name).collect::<Vec<_>>();
    let named = parsed.command_path();
    let surface_only = matches!(
        command.as_slice(),
        ["help"] | ["explain"] | ["report"] | ["completions"]
    );
    if RUN_ONLY && !surface_only && command != ["ci", "verify"] && !(command == ["test"] && parsed.flag("run-bundle")) {
        let error = Diagnostic::error("SR0019", format!("this build of subrosa does not run `{named}`"))
            .note(
                "the run-only build for riscv64gc, powerpc64le, and s390x Linux runs only `sr test --run-bundle` and `sr ci verify`",
            )
            .help("bundle the tests with `sr test --bundle --target <triple>` on a host of a full release");
        return Err(fail(error, EXIT_USAGE));
    }
    boundary(runtime, &command, parsed).await?;
    if !surface_only && !matches!(command.as_slice(), ["self" | "skill", ..]) {
        runtime.admit(environment.live, &named).await.map_err(|error| {
            fail(
                Diagnostic::error("SR5023", format!("cannot start machine admission: {error}")),
                EXIT_FAILED,
            )
        })?;
    }
    if format == Format::Json && command != ["query", "config"] {
        query::overrides(parsed, stdout)?;
    }
    // `boxed!(handler, args...)` is `handler(runtime, args..., format, environment, (stdout, stderr))` in its own box.
    macro_rules! boxed {
        ($handler:path, $($arg:expr),+) => {
            rt::boxed(move || $handler(runtime, $($arg,)+ format, environment, (stdout, stderr)))
        };
    }
    let response: Pin<Box<dyn Future<Output = Result<(), Failed>> + '_>> = match command.as_slice() {
        ["self", "update"] => return release::update(runtime, parsed, format).await,
        ["self", "rollback"] => return release::rollback(format),
        ["skill", "install"] => return skill::install(parsed, format),
        ["help"] => return help_for(surface, parsed, &help),
        // `explain` and `completions` require their argument, so `missing_argument`
        // guarantees the `parsed.args[0]` reads below.
        ["explain"] => return explain(surface, &parsed.args[0], format, style, environment.width),
        ["report"] => {
            let code = parsed.args.first().map(|code| known(surface, code)).transpose()?;
            return Ok(report::run(code.map(|entry| entry.code), format, stderr));
        }
        // The parser accepted the shell from the surface table, and a test
        // checks that every shell there has a script.
        ["completions"] => {
            return complete::script(surface, &parsed.args[0])
                .map(|script| match format {
                    Format::Human => script,
                    Format::Json => records::completions(&parsed.args[0], &script),
                })
                .ok_or_else(|| {
                    let diagnostic = Diagnostic::error(
                        "SR9001",
                        format!("internal error: no completion script for `{}`", parsed.args[0]),
                    );
                    fail(diagnostic, EXIT_FAILED)
                });
        }
        ["query"] => boxed!(query::declared, parsed),
        ["query", "evidence"] => boxed!(evidence::run, parsed),
        ["query", "invariants"] => boxed!(evidence::invariants, parsed),
        ["query", "config"] => boxed!(query::config, parsed),
        ["query", "toolchain"] => boxed!(query::toolchain, parsed),
        ["query", "inventory"] => boxed!(query::inventory, parsed),
        ["query", "timings"] => boxed!(timings::run, parsed),
        ["build"] => boxed!(plan::plan, parsed, Mode::Build),
        ["doc" | "check"] => boxed!(plan::plan, parsed, Mode::Check),
        ["ci", "verify"] => return ci::verify(parsed, format, environment, stdout).map(|()| String::new()),
        ["audit"] => boxed!(ci::audit, parsed),
        ["ci"] => boxed!(ci::ci, (parsed, None)),
        ["fmt"] => match parsed.value("stdin") {
            Some(path) => boxed!(fmt::stdin, parsed, (path, parsed.flag("check"))),
            None => boxed!(fmt::fmt, (parsed, None), parsed.flag("check")),
        },
        ["test"] if ci::sharded(parsed) => boxed!(ci::ci, (parsed, Some("test"))),
        ["test"] => boxed!(ci::test, parsed),
        ["bench"] => boxed!(plan::test, (parsed, None), Class::Exclusive),
        ["fuzz"] => boxed!(plan::fuzz, parsed),
        ["install"] if parsed.args.is_empty() => boxed!(tools::prepare, parsed, false),
        ["tool", "install"] => boxed!(tools::prepare, parsed, true),
        ["install" | "uninstall"] | ["tool", "list" | "update" | "rollback"] => boxed!(tools::personal, parsed),
        ["tool", "run"] if parsed.flag("plan") => boxed!(tools::preview, parsed),
        ["run"] | ["tool", "run"] => rt::boxed(move || async move {
            *program = Some(plan::run(runtime, parsed, format, environment, (stdout, stderr)).await?);
            Ok(())
        }),
        #[cfg(feature = "toolchain")]
        ["lint"] => boxed!(lint::run, parsed),
        #[cfg(feature = "editor")]
        ["lsp"] | ["editor", "lsp"] => boxed!(lsp::serve, parsed),
        #[cfg(feature = "editor")]
        ["query", "syntax"] => boxed!(lsp::query, parsed),
        #[cfg(feature = "editor")]
        ["query", "code"] => boxed!(lsp::code, parsed),
        ["editor", "project"] => boxed!(editor::project, parsed),
        ["editor", "check"] => boxed!(editor::check, parsed),
        ["why", "feature"] => boxed!(plan::why, parsed),
        ["why", "rebuild"] => boxed!(timings::rebuild, parsed),
        ["why", "reuse"] => boxed!(timings::reuse, parsed),
        ["why", "package"] => boxed!(lock::why, parsed),
        ["why", "lock"] => boxed!(lock::draft, parsed),
        ["lock"] => boxed!(lock::run, parsed, false),
        ["update"] => boxed!(lock::run, parsed, true),
        ["add"] => boxed!(edit::add, parsed),
        ["remove"] => boxed!(edit::remove, parsed),
        [name @ ("new" | "init")] => boxed!(edit::new, parsed, name),
        ["preinstantiate"] => boxed!(edit::preinstantiate, parsed),
        ["fix"] => boxed!(plan::contexts, (parsed, None), plan::Set::Fix),
        ["vendor"] => boxed!(lock::vendor, parsed),
        ["export"] => boxed!(export::export, parsed),
        ["package"] => boxed!(package::package, parsed),
        ["publish"] => boxed!(publish::publish, parsed),
        ["yank"] => boxed!(publish::yank, parsed),
        ["clean"] => boxed!(store::clean, parsed),
        ["toolchain", action @ ("install" | "default" | "pin" | "update")] => boxed!(toolchain::change, parsed, action),
        ["toolchain", "run"] => rt::boxed(move || async move {
            *program = Some(toolchain::run(runtime, parsed, format, environment, (stdout, stderr)).await?);
            Ok(())
        }),
        ["toolchain", action @ ("keep" | "remove")] => boxed!(toolchain::cleanup, parsed, action),
        ["toolchain", "list"] => boxed!(toolchain::list, parsed),
        ["store", "gc"] => boxed!(store::gc, parsed),
        ["store", "stats"] => boxed!(store::stats, parsed),
        ["store", "publish"] => boxed!(store::publish, parsed),
        ["store", "verify"] => boxed!(store::verify, parsed),
        ["fetch"] => boxed!(lock::fetch, parsed),
        ["import"] => boxed!(import::run, parsed),
        ["debug", "hash"] => return hash(runtime, &parsed.args[0], format).await,
        ["debug", "reference"] => {
            if let Some(out) = parsed.value("site") {
                return site(surface, &parsed.args[0], Path::new(out));
            }
            let page = match parsed.args[0].as_str() {
                "commands" => help::commands(surface),
                "codes" => help::codes(surface),
                "manifest-keys" => help::manifest_keys(surface),
                "configuration" => help::configuration(surface),
                _ => help::environment(surface),
            };
            return Ok(match format {
                Format::Human => page,
                Format::Json => records::reference(&parsed.args[0], &page),
            });
        }
        ["debug", "schema"] => {
            return Ok(match format {
                Format::Human => crate::project::schema() + "\n",
                Format::Json => records::schema(&crate::project::schema()),
            });
        }
        ["debug", "surface"] => return Ok(records::surface(surface)),
        // A command with subcommands but none given: show its help.
        _ => return Ok(help(&parsed.commands)),
    };
    response.await.map(|()| String::new())
}

/// The boundary of the trial (overview §3.3, "Trial"). In a Cargo checkout with no `subrosa.toml`, `check`, `build`,
/// `test`, `run`, `doc`, unsharded `ci`, and `query --view skeleton` run as a trial. The Rust tools also use the trial
/// selection. Only `toolchain pin` and `toolchain update` need native project files. `clean` removes the trial output.
/// `fmt` reads the Cargo files, and it lowers no trial. `init` and `import` give their own answer. Each command that needs
/// no project runs as outside a project. Each other command needs native manifests, so it stops with SR1010 before machine
/// admission and before any effect. `sr new` and each subcommand of `sr editor` find their project from a path, so their
/// handlers ask [`native`] at that path. A command that this table does not name stops with SR1010 until the owner of the
/// boundary gives it a class.
async fn boundary(runtime: &rt::Context, command: &[&str], parsed: &Parsed) -> Result<(), Failed> {
    match command {
        ["check" | "build" | "test" | "run" | "doc" | "clean" | "audit" | "fmt"]
        | [
            "init" | "import" | "new" | "help" | "explain" | "report" | "completions" | "yank" | "why" | "editor"
            | "cargo" | "tool" | "toolchain",
        ]
        | ["self" | "skill" | "store" | "debug", ..]
        | ["toolchain", "list" | "install" | "default" | "run" | "keep" | "remove"]
        | ["query", "config" | "timings"]
        | ["why", "rebuild" | "reuse"]
        | ["ci", "verify"]
        | ["editor", _] => Ok(()),
        #[cfg(feature = "toolchain")]
        ["lint"] => Ok(()),
        #[cfg(feature = "editor")]
        ["lsp"] | ["query", "syntax" | "code"] => Ok(()),
        ["toolchain", "update"] if parsed.flag("user") => Ok(()),
        ["install"] if !parsed.args.is_empty() => Ok(()),
        ["uninstall"] | ["tool", "list" | "update" | "rollback"] => Ok(()),
        ["ci"] if !ci::sharded(parsed) => Ok(()),
        ["query"] if parsed.value("view") == Some("skeleton") => Ok(()),
        _ => native(runtime, Path::new(".")).await,
    }
}

/// SR1010 when the project of the directory `start` is a Cargo checkout with no `subrosa.toml`: a trial. A new engine
/// finds the root, so the check reads no state and no store, and it lowers no trial. Each error of the discovery stays
/// for the command to give.
async fn native(runtime: &rt::Context, start: &Path) -> Result<(), Failed> {
    let mut engine = Engine::new(runtime, Variables::of_process());
    match crate::project::find(runtime, &mut engine, start).await {
        Ok(root) if root.trial.is_some() => Err((vec![crate::project::cargo_project(&root.dir)], EXIT_FAILED)),
        _ => Ok(()),
    }
}

/// What a failed command reports: its diagnostics and exit code.
type Failed = (Vec<Diagnostic>, u8);

fn fail(diagnostic: Diagnostic, code: u8) -> Failed {
    (vec![diagnostic], code)
}

/// `sr debug hash <file>`: the file's content digest.
async fn hash(runtime: &rt::Context, path: &str, format: Format) -> Result<String, Failed> {
    let digest = runtime
        .digest(PathBuf::from(path), None, None)
        .await
        .map_err(|error| (unreadable(Path::new(path), &error), EXIT_FAILED))?;
    Ok(match format {
        Format::Human => format!("{digest}  {path}\n"),
        Format::Json => records::hash(path, digest),
    })
}

/// `sr debug reference --site <dir> <page>`: writes the pages of the website below `out`, which it makes when it is
/// not there. It removes no other file of `out`. SR0020 for a file that it cannot write.
fn site(surface: &Surface, page: &str, out: &Path) -> Result<String, Failed> {
    for (path, text) in help::site(surface, page) {
        let file = out.join(path);
        let written =
            (file.parent().map_or(Ok(()), std::fs::create_dir_all)).and_then(|()| std::fs::write(&file, text));
        if let Err(error) = written {
            let diagnostic = Diagnostic::error("SR0020", format!("cannot write `{}`: {error}", file.display()));
            return Err(fail(diagnostic, EXIT_FAILED));
        }
    }
    Ok(String::new())
}

/// `sr help [command...]`: help for the named command path.
fn help_for(
    surface: &'static Surface,
    parsed: &Parsed,
    help: &dyn Fn(&[&Command]) -> String,
) -> Result<String, Failed> {
    let mut commands: Vec<&'static Command> = Vec::new();
    for word in &parsed.args {
        let command =
            args::find_command(surface, &commands, word).map_err(|diagnostic| fail(diagnostic, EXIT_USAGE))?;
        commands.push(command);
    }
    Ok(help(&commands))
}

/// The entry of the diagnostic code `code`, or SR0007.
fn known(surface: &Surface, code: &str) -> Result<&'static surface::Code, Failed> {
    surface.code(code).ok_or_else(|| {
        let diagnostic = Diagnostic::error("SR0007", format!("`{code}` is not a subrosa diagnostic code"))
            .help("codes look like `SR0002` and appear in brackets after `error`");
        fail(diagnostic, EXIT_USAGE)
    })
}

fn explain(surface: &Surface, code: &str, format: Format, style: Style, width: usize) -> Result<String, Failed> {
    let entry = known(surface, code)?;
    Ok(match format {
        Format::Human => {
            let mut out = String::new();
            style.push(&mut out, term::Paint::Bold, &entry.title());
            out.push_str("\n\n");
            out.push_str(&term::wrap(entry.explanation, width, ""));
            out.push('\n');
            out
        }
        Format::Json => records::code(entry),
    })
}

/// Human diagnostics go to stderr after the results. In GitHub Actions, each one is its workflow command, whose message
/// the log shows. JSON diagnostics are records in stdout, in order.
fn report(
    stderr: &mut String,
    stdout: &mut impl Write,
    diagnostic: &Diagnostic,
    format: Format,
    environment: Environment,
) {
    match format {
        Format::Human => {
            let text = match environment.github {
                Some(github) => github.diagnostic(diagnostic),
                None => render::human(
                    diagnostic,
                    Style {
                        color: environment.stderr_color,
                    },
                ),
            };
            stderr.push_str(&text);
            spill(stdout, stderr);
        }
        Format::Json => emit_line(stdout, format_args!("{}", render::json(diagnostic))),
    }
}

/// Reports each diagnostic of `diagnostics`, in order.
fn reports(
    diagnostics: &[Diagnostic],
    format: Format,
    environment: Environment,
    (stdout, stderr): (&mut impl Write, &mut String),
) {
    for diagnostic in diagnostics {
        report(stderr, stdout, diagnostic, format, environment);
    }
}

/// The text of a diagnostic of rustc for stderr, as rustc rendered it. In GitHub Actions, an error or a warning is its
/// workflow command, whose message the log shows. A relative file of rustc is below `root`.
fn reported(given: &crate::exec::Given, root: Option<&Path>, environment: Environment) -> String {
    let text = render::reported(given, environment.stderr_color);
    match environment.github {
        Some(github) => github.given(given, root, &text),
        None => text,
    }
}

/// The value of `opt` (by its long name) before full parsing, so usage errors
/// also show in the requested format and color. It stops at `--`. It skips a
/// word that is not UTF-8, so the error for that word obeys a later `--format
/// json`.
fn early_value<'a>(args: &'a [OsString], opt: &Opt) -> Option<&'a str> {
    let name = format!("--{}", opt.long);
    let mut words = args
        .iter()
        .map(|arg| arg.to_str())
        .take_while(|word| *word != Some("--"));
    while let Some(word) = words.next() {
        let Some(word) = word else { continue };
        if word == name {
            return words.next().flatten();
        }
        if let Some(value) = word.strip_prefix(name.as_str()).and_then(|rest| rest.strip_prefix('=')) {
            return Some(value);
        }
    }
    None
}

#[cfg(test)]
mod tests;
