//! Each accepted registry index record must retain its fields after serialization.
//! The target also reads each input as registry `config.json`, as a resolver candidate and as a file that Cargo keeps.

#![no_main]

use std::sync::LazyLock;

use subrosa::{
    format::{
        index::{Record, config, kept, read},
        json::Writer,
        toml::Date,
    },
    model::{Joining, Names},
    resolve::Candidate,
    sys::rt::{Budget, Runtime},
};

/// The graph class of the names of each input. The names of an input give back their charge when the input ends.
static GRAPH: LazyLock<Budget> = LazyLock::new(|| {
    Runtime::new()
        .expect("fuzz runtime")
        .run(async |runtime| runtime.graph().clone())
});

fn run(data: &[u8]) {
    let _ = config(data);
    if let Some((etag, cached)) = kept(data) {
        // Cargo stores the tag, then one version and one row per release. A NUL ends each field.
        let body = data.strip_prefix(b"\x03\x02\0\0\0etag: ").unwrap();
        let mut fields = body.split(|&byte| byte == 0);
        assert_eq!(fields.next(), Some(etag.as_bytes()));
        let mut rows = cached.rows().peekable();
        assert!(rows.peek().is_some());
        for row in rows {
            assert_eq!(fields.nth(1), Some(row));
        }
        assert!(fields.eq([b"".as_slice()]));
    }
    let _ = Candidate::read(&Joining::new(&Names::new(&GRAPH)), "crates-io", data);
    let Some(record) = read(data) else {
        return;
    };
    let written = write(&record);
    assert_eq!(
        read(written.as_bytes()).as_ref(),
        Some(&record),
        "{data:?} writes as {written}"
    );
}

/// `record` as one line of an index, with `features2` merged into `features`.
fn write(record: &Record) -> String {
    let mut writer = Writer::new();
    let string = |writer: &mut Writer, key: &str, text: Option<&str>| {
        if let Some(text) = text {
            writer.key(key);
            writer.string(text);
        }
    };
    writer.object_start();
    string(&mut writer, "name", Some(&record.name));
    string(&mut writer, "vers", Some(&record.vers.to_string()));
    writer.key("deps");
    writer.array_start();
    for dep in &record.deps {
        writer.object_start();
        string(&mut writer, "name", Some(&dep.name));
        string(&mut writer, "req", Some(&dep.req));
        writer.key("features");
        writer.array_start();
        dep.features.iter().for_each(|feature| writer.string(feature));
        writer.array_end();
        writer.key("optional");
        writer.bool(dep.optional);
        writer.key("default_features");
        writer.bool(dep.default_features);
        string(&mut writer, "target", dep.target.as_deref());
        string(&mut writer, "kind", dep.kind.as_deref());
        string(&mut writer, "registry", dep.registry.as_deref());
        string(&mut writer, "package", dep.package.as_deref());
        if let Some(kinds) = &dep.artifact {
            writer.key("artifact");
            writer.array_start();
            kinds.iter().for_each(|kind| writer.string(kind));
            writer.array_end();
        }
        string(&mut writer, "bindep_target", dep.bindep_target.as_deref());
        writer.key("lib");
        writer.bool(dep.lib);
        writer.object_end();
    }
    writer.array_end();
    writer.key("features");
    writer.object_start();
    for (name, entries) in &record.features {
        writer.key(name);
        writer.array_start();
        entries.iter().for_each(|entry| writer.string(entry));
        writer.array_end();
    }
    writer.object_end();
    string(&mut writer, "cksum", Some(&record.cksum));
    writer.key("yanked");
    writer.bool(record.yanked);
    string(&mut writer, "links", record.links.as_deref());
    string(
        &mut writer,
        "rust_version",
        record.rust_version.as_ref().map(ToString::to_string).as_deref(),
    );
    string(&mut writer, "pubtime", record.pubtime.map(time).as_deref());
    writer.key("v");
    writer.u64(record.v);
    writer.object_end();
    writer.finish()
}

/// The publish time of `seconds` since the Unix epoch, as `yyyy-mm-ddThh:mm:ssZ`.
fn time(seconds: i64) -> String {
    let (days, of_day) = (seconds.div_euclid(86_400), seconds.rem_euclid(86_400));
    let date = Date::from_unix_days(days);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        date.year,
        date.month,
        date.day,
        of_day / 3_600,
        of_day % 3_600 / 60,
        of_day % 60
    )
}

libfuzzer_sys::fuzz_target!(|data: &[u8]| run(data));
