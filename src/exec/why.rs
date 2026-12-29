//! Rebuild reasons: the first changed input and the invocation as text.

use std::sync::Arc;

use super::action::{Exec, LibraryChange};
use crate::{
    digest::{B3, Domain, Encoder},
    engine::Cx,
    format::events::Why,
    model::Interner,
    plan::Units,
    store::{Look, Observed},
    toolchain::{Arg, Found, Lowering, Sink},
};

/// The planned invocation of a build script ends before its supplied environment.
const SCRIPT_ENV: &str = "build-script environment";

/// Keeps the planned arguments when comparing a recorded build script with a Git revision.
pub(crate) fn plan_lines(lines: &mut Vec<String>) {
    if let Some(end) = lines.iter().position(|line| line == SCRIPT_ENV) {
        lines.truncate(end);
    }
}

impl Exec<'_> {
    /// Why action `index` must run: the input that changed since the earlier result of its unit, or else of its place.
    /// `consumed` holds the digest of each output that it reads, with the action that wrote it.
    pub(super) async fn why(
        &self,
        cx: &mut Cx<'_>,
        index: usize,
        invocation: B3,
        checked: &[Observed],
        (lines, consumed): (&[String], &[(u32, B3)]),
    ) -> Why {
        let found = (self.before.get(&self.identity(index))).or_else(|| self.places.get(&self.place(index)));
        let Some(&(before, observed)) = found else {
            // The shared store can know the inputs of a compile before this checkout has a result.
            // A path read through env! makes that path part of the key in each checkout.
            if !self.lowering.unit(index).1
                && let Some(now) = checked.first().filter(|now| !now.env.is_empty())
                && let Some((name, _)) = self
                    .unkeyed_env(index)
                    .paths
                    .into_iter()
                    .find(|(path, _)| now.env.iter().any(|(name, value)| name == path && value.is_some()))
            {
                return Why::Variable(name);
            }
            return Why::New;
        };
        let (store, workspace) = (self.store.clone(), self.workspace.clone());
        let read = move |lines: bool| {
            let recorded = super::recorded(&store, (before, observed), &workspace);
            let lines = lines
                .then(|| store.invocation(&before).map(|(lines, _)| lines))
                .flatten();
            (lines, recorded)
        };
        if before == invocation {
            let (_, recorded) = cx.runtime().blocking(0, move || read(false)).await;
            let impure = || self.impure.get(&self.identity(index)).cloned().map(Why::Impure);
            return recorded
                .and_then(|recorded| {
                    let was = &recorded.observed;
                    let now = checked.iter().find(|now| {
                        (now.paths.iter().map(|(path, look, _)| (path, look)))
                            .eq(was.paths.iter().map(|(path, look, _)| (path, look)))
                            && (now.env.iter().map(|(name, _)| name)).eq(was.env.iter().map(|(name, _)| name))
                    })?;
                    let why = changed_input(was, now)?;
                    let Why::Variable(name) = &why else {
                        return Some(why);
                    };
                    let taken = self.taken(index).into_iter().find(|(known, _)| known == name);
                    Some(taken.map_or(why, |(_, producer)| self.output_of(producer)))
                })
                .or_else(impure)
                .unwrap_or(Why::Inputs);
        }
        let (was, recorded) = cx.runtime().blocking(0, move || read(true)).await;
        let Some(was) = was else {
            return Why::Inputs;
        };
        if let Some(why) = changed_line(&was, lines) {
            return why;
        }
        // The same text with another digest: an output that the action reads changed.
        let Some(recorded) = recorded else {
            return Why::Inputs;
        };
        let change = self.library_change(index, &recorded, consumed);
        if let Some(LibraryChange::Unused(_)) = change {
            // Reuse kept the last compile. Its unused outputs can differ even when this edit changed only a source.
            // The new invocation can have no checked sets yet. Compare the reads of that compile.
            let was = &recorded.observed;
            let Ok(now) = self.now(cx, index, &was.path_set()).await else {
                // A missing explanation must not stop the new compile.
                return Why::Inputs;
            };
            if let Some(why) = changed_input(was, &now) {
                return why;
            }
        }
        let changed = match change {
            Some(LibraryChange::Required(producer)) => Some(producer),
            _ => consumed
                .iter()
                .zip(&recorded.consumed)
                .find_map(|(&(producer, now), &was)| (now != was).then_some(producer)),
        };
        match changed {
            Some(producer) => self.output_of(producer as usize),
            None => Why::Inputs,
        }
    }

    /// The reason that an output of action `producer` changed.
    fn output_of(&self, producer: usize) -> Why {
        let unit = self.lowering.unit(producer).0;
        Why::Output(self.names.read().text(self.units.units[unit].krate).to_owned())
    }

    /// The planned invocation of action `index`, followed by the variables supplied to its build script.
    pub(super) fn text(&self, index: usize) -> Vec<String> {
        let mut text = lines(
            (self.lowering, self.units, &self.names.read()),
            index,
            self.doc_parts,
            &|run| self.found(run),
        );
        if self.lowering.unit(index).1 {
            text.push(SCRIPT_ENV.to_owned());
            text.extend(
                self.script_variables(index)
                    .map(|name| format!("${}={{supplied}}", name.to_string_lossy())),
            );
        }
        text
    }

    /// The place of action `index` across contexts: its package, crate, kind, and role, and whether it runs the build
    /// script. Features and flags change no place, so a rebuild finds the earlier result of the same crate.
    pub(super) fn place(&self, index: usize) -> u64 {
        let (unit, run) = self.lowering.unit(index);
        let u = &self.units.units[unit];
        let names = self.names.read();
        let mut e = Encoder::new(Domain::Fingerprint);
        e.str(names.text(u.dir));
        e.str(names.text(u.krate));
        e.u8(u.kind as u8);
        e.bool(u.harness);
        e.u8(u.role as u8);
        e.bool(run);
        let digest = e.finish();
        let mut place = [0; 8];
        place.copy_from_slice(&digest.as_bytes()[..8]);
        u64::from_le_bytes(place)
    }
}

