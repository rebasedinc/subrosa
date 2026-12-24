//! The plan of `sr ci`: one `ci-plan` record, one `assignment` record for each item, and one `obligation`
//! record for each obligation, as JSON Lines, with the digest of each item and of the plan, and their bounded reader.
//! The plan file is the one contract between the hosts of a partitioned CI, so its reader checks each digest. The
//! records of a shard name its plan and how the work of each of its items ended, and their bounded reader gives what
//! `sr ci verify` checks.

use std::borrow::Cow;

use super::json::{Event, Reader, Writer, object, record_type};
use crate::digest::{B3, Domain, Encoder};

/// The version of the plan file and of the shard record.
pub const VERSION: u64 = 2;
/// The most bytes of a plan file.
pub const BYTES: usize = 64 * 1024 * 1024;

/// The plan of `sr ci`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    /// The release of subrosa that wrote the plan. Each shard and `sr ci verify` run the same release.
    pub subrosa: String,
    /// The number of shards, at least 1.
    pub shards: u32,
    /// The commit of `HEAD`.
    pub head: String,
    /// The digest of each path where the worktree differs from `HEAD`, with the digest of its content.
    pub overlay: B3,
    /// The identity of the build toolchain.
    pub toolchain: B3,
    /// The obligations of `[policy] required`, in order.
    pub policy: Vec<String>,
    /// Each obligation of the policy, in the order of the table of obligations, and whether the plan holds
    /// it, `planned`, or subrosa cannot check it, `missing`.
    pub obligations: Vec<(String, bool)>,
    /// Each item, in plan order.
    pub items: Vec<Item>,
}

/// One item of a plan: one root of the request of one obligation, in its context, or the one item of `fmt` or `export`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    /// The shard of the item, from 1.
    pub shard: u32,
    /// The obligation.
    pub obligation: String,
    /// The recorded microseconds of its work.
    pub weight: u64,
    /// The context of a check, or of a run of tests, that takes one.
    pub context: Option<Context>,
    /// The root unit, or `None` for `fmt`.
    pub unit: Option<Unit>,
}

/// The context of an item: the fields of a `context` record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Context {
    /// The package of the context.
    pub package: String,
    /// Its label in the feature policy, such as `default` or `feature:<name>`.
    pub policy: String,
    /// The target of the command, when it names one.
    pub target: Option<String>,
    /// The `rust-version` of an MSRV context.
    pub msrv: Option<String>,
    /// Whether it runs the tests of the package. Else it checks each crate.
    pub tests: bool,
    /// Whether the package builds alone.
    pub isolated: bool,
    /// Whether its default features are on.
    pub default_features: bool,
    /// Whether each of its features is on.
    pub all_features: bool,
    /// Each feature that it enables.
    pub features: Vec<String>,
}

/// The root unit of an item: the fields of a `selection` record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unit {
    /// The unit ID.
    pub id: B3,
    /// The package name.
    pub package: String,
    /// The crate name.
    pub krate: String,
    /// What it builds.
    pub kind: String,
    /// Whether rustc builds it as a test harness.
    pub test: bool,
}

impl Item {
    /// The ID of the item: its obligation, its context, and its unit.
    #[must_use]
    pub fn id(&self) -> B3 {
        let mut e = Encoder::new(Domain::CiItem);
        e.str(&self.obligation);
        e.option(self.context.as_ref(), |e, context| {
            for text in [&context.package, &context.policy] {
                e.str(text);
            }
            for text in [&context.target, &context.msrv] {
                e.option(text.as_ref(), |e, text| e.str(text));
            }
            for flag in [
                context.tests,
                context.isolated,
                context.default_features,
                context.all_features,
            ] {
                e.bool(flag);
            }
            e.count(context.features.len());
            for feature in &context.features {
                e.str(feature);
            }
        });
        e.option(self.unit.as_ref(), |e, unit| {
            e.digest(&unit.id);
            for text in [&unit.package, &unit.krate, &unit.kind] {
                e.str(text);
            }
            e.bool(unit.test);
        });
        e.finish()
    }
}

impl Plan {
    /// The digest of the plan: its version, the release of subrosa, its inputs, the status of each obligation, and each item with its shard and
    /// weight, in order.
    #[must_use]
    pub fn digest(&self) -> B3 {
        let mut e = Encoder::new(Domain::CiPlan);
        e.u64(VERSION);
        e.str(&self.subrosa);
        e.u32(self.shards);
        e.str(&self.head);
        e.digest(&self.overlay);
        e.digest(&self.toolchain);
        e.count(self.policy.len());
        for name in &self.policy {
            e.str(name);
        }
        e.count(self.obligations.len());
        for (name, planned) in &self.obligations {
            e.str(name);
            e.bool(*planned);
        }
        e.count(self.items.len());
        for item in &self.items {
            e.digest(&item.id());
            e.u32(item.shard);
            e.u64(item.weight);
        }
        e.finish()
    }

