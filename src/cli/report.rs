//! `sr report`: the facts of this `sr` and its host for a problem report, and the link that files it
//! (`docs/specs/reporting.md`). It reads no project, store, argument, or environment value, so the report holds no
//! private name. Nothing leaves the machine until the developer opens the link.

use std::io::Write as _;

use crate::{format::json::Writer, sys};

/// The most bytes of a text field of a report.
const TEXT: usize = 64;

/// The fields of a report, in order, each with its JSON value. `code` is a checked diagnostic code, and `panic` is the
/// source location of a panic of `sr`.
fn fields(code: Option<&str>, panic: Option<&str>) -> Vec<(&'static str, String)> {
    let number = |value: Option<u64>| value.map_or_else(|| "null".to_owned(), |value| value.to_string());
    let memory = sys::rt::installed().ok();
    let cpus = std::thread::available_parallelism()
        .ok()
        .and_then(|cpus| u64::try_from(cpus.get()).ok());
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    let glibc = sys::host::glibc();
    #[cfg(not(all(target_os = "linux", target_env = "gnu")))]
    let glibc: Option<String> = None;
    vec![
        ("type", string(Some("report"))),
        ("schema", number(Some(1))),
        ("version", string(Some(crate::VERSION))),
        ("revision", string(crate::REVISION)),
        ("target", string(crate::ops::release::HOST)),
        ("os", string(Some(std::env::consts::OS))),
        ("os_version", string(sys::host::os_version().as_deref())),
        ("cpus", number(cpus)),
        ("memory_mib", number(memory.map(|(total, _)| total >> 20))),
        (
            "memory_limit_mib",
            number(memory.and_then(|(_, limit)| limit).map(|limit| limit >> 20)),
        ),
        ("glibc", string(glibc.as_deref())),
        ("write_rule", sys::process::contains().to_string()),
        ("code", string(code)),
        ("panic", string(panic)),
    ]
}

/// The JSON string of `text`. `null` when there is no text, or when it is not printable ASCII of at most [`TEXT`]
/// bytes.
fn string(text: Option<&str>) -> String {
    let printable =
        |text: &&str| text.len() <= TEXT && text.bytes().all(|byte| byte == b' ' || byte.is_ascii_graphic());
    let mut writer = Writer::new();
    match text.filter(printable) {
        Some(text) => writer.string(text),
        None => writer.null(),
    }
    writer.finish()
}

/// The report as one JSON record on one line, for `--format json`.
fn record(fields: &[(&str, String)]) -> String {
    let members = fields.iter().map(|(key, value)| format!("\"{key}\":{value}"));
    format!("{{{}}}\n", members.collect::<Vec<_>>().join(","))
}

/// The report as a Markdown code block, one field on each line.
fn block(fields: &[(&str, String)]) -> String {
    let members = fields.iter().map(|(key, value)| format!("  \"{key}\": {value}"));
    format!("```json\n{{\n{}\n}}\n```\n", members.collect::<Vec<_>>().join(",\n"))
}

/// The link that opens the problem form of subrosa with `block` in its report field.
fn link(block: &str) -> String {
    let report = crate::format::percent_encoded(block, false);
    format!("{}/issues/new?template=problem.yml&report={report}", crate::REPOSITORY)
}

/// `sr report [code]`: the block on standard output and the link on standard error, or the JSON record alone.
pub(super) fn run(code: Option<&str>, format: super::Format, stderr: &mut String) -> String {
    let fields = fields(code, None);
    match format {
        super::Format::Json => record(&fields),
        super::Format::Human => {
            let block = block(&fields);
            stderr.push_str("Open this link to file the report. Add what you ran and what happened.\n");
            stderr.push_str(&link(&block));
            stderr.push('\n');
            block
        }
    }
}

/// Makes each panic of `sr` print the link of its report after the message of the standard hook. The report names the
/// source location of the panic and SR9001. The message of the panic stays on the machine.
pub fn report_panics() {
    let standard = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        standard(info);
        let location = info.location().map(ToString::to_string);
        let link = link(&block(&fields(Some("SR9001"), location.as_deref())));
        // A closed standard error leaves no place to tell the developer, and the panic goes on.
        drop(writeln!(
            std::io::stderr(),
            "This is a bug in subrosa. Open this link to report it:\n{link}"
        ));
    }));
}