/// The changed program search, or first changed path or variable. A search can also change a probed file's kind.
fn changed_input(was: &Observed, now: &Observed) -> Option<Why> {
    let path = (was.paths.iter().zip(&now.paths))
        .filter(|(was, now)| was.2 != now.2)
        .min_by_key(|((_, look, _), _)| *look != Look::Search);
    let variable = (was.env.iter().zip(&now.env)).find(|(was, now)| was.1 != now.1);
    match (path, variable) {
        // The name of a directory ends with `/`, also for a directory query, which names its search name after it. A
        // program that a run found on `PATH` moved with `PATH`. Text names a path that is not UTF-8 with one `\u{FFFD}`
        // for each unit that is no character.
        (Some(((path, look, _), _)), _) => Some(match (look, path.to_string_lossy().into_owned()) {
            (Look::Metadata(crate::format::trace::Call::Listing), path) => {
                Why::File(format!("{}/", path.rsplit_once('/').map_or(".", |(dir, _)| dir)))
            }
            (Look::Content | Look::Loader | Look::Kind | Look::Rights | Look::Metadata(_) | Look::Served, path) => {
                Why::File(path)
            }
            (Look::Tree | Look::Entries, path) => Why::File(format!("{path}/")),
            (Look::Search, _) => Why::Variable("PATH".to_owned()),
            (Look::Answer, path) => Why::Answer(path),
            (Look::Sdk, name) => Why::Answer(format!("xcrun --sdk {name}")),
        }),
        (None, Some((variable, _))) => Some(Why::Variable(super::shell::name(&variable.0).to_owned())),
        (None, None) => None,
    }
}

/// The changed input between invocations `was` and `now`, as text. Returns the first line unique to `now`, otherwise
/// the first unique to `was`. The metadata and the file name of a unit come from its ID, so a change of them names
/// nothing.
fn changed_line(was: &[String], now: &[String]) -> Option<Why> {
    let named = |line: &&String| {
        line.as_str() != SCRIPT_ENV && !line.starts_with("-C metadata=") && !line.starts_with("-C extra-filename=")
    };
    let added = now.iter().filter(named).find(|line| !was.contains(line));
    let line = added.or_else(|| was.iter().filter(named).find(|line| !now.contains(line)))?;
    let output = (line.strip_prefix("--extern ")).and_then(|line| line.split_once("={output}"));
    Some(if line.starts_with("toolchain ") {
        Why::Toolchain
    } else if let Some(feature) = line.strip_prefix("--cfg feature=") {
        Why::Feature(feature.trim_matches('"').to_owned())
    } else if let Some((name, _)) = line.strip_prefix('$').and_then(|var| var.split_once('=')) {
        Why::Variable(name.to_owned())
    } else if let Some((name, _)) = output {
        Why::Output(name.to_owned())
    } else {
        Why::Flag(line.clone())
    })
}

/// The invocation of action `index` of `lowering` as text, one line for each argument, with a symbol in braces. An
/// option and its value share a line: `-C opt-level=0`. The first line names the toolchain. `found` gives what the run of
/// a build script discovered. A rebuild compares two of them.
pub(crate) fn lines(
    (lowering, units, names): (&Lowering, &Units, &Interner),
    index: usize,
    doc_parts: bool,
    found: &dyn Fn(u32) -> Option<Arc<Found>>,
) -> Vec<String> {
    let mut text = Text {
        parts: Vec::new(),
        found,
    };
    lowering.lower(units, names, index, &mut text);
    super::doc::arguments(lowering, index, doc_parts, &mut text);
    let mut lines = vec![format!(
        "toolchain {}",
        lowering.compiler(&units.units[lowering.unit(index).0]).identity
    )];
    let mut parts = text.parts.into_iter().peekable();
    while let Some(part) = parts.next() {
        let option = part.starts_with('-') && !part.contains('=');
        match parts.next_if(|value| option && !value.starts_with(['-', '$'])) {
            Some(value) => lines.push(format!("{part} {value}")),
            None => lines.push(part),
        }
    }
    lines
}

/// A sink that writes an invocation as text: one line for each part, with each symbol in braces, and `$` before each
/// variable.
struct Text<'f> {
    parts: Vec<String>,
    found: &'f dyn Fn(u32) -> Option<Arc<Found>>,
}

impl Text<'_> {
    fn part(value: Arg<'_>) -> String {
        match value {
            Arg::Text(text) => text.to_owned(),
            Arg::At { before, at, after } => format!("{before}{{{}}}{after}", at.name()),
        }
    }
}

impl Sink for Text<'_> {
    fn program(&mut self, program: Arg<'_>) {
        self.parts.push(Self::part(program));
    }

    fn dir(&mut self, dir: Arg<'_>) {
        self.parts.push(Self::part(dir));
    }

    fn arg(&mut self, arg: Arg<'_>) {
        self.parts.push(Self::part(arg));
    }

    fn var(&mut self, name: &str, value: Arg<'_>) {
        self.parts.push(format!("${name}={}", Self::part(value)));
    }

    fn found(&self, run: u32) -> Option<Arc<Found>> {
        (self.found)(run)
    }
}
