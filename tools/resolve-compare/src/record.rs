//! A record of the reader of subrosa in the form in which `tests/fixtures/index/cargo.jsonl` writes what Cargo reads.
//! `tests/index_fixtures.rs` includes this file, so the fixtures and the campaign compare one form.

use std::borrow::Cow;

use subrosa::format::{
    index::{Dependency, Record},
    json::Writer,
};

fn nullable(writer: &mut Writer, text: Option<&str>) {
    match text {
        Some(text) => writer.string(text),
        None => writer.null(),
    }
}

fn strings(writer: &mut Writer, strings: &[Cow<'_, str>]) {
    writer.array_start();
    strings.iter().for_each(|text| writer.string(text));
    writer.array_end();
}

fn dependency(writer: &mut Writer, dep: &Dependency) {
    writer.object_start();
    writer.key("artifact");
    match &dep.artifact {
        Some(kinds) => strings(writer, kinds),
        None => writer.null(),
    }
    writer.key("bindep_target");
    nullable(writer, dep.bindep_target.as_deref());
    writer.key("default_features");
    writer.bool(dep.default_features);
    writer.key("features");
    strings(writer, &dep.features);
    writer.key("kind");
    nullable(writer, dep.kind.as_deref());
    writer.key("lib");
    writer.bool(dep.lib);
    writer.key("name");
    writer.string(&dep.name);
    writer.key("optional");
    writer.bool(dep.optional);
    writer.key("package");
    nullable(writer, dep.package.as_deref());
    writer.key("registry");
    nullable(writer, dep.registry.as_deref());
    writer.key("req");
    writer.string(&dep.req);
    writer.key("target");
    nullable(writer, dep.target.as_deref());
    writer.object_end();
}

/// A record in the form of the oracle: each field in the order of its name, as `serde_json` writes an object.
pub(crate) fn record(record: &Record) -> String {
    let mut writer = Writer::new();
    writer.object_start();
    writer.key("cksum");
    writer.string(&record.cksum);
    writer.key("deps");
    writer.array_start();
    record.deps.iter().for_each(|dep| dependency(&mut writer, dep));
    writer.array_end();
    writer.key("features");
    writer.array_start();
    for (name, entries) in &record.features {
        writer.array_start();
        writer.string(name);
        strings(&mut writer, entries);
        writer.array_end();
    }
    writer.array_end();
    writer.key("links");
    nullable(&mut writer, record.links.as_deref());
    writer.key("name");
    writer.string(&record.name);
    writer.key("pubtime");
    match record.pubtime {
        Some(seconds) => writer.i64(seconds),
        None => writer.null(),
    }
    writer.key("rust_version");
    nullable(
        &mut writer,
        record.rust_version.as_ref().map(ToString::to_string).as_deref(),
    );
    writer.key("v");
    writer.u64(record.v);
    writer.key("vers");
    writer.string(&record.vers.to_string());
    writer.key("yanked");
    writer.bool(record.yanked);
    writer.object_end();
    writer.finish()
}