    /// The `ci-plan` record, the `assignment` record of each item, then the `obligation` record of each obligation, each
    /// on its line.
    #[must_use]
    pub fn lines(&self) -> String {
        let mut w = Writer::new();
        w.object_start();
        w.key("type");
        w.string("ci-plan");
        w.key("version");
        w.u64(VERSION);
        w.key("subrosa");
        w.string(&self.subrosa);
        w.key("digest");
        w.b3(&self.digest());
        w.key("shards");
        w.u64(u64::from(self.shards));
        w.key("source");
        w.object_start();
        w.key("head");
        w.string(&self.head);
        w.key("overlay");
        w.b3(&self.overlay);
        w.object_end();
        w.key("toolchain");
        w.b3(&self.toolchain);
        w.key("policy");
        w.strings(&self.policy);
        w.object_end();
        let mut lines = w.finish() + "\n";
        for item in &self.items {
            lines.push_str(&item.line());
        }
        for (name, planned) in &self.obligations {
            lines.push_str(&obligation(name, if *planned { "planned" } else { "missing" }));
        }
        lines
    }
}

impl Item {
    /// The `assignment` record of the item, with its line end.
    fn line(&self) -> String {
        let mut w = Writer::new();
        w.object_start();
        w.key("type");
        w.string("assignment");
        w.key("item");
        w.b3(&self.id());
        w.key("shard");
        w.u64(u64::from(self.shard));
        w.key("obligation");
        w.string(&self.obligation);
        w.key("weight");
        w.u64(self.weight);
        w.key("context");
        match &self.context {
            None => w.null(),
            Some(context) => {
                w.object_start();
                for (key, text) in [("package", &context.package), ("policy", &context.policy)] {
                    w.key(key);
                    w.string(text);
                }
                w.key("mode");
                w.string(if context.tests { "test" } else { "check" });
                for (key, text) in [("target", &context.target), ("msrv", &context.msrv)] {
                    w.key(key);
                    match text {
                        Some(text) => w.string(text),
                        None => w.null(),
                    }
                }
                for (key, flag) in [
                    ("isolated", context.isolated),
                    ("default-features", context.default_features),
                    ("all-features", context.all_features),
                ] {
                    w.key(key);
                    w.bool(flag);
                }
                w.key("features");
                w.strings(&context.features);
                w.object_end();
            }
        }
        w.key("unit");
        match &self.unit {
            None => w.null(),
            Some(unit) => {
                w.object_start();
                w.key("unit");
                w.b3(&unit.id);
                for (key, text) in [("package", &unit.package), ("crate", &unit.krate), ("kind", &unit.kind)] {
                    w.key(key);
                    w.string(text);
                }
                w.key("test");
                w.bool(unit.test);
                w.object_end();
            }
        }
        w.object_end();
        w.finish() + "\n"
    }
}

/// The `shard` record that starts the shard record of shard `shard` of `plan`, with its line end. It names the inputs
/// of the plan, which the shard checked, and the target triple of the host that runs the shard of a bundle, `host`.
#[must_use]
pub fn shard(plan: &Plan, shard: u32, host: Option<&str>) -> String {
    let mut w = Writer::new();
    w.object_start();
    w.key("type");
    w.string("shard");
    w.key("version");
    w.u64(VERSION);
    w.key("plan");
    w.b3(&plan.digest());
    w.key("shard");
    w.u64(u64::from(shard));
    w.key("shards");
    w.u64(u64::from(plan.shards));
    w.key("source");
    w.object_start();
    w.key("head");
    w.string(&plan.head);
    w.key("overlay");
    w.b3(&plan.overlay);
    w.object_end();
    w.key("toolchain");
    w.b3(&plan.toolchain);
    if let Some(host) = host {
        w.key("host");
        w.string(host);
    }
    w.object_end();
    w.finish() + "\n"
}

