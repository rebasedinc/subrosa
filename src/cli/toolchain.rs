//! Rust installations and the compiler that the workspace selects.

use super::{
    Environment, Failed, Format,
    args::Parsed,
    query::{Operation, inputs},
    records,
};
use crate::{diagnostic::bytes, format::toml::Datetime, ops::toolchain, sys::rt, toolchain::Selection};
use std::io::Write;

pub(super) async fn list(
    runtime: &rt::Context,
    parsed: &Parsed,
    format: Format,
    environment: Environment,
    (stdout, stderr): (&mut impl Write, &mut String),
) -> Result<(), Failed> {
    let inputs = inputs(parsed)?;
    let op = Operation::start("Inspecting Rust installations", format, environment, &inputs.counts);
    let answer = toolchain::list(runtime, &inputs.request()).await;
    let (items, _) = op.answer(answer, (stdout, stderr))?;
    if items.is_empty() && format == Format::Human {
        super::emit(stdout, b"No Rust installations found.\n");
    }
    for item in items {
        let origin = if item.manifest.is_some() { "managed" } else { "borrowed" };
        let last = item
            .last_use
            .map(|time| Datetime::utc(time.div_euclid(1_000_000_000)).to_string());
        match format {
            Format::Json => {
                super::emit(stdout, records::installation(&item, origin, last.as_deref()).as_bytes());
            }
            Format::Human => {
                super::emit_line(
                    stdout,
                    format_args!("{}  {}  {origin}  {}", item.channel, item.release, item.path.display()),
                );
                if item.manifest.is_some() {
                    super::emit_line(
                        stdout,
                        format_args!("  id         {}", item.path.file_name().unwrap_or_default().display()),
                    );
                }
                if item.retained {
                    super::emit(stdout, b"  kept for offline use\n");
                }
                if let Some(reason) = item.selected {
                    super::emit_line(stdout, format_args!("  selected   {reason}"));
                }
                super::emit_line(stdout, format_args!("  host       {}", item.host));
                super::emit_line(stdout, format_args!("  targets    {}", item.targets.join(" ")));
                super::emit_line(stdout, format_args!("  components {}", item.components.join(" ")));
                super::emit_line(
                    stdout,
                    format_args!(
                        "  last use   {} · {} reclaimable",
                        last.as_deref().unwrap_or("unknown"),
                        bytes(item.reclaimable)
                    ),
                );
                for root in item.workspaces {
                    super::emit_line(stdout, format_args!("  workspace  {}", root.display()));
                }
            }
        }
    }
    Ok(())
}

pub(super) async fn change(
    runtime: &rt::Context,
    parsed: &Parsed,
    name: &str,
    format: Format,
    environment: Environment,
    (stdout, stderr): (&mut impl Write, &mut String),
) -> Result<(), Failed> {
    let inputs = inputs(parsed)?;
    let action = match name {
        "default" => toolchain::Action::User(Some(&parsed.args[0])),
        "update" if parsed.flag("user") => toolchain::Action::User(None),
        "update" => toolchain::Action::Update,
        "pin" => toolchain::Action::Pin(&parsed.args[0]),
        _ => toolchain::Action::Install(parsed.args.first().map(String::as_str)),
    };
    let plan = parsed.flag("plan");
    let extra = extras(parsed);
    let op = Operation::start("Selecting Rust", format, environment, &inputs.counts);
    let answer = toolchain::change(runtime, &inputs.request(), action, extra, plan).await;
    let (item, _) = op.answer(answer, (stdout, stderr))?;
    match format {
        Format::Json => super::emit(stdout, records::rust_change(&item, plan).as_bytes()),
        Format::Human => {
            let verb = if plan { "Plan" } else { "Ready" };
            let previous = item
                .previous
                .map_or_else(String::new, |pin| format!("{} → ", pin.dated()));
            super::emit_line(
                stdout,
                format_args!(
                    "{verb}  {}  {previous}{}  {}",
                    item.pin.channel,
                    item.pin.dated(),
                    item.path.display()
                ),
            );
        }
    }
    Ok(())
}

pub(super) async fn run(
    runtime: &rt::Context,
    parsed: &Parsed,
    format: Format,
    environment: Environment,
    (stdout, stderr): (&mut impl Write, &mut String),
) -> Result<super::Program, Failed> {
    let inputs = inputs(parsed)?;
    let op = Operation::start("Selecting Rust", format, environment, &inputs.counts);
    let answer = toolchain::run(runtime, &inputs.request(), &parsed.args[0]).await;
    let ((mut command, guard), _) = op.answer(answer, (stdout, stderr))?;
    if parsed.flag("offline") {
        command.env("CARGO_NET_OFFLINE", "true");
    }
    command.args(&parsed.rest);
    Ok(super::Program { command, guard })
}

fn extras(parsed: &Parsed) -> Selection {
    Selection {
        std: parsed.values("target").map(str::to_owned).collect(),
        components: parsed.values("component").map(str::to_owned).collect(),
        ..Selection::default()
    }
}

pub(super) async fn cleanup(
    runtime: &rt::Context,
    parsed: &Parsed,
    name: &str,
    format: Format,
    environment: Environment,
    (stdout, stderr): (&mut impl Write, &mut String),
) -> Result<(), Failed> {
    let inputs = inputs(parsed)?;
    let plan = parsed.flag("plan");
    let extra = extras(parsed);
    let action = if name == "keep" {
        toolchain::Cleanup::Keep(&parsed.args[0], !parsed.flag("release"))
    } else {
        let id = parsed.args.first().map(String::as_str);
        if parsed.flag("unused") == id.is_some()
            || (id.is_none() && (!extra.std.is_empty() || !extra.components.is_empty()))
        {
            let error =
                crate::diagnostic::Diagnostic::error("SR0004", "give one installation ID or use `--unused` alone");
            return Err(super::fail(error, super::EXIT_USAGE));
        }
        toolchain::Cleanup::Remove(id, &extra)
    };
    let op = Operation::start("Checking Rust installations", format, environment, &inputs.counts);
    let answer = toolchain::cleanup(runtime, &inputs.request(), action, plan).await;
    let (result, _) = op.answer(answer, (stdout, stderr))?;
    match format {
        Format::Json => super::emit(stdout, records::rust_removal(&result, plan).as_bytes()),
        Format::Human => {
            for decision in result.items {
                let reason = decision.reason.unwrap_or("remove");
                super::emit_line(stdout, format_args!("{reason}  {}", decision.path.display()));
                for root in decision.workspaces {
                    super::emit_line(stdout, format_args!("  workspace  {}", root.display()));
                }
            }
            for component in result.components {
                super::emit_line(stdout, format_args!("  remove component  {component}"));
            }
            for target in result.targets {
                super::emit_line(stdout, format_args!("  remove target  {target}"));
            }
            if let Some(path) = result.replacement {
                super::emit_line(stdout, format_args!("keep  {}", path.display()));
            }
            if name == "remove" {
                let action = if plan { "reclaimable" } else { "reclaimed" };
                super::emit_line(
                    stdout,
                    format_args!(
                        "{} {action} · {} shared store items kept",
                        bytes(result.bytes),
                        result.shared
                    ),
                );
            }
        }
    }
    Ok(())
}
