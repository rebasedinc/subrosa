//! Session variables that a tool reads at startup. The tracer and the build share this list.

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

/// Whether the variable `name` belongs to the session of a person and not to a build ([`SESSION`]).
pub(crate) fn session(name: &str) -> bool {
    listed(SESSION, name) || system(name)
}

/// Whether this operating system supplies the variable.
pub(crate) fn system(name: &str) -> bool {
    listed(SYSTEM, name)
}

/// Whether `list` holds the variable `name`, as [`SESSION`] writes its names.
fn listed(list: &[&str], name: &str) -> bool {
    let equal = |name: &str, known: &str| name == known || (cfg!(windows) && name.eq_ignore_ascii_case(known));
    list.iter().any(|known| match known.strip_suffix('*') {
        Some(start) => name.get(..start.len()).is_some_and(|name| equal(name, start)),
        None => equal(name, known),
    })
}