/// The `item-end` record of the item `item`: how its work ended, `ran`, `reused`, `failed`, or `cancelled`, the
/// recorded microseconds of its work `weight`, as a plan weighs it, and the result key of each of its actions. With its
/// line end.
#[must_use]
pub fn item_end(item: &Item, (status, weight): (&str, u64), results: &[B3]) -> String {
    let mut w = Writer::new();
    w.object_start();
    w.key("type");
    w.string("item-end");
    w.key("item");
    w.b3(&item.id());
    w.key("status");
    w.string(status);
    w.key("weight");
    w.u64(weight);
    w.key("results");
    digests(&mut w, results);
    w.object_end();
    w.finish() + "\n"
}

/// The `obligation` record of the obligation `name` of `sr ci`, with its line end: whether it `passed`,
/// `failed`, or is `missing`, or in a plan, whether it is `planned` or `missing`.
#[must_use]
pub fn obligation(name: &str, status: &str) -> String {
    let mut w = Writer::new();
    w.object_start();
    w.key("type");
    w.string("obligation");
    w.key("name");
    w.string(name);
    w.key("status");
    w.string(status);
    w.object_end();
    w.finish() + "\n"
}

/// Writes `digests` as an array of strings.
pub(super) fn digests(w: &mut Writer, digests: &[B3]) {
    w.array_start();
    for digest in digests {
        w.b3(digest);
    }
    w.array_end();
}

/// Each digest of `texts`, or `None` when one is no digest.
pub(super) fn read_digests(texts: &[Cow<'_, str>]) -> Option<Vec<B3>> {
    texts.iter().map(|text| text.parse().ok()).collect()
}

/// The `shard-end` record that ends a shard record of `items` items, with its line end. A shard record with no such
/// record did not end, so it covers nothing.
#[must_use]
pub fn end(items: usize) -> String {
    let mut w = Writer::new();
    w.object_start();
    w.key("type");
    w.string("shard-end");
    w.key("items");
    w.u64(u64::try_from(items).unwrap_or(u64::MAX));
    w.object_end();
    w.finish() + "\n"
}

/// The plan of the JSON Lines `bytes`: its `ci-plan` record, each `assignment` record, and each `obligation` record. It
/// skips the records of each other type, as a resolve writes before the plan. `Err` names why the plan is not intact:
/// no plan, another version, a record of another shape, an item whose ID or shard does not match, or a digest that does
/// not match the records.
pub fn read(bytes: &[u8]) -> Result<Plan, String> {
    if bytes.len() > BYTES {
        return Err(format!("it holds more than {BYTES} bytes"));
    }
    let (mut plan, mut digest) = (None, None);
    let (mut items, mut obligations) = (Vec::new(), Vec::new());
    for (at, line) in bytes.split(|&byte| byte == b'\n').enumerate() {
        let shape = || format!("line {} is no record of a plan", at + 1);
        let kind = record_type(line);
        match kind.as_deref() {
            Some("ci-plan") if plan.is_none() => {
                let (version, read, stated) = header(line).ok_or_else(shape)?;
                known(version)?;
                (plan, digest) = (Some(read), Some(stated));
            }
            Some("ci-plan") => return Err(format!("line {} is a second plan", at + 1)),
            Some("assignment") => items.push(assignment(line).ok_or_else(shape)?),
            Some("obligation") => obligations.push(stated(line).ok_or_else(shape)?),
            _ => {}
        }
    }
    let (Some(mut plan), Some(digest)) = (plan, digest) else {
        return Err("it holds no `ci-plan` record".to_owned());
    };
    plan.obligations = obligations;
    for (at, (item, stated)) in items.into_iter().enumerate() {
        if item.id() != stated {
            return Err(format!("the ID of item {} does not match its fields", at + 1));
        }
        if item.shard == 0 || item.shard > plan.shards {
            return Err(format!("item {} names shard {} of {}", at + 1, item.shard, plan.shards));
        }
        plan.items.push(item);
    }
    match plan.digest() == digest {
        true => Ok(plan),
        false => Err("its digest does not match its records".to_owned()),
    }
}

/// How the work of one item of a shard record ended: its `item-end` record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ItemEnd {
    /// The ID of the item.
    pub item: B3,
    /// How its work ended: `ran`, `reused`, `failed`, or `cancelled`.
    pub status: String,
    /// The recorded microseconds of its work, as a plan weighs it.
    pub weight: u64,
    /// The result key of each action of its work.
    pub results: Vec<B3>,
}

/// What a shard record says: the plan and the inputs that the shard checked, how the work of
/// each of its items ended, and whether the record ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    /// The digest of the plan.
    pub plan: B3,
    /// The shard, from 1.
    pub shard: u32,
    /// The shards of the plan.
    pub shards: u32,
    /// The commit of `HEAD` that the shard checked.
    pub head: String,
    /// The overlay of the worktree that the shard checked.
    pub overlay: B3,
    /// The build toolchain that the shard checked.
    pub toolchain: B3,
    /// The target triple of the host that ran the shard of a bundle.
    pub host: Option<String>,
    /// Each `item-end` record, in order.
    pub ends: Vec<ItemEnd>,
    /// The item count of the `shard-end` record, or `None` when the record did not end.
    pub items: Option<u64>,
    /// The crate of each action that an `actions` record announces, and that no `end` event ends, or that two end.
    pub incomplete: Vec<String>,
}

/// The shard record of the JSON Lines `bytes`, through each line that ends: a kill can cut the last line. It skips the
/// records of each other type, as the builds and the diagnostics of its commands. The builds of a shard run one after
/// another, so each event names an action of the last `actions` record before it. `Err` names why the record is not
/// intact: more than [`BYTES`] bytes, another version, no `shard` record or two, two `shard-end` records, a record of a
/// shard of another shape, or an event of an action that no `actions` record announces.
pub fn record(bytes: &[u8]) -> Result<Record, String> {
    if bytes.len() > BYTES {
        return Err(format!("it holds more than {BYTES} bytes"));
    }
    let (mut record, mut ends, mut items) = (None, Vec::new(), None);
    // For each action of each build: its crate, and the count of its ends.
    let mut builds: Vec<Vec<(String, u32)>> = Vec::new();
    for (at, line) in bytes.split_inclusive(|&byte| byte == b'\n').enumerate() {
        let Some(line) = line.strip_suffix(b"\n") else {
            break;
        };
        let shape = || format!("line {} is no record of a shard", at + 1);
        match record_type(line).as_deref() {
            Some("shard") if record.is_none() => {
                let (version, started) = started(line).ok_or_else(shape)?;
                known(version)?;
                record = Some(started);
            }
            Some("shard") => return Err(format!("line {} is a second `shard` record", at + 1)),
            Some("item-end") => ends.push(item_ended(line).ok_or_else(shape)?),
            Some("shard-end") if items.is_none() => items = Some(ended(line).ok_or_else(shape)?),
            Some("shard-end") => return Err(format!("line {} is a second `shard-end` record", at + 1)),
            Some("actions") => {
                let crates = announced(line).ok_or_else(shape)?;
                builds.push(crates.into_iter().map(|krate| (krate, 0)).collect());
            }
            Some("event") => {
                let (action, end) = event(line).ok_or_else(shape)?;
                let slot = (builds.last_mut()).and_then(|actions| actions.get_mut(action as usize));
                let unknown = || format!("line {} names an action that no `actions` record announces", at + 1);
                slot.ok_or_else(unknown)?.1 += u32::from(end);
            }
            _ => {}
        }
    }
    let mut record = record.ok_or_else(|| "it holds no `shard` record".to_owned())?;
    (record.ends, record.items) = (ends, items);
    let incomplete = builds.into_iter().flatten().filter(|&(_, ends)| ends != 1);
    record.incomplete = incomplete.map(|(krate, _)| krate).collect();
    Ok(record)
}

#[cfg(test)]
mod tests;

/// `Err` for a record of a version other than [`VERSION`].
fn known(version: u64) -> Result<(), String> {
    match version {
        VERSION => Ok(()),
        _ => Err(format!(
            "it is of version {version}, and this subrosa reads version {VERSION}"
        )),
    }
}

/// The version of the `ci-plan` record on `line`, its plan with no item, and the digest that it states.
fn header(line: &[u8]) -> Option<(u64, Plan, B3)> {
    let mut reader = object(line)?;
    let (mut version, mut subrosa, mut digest, mut shards) = (None, None, None, None);
    let (mut source, mut toolchain, mut policy) = (None, None, None);
    while let Some(key) = reader.next_key()? {
        match &*key {
            "type" => drop(reader.next_string::<Cow<'_, str>>()?),
            "version" => version = Some(reader.next_u64()?),
            "subrosa" => subrosa = Some(reader.next_string()?),
            "digest" => digest = Some(reader.next_parsed()?),
            "shards" => shards = Some(u32::try_from(reader.next_u64()?).ok()?),
            "source" => source = Some(self::source(&mut reader)?),
            "toolchain" => toolchain = Some(reader.next_parsed()?),
            "policy" => policy = Some(reader.next_nullable_strings()??),
            _ => return None,
        }
    }
    if shards? == 0 || !matches!(reader.next_event(), Ok(None)) {
        return None;
    }
    let (head, overlay) = source?;
    let plan = Plan {
        subrosa: subrosa?,
        shards: shards?,
        head,
        overlay,
        toolchain: toolchain?,
        policy: policy?,
        obligations: Vec::new(),
        items: Vec::new(),
    };
    Some((version?, plan, digest?))
}

/// The item of the `assignment` record on `line`, and the ID that it states.
fn assignment(line: &[u8]) -> Option<(Item, B3)> {
    let mut reader = object(line)?;
    let (mut id, mut shard, mut obligation, mut weight) = (None, None, None, None);
    let (mut context, mut unit) = (None, None);
    while let Some(key) = reader.next_key()? {
        match &*key {
            "type" => drop(reader.next_string::<Cow<'_, str>>()?),
            "item" => id = Some(reader.next_parsed()?),
            "shard" => shard = Some(u32::try_from(reader.next_u64()?).ok()?),
            "obligation" => obligation = Some(reader.next_string()?),
            "weight" => weight = Some(reader.next_u64()?),
            "context" => context = Some(nullable(&mut reader, read_context)?),
            "unit" => unit = Some(nullable(&mut reader, read_unit)?),
            _ => return None,
        }
    }
    matches!(reader.next_event(), Ok(None)).then_some(())?;
    let item = Item {
        shard: shard?,
        obligation: obligation?,
        weight: weight?,
        context: context?,
        unit: unit?,
    };
    Some((item, id?))
}

/// The name of the obligation of the `obligation` record on `line` of a plan, and whether it is `planned`.
fn stated(line: &[u8]) -> Option<(String, bool)> {
    let mut reader = object(line)?;
    let (mut name, mut planned) = (None, None);
    while let Some(key) = reader.next_key()? {
        match &*key {
            "type" => drop(reader.next_string::<Cow<'_, str>>()?),
            "name" => name = Some(reader.next_string()?),
            "status" => {
                planned = match &*reader.next_string::<Cow<'_, str>>()? {
                    "planned" => Some(true),
                    "missing" => Some(false),
                    _ => return None,
                }
            }
            _ => return None,
        }
    }
    matches!(reader.next_event(), Ok(None)).then_some((name?, planned?))
}

/// The commit of `HEAD` and the overlay of the `source` object of a record.
fn source(reader: &mut Reader<'_>) -> Option<(String, B3)> {
    (reader.next_event().ok()? == Some(Event::ObjectStart)).then_some(())?;
    let (mut head, mut overlay) = (None, None);
    while let Some(key) = reader.next_key()? {
        match &*key {
            "head" => head = Some(reader.next_string()?),
            "overlay" => overlay = Some(reader.next_parsed()?),
            _ => return None,
        }
    }
    Some((head?, overlay?))
}

/// The version of the `shard` record on `line`, and its record with no item.
fn started(line: &[u8]) -> Option<(u64, Record)> {
    let mut reader = object(line)?;
    let (mut version, mut plan, mut shard, mut shards) = (None, None, None, None);
    let (mut source, mut toolchain, mut host) = (None, None, None);
    while let Some(key) = reader.next_key()? {
        match &*key {
            "type" => drop(reader.next_string::<Cow<'_, str>>()?),
            "version" => version = Some(reader.next_u64()?),
            "plan" => plan = Some(reader.next_parsed()?),
            "shard" => shard = Some(u32::try_from(reader.next_u64()?).ok()?),
            "shards" => shards = Some(u32::try_from(reader.next_u64()?).ok()?),
            "source" => source = Some(self::source(&mut reader)?),
            "toolchain" => toolchain = Some(reader.next_parsed()?),
            "host" => host = Some(reader.next_string()?),
            _ => return None,
        }
    }
    matches!(reader.next_event(), Ok(None)).then_some(())?;
    let (head, overlay) = source?;
    let record = Record {
        plan: plan?,
        shard: shard?,
        shards: shards?,
        head,
        overlay,
        toolchain: toolchain?,
        host,
        ends: Vec::new(),
        items: None,
        incomplete: Vec::new(),
    };
    Some((version?, record))
}

fn item_ended(line: &[u8]) -> Option<ItemEnd> {
    let mut reader = object(line)?;
    let (mut item, mut status, mut weight, mut results) = (None, None, None, None);
    while let Some(key) = reader.next_key()? {
        match &*key {
            "type" => drop(reader.next_string::<Cow<'_, str>>()?),
            "item" => item = Some(reader.next_parsed()?),
            "status" => {
                let known = ["ran", "reused", "failed", "cancelled"];
                status = Some(reader.next_string::<String>()?).filter(|status| known.contains(&status.as_str()));
            }
            "weight" => weight = Some(reader.next_u64()?),
            "results" => {
                results = Some(read_digests(&reader.next_nullable_strings()??)?);
            }
            _ => return None,
        }
    }
    matches!(reader.next_event(), Ok(None)).then_some(())?;
    Some(ItemEnd {
        item: item?,
        status: status?,
        weight: weight?,
        results: results?,
    })
}

/// The item count of the `shard-end` record on `line`.
fn ended(line: &[u8]) -> Option<u64> {
    let mut reader = object(line)?;
    let mut items = None;
    while let Some(key) = reader.next_key()? {
        match &*key {
            "type" => drop(reader.next_string::<Cow<'_, str>>()?),
            "items" => items = Some(reader.next_u64()?),
            _ => return None,
        }
    }
    matches!(reader.next_event(), Ok(None)).then_some(items?)
}

/// The crate of each action of the `actions` record on `line`.
fn announced(line: &[u8]) -> Option<Vec<String>> {
    let mut reader = object(line)?;
    let mut crates = None;
    while let Some(key) = reader.next_key()? {
        match &*key {
            "crates" => crates = Some(reader.next_nullable_strings()??),
            _ => reader.skip_value().ok()?,
        }
    }
    crates
}

/// The action of the `event` record on `line`, and whether its event is an `end`.
fn event(line: &[u8]) -> Option<(u32, bool)> {
    let mut reader = object(line)?;
    let (mut end, mut action) = (None, None);
    while let Some(key) = reader.next_key()? {
        match &*key {
            "event" => end = Some(reader.next_string::<Cow<'_, str>>()? == "end"),
            "action" => action = Some(u32::try_from(reader.next_u64()?).ok()?),
            _ => reader.skip_value().ok()?,
        }
    }
    Some((action?, end?))
}

/// The context of an `assignment` record, after its `{`.
fn read_context(reader: &mut Reader<'_>) -> Option<Context> {
    let (mut package, mut policy, mut tests, mut target, mut msrv) = (None, None, None, None, None);
    let (mut isolated, mut default_features, mut all_features, mut features) = (None, None, None, None);
    while let Some(key) = reader.next_key()? {
        match &*key {
            "package" => package = Some(reader.next_string()?),
            "policy" => policy = Some(reader.next_string()?),
            "mode" => {
                tests = match &*reader.next_string::<Cow<'_, str>>()? {
                    "test" => Some(true),
                    "check" => Some(false),
                    _ => return None,
                }
            }
            "target" => target = Some(reader.next_nullable()?),
            "msrv" => msrv = Some(reader.next_nullable()?),
            "isolated" => isolated = Some(reader.next_bool()?),
            "default-features" => default_features = Some(reader.next_bool()?),
            "all-features" => all_features = Some(reader.next_bool()?),
            "features" => features = Some(reader.next_nullable_strings()??),
            _ => return None,
        }
    }
    Some(Context {
        package: package?,
        policy: policy?,
        tests: tests?,
        target: target?,
        msrv: msrv?,
        isolated: isolated?,
        default_features: default_features?,
        all_features: all_features?,
        features: features?,
    })
}

/// The unit of an `assignment` record, after its `{`.
fn read_unit(reader: &mut Reader<'_>) -> Option<Unit> {
    let (mut id, mut package, mut krate, mut kind, mut test) = (None, None, None, None, None);
    while let Some(key) = reader.next_key()? {
        match &*key {
            "unit" => id = Some(reader.next_parsed()?),
            "package" => package = Some(reader.next_string()?),
            "crate" => krate = Some(reader.next_string()?),
            "kind" => kind = Some(reader.next_string()?),
            "test" => test = Some(reader.next_bool()?),
            _ => return None,
        }
    }
    Some(Unit {
        id: id?,
        package: package?,
        krate: krate?,
        kind: kind?,
        test: test?,
    })
}

/// `None` for `null`, else the object that `read` reads after its `{`. The outer `None` is another value.
fn nullable<'a, T>(reader: &mut Reader<'a>, read: impl FnOnce(&mut Reader<'a>) -> Option<T>) -> Option<Option<T>> {
    match reader.next_event().ok()? {
        Some(Event::Null) => Some(None),
        Some(Event::ObjectStart) => read(reader).map(Some),
        _ => None,
    }
}
