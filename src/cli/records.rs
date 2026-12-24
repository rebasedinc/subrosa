//! JSON records for `--format json`, the counterpart of `help.rs`: one
//! object per line, its first member the record's `type`.

use std::{borrow::Cow, path::Path};

use super::{
    args, help, render,
    surface::{Arg, Code, Command, Opt, Surface},
};
pub(super) use crate::format::json::line;
use crate::{
    diagnostic::Diagnostic,
    digest::{B3, Sha256},
    exec::{Case, CaseReport, Format, Given, Header, Merged, Placed, Tested, Verdict, Verified},
    format::{
        events::{self, Kind},
        json::{Event, Reader, Str, Writer},
        rustc::Span,
    },
    ops::{
        edit::{Candidate, Round},
        query::reuse,
    },
    sys::fs::slashed,
};

/// `sr --version`.
pub(super) fn version() -> String {
    record(|w| {
        w.key("type");
        w.string("version");
        w.key("version");
        w.string(crate::VERSION);
        w.key("revision");
        match crate::REVISION {
            Some(revision) => w.string(revision),
            None => w.null(),
        }
    })
}

/// The installed skill directory, registered instruction files, and installation status.
pub(super) fn skill(path: &str, instructions: &[&str], status: &str) -> String {
    record(|w| {
        w.key("type");
        w.string("skill");
        w.key("path");
        w.string(path);
        w.key("instructions");
        w.array_start();
        for name in instructions {
            w.string(name);
        }
        w.array_end();
        w.key("status");
        w.string(status);
    })
}

/// `sr self update`: the place of `sr`, the archive, its SHA-256, its version, and its revision, and the place of the
/// replaced version, or null when nothing changed.
pub(super) fn updated(updated: &crate::ops::release::Updated) -> String {
    record(|w| {
        w.key("type");
        w.string("updated");
        w.key("path");
        w.display(updated.path.display());
        w.key("source");
        w.string(&updated.source);
        w.key("sha256");
        w.display(updated.digest);
        w.key("version");
        w.string(&updated.version);
        w.key("revision");
        w.string(&updated.revision);
        w.key("previous");
        match &updated.previous {
            Some(previous) => w.display(previous.display()),
            None => w.null(),
        }
    })
}

/// `sr self rollback`: the place of the restored version and of the replaced one.
pub(super) fn rolled(installed: &crate::ops::release::Installed) -> String {
    record(|w| {
        w.key("type");
        w.string("rolled-back");
        w.key("path");
        w.display(installed.path.display());
        w.key("previous");
        w.display(installed.previous.display());
    })
}

/// `sr explain <code>`.
pub(super) fn code(code: &Code) -> String {
    record(|w| {
        w.key("type");
        w.string("code");
        code_record(w, code);
    })
}

/// `sr completions <shell>`: the script whole, as one string.
pub(super) fn completions(shell: &str, script: &str) -> String {
    record(|w| {
        w.key("type");
        w.string("completions");
        w.key("shell");
        w.string(shell);
        w.key("script");
        w.string(script);
    })
}

/// `sr fmt --stdin <path>`: standard input, formatted as a file of `path`.
pub(super) fn formatted(path: &str, text: &str) -> String {
    record(|w| {
        w.key("type");
        w.string("formatted");
        w.key("path");
        w.string(path);
        w.key("text");
        w.string(text);
    })
}

/// `sr debug hash <file>`.
pub(super) fn hash(path: &str, digest: B3) -> String {
    record(|w| {
        w.key("type");
        w.string("hash");
        w.key("path");
        w.string(path);
        w.key("digest");
        w.b3(&digest);
    })
}

/// `sr query inventory`: the document of `format` for the lock `file` as the member `document`.
pub(super) fn inventory(format: &str, file: &str, document: &str) -> String {
    record(|w| {
        w.key("type");
        w.string("inventory");
        w.key("format");
        w.string(format);
        w.key("file");
        w.string(file);
        w.key("document");
        w.raw(document);
    })
}

/// `sr debug reference`: the Markdown of the reference page `page`.
pub(super) fn reference(page: &str, markdown: &str) -> String {
    record(|w| {
        w.key("type");
        w.string("reference");
        w.key("page");
        w.string(page);
        w.key("markdown");
        w.string(markdown);
    })
}

/// The warning `waiting` of work that waits now for another holder: for machine admission (SR5029), for the lock of the
/// workspace (SR5048), or for `sr doc` (SR5065, SR5066). It has the fields of the human warning: what waits for what, who
/// holds it, and what to do. A wait is about the machine, not about the project, so it is no `diagnostic` record, and it
/// has no source and no severity. A `wait` record of `sr query timings` is another type: a wait that ended, with its time.
pub(super) fn waiting(waiting: &Diagnostic) -> String {
    record(|w| {
        w.key("type");
        w.string("waiting");
        w.key("code");
        w.string(waiting.code);
        w.key("message");
        w.string(&waiting.message);
        for (key, texts) in [("notes", &waiting.notes), ("help", &waiting.help)] {
            w.key(key);
            w.strings(texts);
        }
    })
}

/// `sr debug schema`: the JSON schema of `subrosa.toml` as the member `schema`.
pub(super) fn schema(schema: &str) -> String {
    record(|w| {
        w.key("type");
        w.string("schema");
        w.key("schema");
        w.raw(schema);
    })
}

/// `sr check --edits` and `sr test --edits`: each edit of the candidate with its base
/// and the SHA-256 of its new bytes, whether the candidate passed, whether the workspace holds the edit set, and the
/// microseconds of each stage that ran.
pub(super) fn candidate(candidate: &Candidate) -> String {
    record(|w| {
        w.key("type");
        w.string("candidate");
        edits(w, &candidate.edits);
        w.key("passed");
        w.bool(candidate.passed);
        w.key("accepted");
        w.bool(candidate.accepted);
        w.key("times");
        w.object_start();
        for (stage, time) in &candidate.times {
            w.key(stage);
            w.u64(crate::sys::rt::micros(*time));
        }
        w.object_end();
    })
}

/// The key `edits`: each edit with its path relative to the root, its SHA-256 base, and the SHA-256 of its new bytes.
fn edits(w: &mut Writer, edits: &[(String, Option<Sha256>, Option<Sha256>)]) {
    let digest = |w: &mut Writer, digest: Option<Sha256>| match digest {
        Some(digest) => w.display(digest),
        None => w.null(),
    };
    w.key("edits");
    w.array_start();
    for (path, base, new) in edits {
        w.object_start();
        w.key("path");
        w.string(path);
        w.key("base");
        digest(w, *base);
        w.key("digest");
        digest(w, *new);
        w.object_end();
    }
    w.array_end();
}

/// `sr fix`: the round `at`, counted from 1, with each edit as a candidate gives it, each fix with the code
/// of its finding, its file, and its change, and whether the workspace keeps the round.
pub(super) fn fix(at: usize, round: &Round) -> String {
    record(|w| {
        w.key("type");
        w.string("fix");
        w.key("round");
        w.u64(at as u64);
        edits(w, &round.edits);
        w.key("fixes");
        w.array_start();
        for (code, file, change) in &round.fixes {
            w.object_start();
            w.key("code");
            w.string(code);
            w.key("file");
            w.string(file);
            w.key("change");
            w.string(change);
            w.object_end();
        }
        w.array_end();
        w.key("kept");
        w.bool(round.kept);
    })
}

/// `sr build` and `sr check`: the summary of a build.
pub(super) fn build(profile: &str, ran: usize, reused: usize, failed: &[String]) -> String {
    record(|w| {
        w.key("type");
        w.string("build");
        w.key("profile");
        w.string(profile);
        w.key("compiled");
        w.u64(ran as u64);
        w.key("reused");
        w.u64(reused as u64);
        w.key("failed");
        w.strings(failed);
    })
}

/// A reused unit that `--verify-reuse` of a build ran again: its saved result, and what the second run shows.
pub(super) fn repeated(one: &Verified) -> String {
    record(|w| {
        w.key("type");
        w.string("verified");
        w.key("package");
        w.string(&one.named.package);
        w.key("crate");
        w.string(&one.named.krate);
        w.key("kind");
        w.string(one.named.kind.as_str());
        w.key("run");
        w.bool(one.run);
        w.key("result");
        w.string(&one.saved.to_string_lossy());
        w.key("outcome");
        match &one.verdict {
            Verdict::Matched => w.string("matched"),
            Verdict::Differed(differences) => {
                w.string("differed");
                w.key("differences");
                w.strings(differences);
                if let Some(again) = &one.again {
                    w.key("second");
                    w.string(&again.to_string_lossy());
                }
            }
            Verdict::Unverified(reason) => {
                w.string("unverified");
                w.key("reason");
                w.string(reason);
            }
        }
    })
}

/// The summary of `--verify-reuse` of a build: the units by outcome, the bytes that compared, and the microseconds of the
/// second runs.
pub(super) fn verification(counts: &[(&str, u64)]) -> String {
    record(|w| {
        w.key("type");
        w.string("verification");
        for (name, count) in counts {
            w.key(name);
            w.u64(*count);
        }
    })
}

/// Verified transfers for this build. A warm local build emits no transfer record.
pub(super) fn remote(usage: &crate::store::team::Measurement) -> String {
    record(|w| {
        w.key("type");
        w.string("remote-cache");
        w.key("hits");
        w.u64(usage.hits as u64);
        w.key("bytes");
        w.u64(usage.bytes);
        for (name, time) in [
            ("lookup_us", usage.lookup),
            ("transfer_us", usage.transfer),
            ("verify_us", usage.verify),
        ] {
            w.key(name);
            w.u64(crate::sys::rt::micros(time));
        }
    })
}

pub(super) fn text(kind: &str, field: &str, value: &str) -> String {
    record(|w| {
        w.key("type");
        w.string(kind);
        w.key(field);
        w.string(value);
    })
}

/// The number of signed records in a protected job's handoff.
pub(super) fn published(kind: &str, field: &str, count: usize) -> String {
    record(|w| {
        w.key("type");
        w.string(kind);
        w.key(field);
        w.u64(count as u64);
    })
}

/// A declared policy context: its package, its policy label, whether its tests run, and its planner request. The `msrv`
/// of an MSRV context is its `rust-version`.
pub(super) fn context(context: &crate::plan::Context) -> String {
    let request = &context.request;
    record(|w| {
        for (key, text) in [
            ("type", "context"),
            ("package", request.packages[0].as_str()),
            ("policy", &context.name),
            ("mode", if request.tests { "test" } else { "check" }),
        ] {
            w.key(key);
            w.string(text);
        }
        for (key, value) in [
            ("target", request.target.clone()),
            ("msrv", request.msrv.as_ref().map(ToString::to_string)),
        ] {
            w.key(key);
            match &value {
                Some(value) => w.string(value),
                None => w.null(),
            }
        }
        for (key, enabled) in [
            ("isolated", request.isolated),
            ("default-features", request.default_features),
            ("all-features", request.all_features),
        ] {
            w.key(key);
            w.bool(enabled);
        }
        w.key("features");
        w.strings(context.features());
    })
}

/// `sr ci verify`: the coverage of `plan` by its shard records. It counts the assignments
/// that verified and the assignments of the plan. It gives one row for each assignment, in plan order: its item, its
/// shard, its status (`verified`, `failed`, `cancelled`, or `missing`), and the result key of each action of its work.
/// `base` is the status and the result keys that the records of a run of the base commit give the item, or `null`.
/// `missing` names each obligation of the policy that the plan does not state `planned`.
pub(super) fn verified(plan: &crate::format::ci::Plan, rows: &[crate::ops::ci::Row], missing: &[&str]) -> String {
    let verified = (rows.iter())
        .filter(|row| row.status == crate::ops::ci::Verified::Verified)
        .count();
    let results = |w: &mut Writer, keys: &[B3]| {
        w.array_start();
        for key in keys {
            w.b3(key);
        }
        w.array_end();
    };
    record(|w| {
        w.key("type");
        w.string("coverage");
        w.key("verified");
        w.u64(verified as u64);
        w.key("assignments");
        w.u64(rows.len() as u64);
        w.key("rows");
        w.array_start();
        for row in rows {
            let item = &plan.items[row.item];
            w.object_start();
            w.key("item");
            w.b3(&item.id());
            w.key("shard");
            w.u64(u64::from(item.shard));
            w.key("status");
            w.string(row.status.as_str());
            w.key("results");
            results(w, &row.results);
            w.key("base");
            match &row.base {
                None => w.null(),
                Some(base) => {
                    w.object_start();
                    w.key("status");
                    w.string(&base.status);
                    w.key("results");
                    results(w, &base.results);
                    w.object_end();
                }
            }
            w.object_end();
        }
        w.array_end();
        w.key("missing");
        w.array_start();
        for name in missing {
            w.string(name);
        }
        w.array_end();
    })
}

/// `--since`: the comparison of the worktree with the base, and why the selection keeps each unit when
/// it does. The fields of the comparison are `null` when none is available.
pub(super) fn comparison(selection: &crate::ops::since::Selection) -> String {
    let compared = selection.comparison.as_ref().ok();
    record(|w| {
        w.key("type");
        w.string("comparison");
        w.key("since");
        w.string(&selection.since);
        w.key("base");
        match compared {
            Some(comparison) => w.display(comparison.base),
            None => w.null(),
        }
        w.key("head");
        match compared.and_then(|comparison| comparison.head) {
            Some(head) => w.display(head),
            None => w.null(),
        }
        for (key, value) in [
            ("staged", compared.map(|comparison| comparison.staged)),
            ("unstaged", compared.map(|comparison| comparison.unstaged)),
            ("untracked", compared.map(|comparison| comparison.untracked)),
        ] {
            w.key(key);
            match value {
                Some(value) => w.bool(value),
                None => w.null(),
            }
        }
        w.key("processes");
        w.u64(u64::from(selection.processes));
        w.key("read");
        w.u64(selection.read);
        w.key("widened");
        match &selection.widened {
            Some(widened) => w.string(widened.reason()),
            None => w.null(),
        }
        w.key("message");
        match &selection.widened {
            Some(widened) => w.string(&widened.message()),
            None => w.null(),
        }
    })
}

/// `--since`: one path whose entry differs between the base and the worktree, with its kind at each
/// endpoint, or `null` where the endpoint has no entry.
pub(super) fn change(change: &crate::vcs::Change) -> String {
    let kind = |kind: Option<crate::vcs::Kind>| match kind {
        Some(crate::vcs::Kind::File(false)) => Some("file"),
        Some(crate::vcs::Kind::File(true)) => Some("executable"),
        Some(crate::vcs::Kind::Symlink) => Some("symlink"),
        Some(crate::vcs::Kind::Gitlink) => Some("gitlink"),
        None => None,
    };
    record(|w| {
        w.key("type");
        w.string("change");
        w.key("path");
        w.string(&String::from_utf8_lossy(&change.path));
        for (key, value) in [("before", kind(change.before)), ("after", kind(change.after))] {
            w.key(key);
            match value {
                Some(value) => w.string(value),
                None => w.null(),
            }
        }
    })
}

/// `--since`: one unit of the whole plan, whether the selection keeps it, the reason, and the path or the
/// unit ID that caused it.
pub(super) fn selection(choice: &crate::ops::since::Choice) -> String {
    record(|w| {
        w.key("type");
        w.string("selection");
        w.key("unit");
        w.b3(&choice.id);
        w.key("package");
        w.string(&choice.package);
        w.key("crate");
        w.string(&choice.krate);
        w.key("kind");
        w.string(choice.kind.as_str());
        w.key("test");
        w.bool(choice.harness);
        w.key("selected");
        w.bool(choice.selected);
        w.key("reason");
        w.string(choice.reason.name());
        w.key("cause");
        match choice.reason.cause() {
            Some(cause) => w.string(&cause),
            None => w.null(),
        }
    })
}

/// The unused-dependency invariant of one package. `level` is its `[lints]` level, or `null` for the
/// default. Each entry names its table, its crate, its condition, and its alias: the identity of a baseline entry. An
/// unused entry also names its fix: `remove`, or `move-to-test-deps` while its doctests can use it. `fuzz-only` lists
/// each entry outside the invariant: the `deps` of a fuzz crate, and each entry that a fuzz crate receives, that a source
/// of the package names, and that no required consumer uses. `unmet-condition`
/// lists each entry whose condition no required context meets. `source-attribute` lists each entry that a crate
/// attribute of the owned lint leaves unknown. `nightly-only` lists each entry that only crates for a nightly compiler,
/// which the toolchain is not, leave unknown. `outside-policy` lists each entry with no use while the required contexts
/// leave a declared feature unchecked. `named-in-source` lists each entry with no use whose crate a source of its
/// package names, with that `place`: code that no required context compiles can use it.
pub(super) fn invariant(checked: &crate::evidence::unused::Checked) -> String {
    use crate::evidence::unused::{Entry, Fix, Unused};
    let entry = |w: &mut Writer, entry: &Entry| {
        w.key("table");
        w.string(entry.class.table());
        let when = entry.when.as_ref().map(ToString::to_string);
        for (key, value) in [
            ("crate", entry.krate.as_ref().map(|(name, _)| name.as_str())),
            ("when", when.as_deref()),
        ] {
            w.key(key);
            match value {
                Some(value) => w.string(value),
                None => w.null(),
            }
        }
        w.key("alias");
        w.string(&entry.alias);
    };
    let strings = |w: &mut Writer, key: &str, texts: &[String]| {
        w.key(key);
        w.strings(texts);
    };
    let answer = &checked.answer;
    record(|w| {
        for (key, text) in [
            ("type", "invariant"),
            ("invariant", "unused-dependencies"),
            ("package", &checked.package),
        ] {
            w.key(key);
            w.string(text);
        }
        w.key("level");
        match checked.level {
            Some(level) => w.string(level),
            None => w.null(),
        }
        w.key("result");
        w.string(checked.result());
        w.key("unused");
        w.array_start();
        for Unused {
            entry: unused,
            causes,
            fix,
            ..
        } in &answer.unused
        {
            w.object_start();
            entry(w, unused);
            strings(w, "causes", causes);
            w.key("fix");
            w.string(match fix {
                Fix::Remove => "remove",
                Fix::MoveToTestDeps => "move-to-test-deps",
            });
            w.object_end();
        }
        w.array_end();
        w.key("feature-only");
        w.array_start();
        for (used, causes) in &answer.features {
            w.object_start();
            entry(w, used);
            strings(w, "causes", causes);
            w.object_end();
        }
        w.array_end();
        w.key("fuzz-only");
        w.array_start();
        for fuzzed in &answer.fuzz {
            w.object_start();
            entry(w, fuzzed);
            w.object_end();
        }
        w.array_end();
        let unverified = [
            ("doctests-only", &answer.doctests),
            ("unmet-condition", &answer.unmet),
            ("source-attribute", &answer.attributed),
            ("nightly-only", &answer.nightly),
            ("outside-policy", &answer.outside),
        ];
        for (key, entries) in unverified {
            w.key(key);
            w.array_start();
            for unverified in entries {
                w.object_start();
                entry(w, unverified);
                w.object_end();
            }
            w.array_end();
        }
        w.key("named-in-source");
        w.array_start();
        for (unused, place) in &answer.named {
            w.object_start();
            entry(w, &unused.entry);
            w.key("place");
            w.string(place);
            w.object_end();
        }
        w.array_end();
        strings(w, "missing", &answer.missing);
        w.key("allowed");
        w.array_start();
        for (allowed, reason) in &answer.allowed {
            w.object_start();
            entry(w, allowed);
            w.key("reason");
            w.string(reason);
            w.object_end();
        }
        w.array_end();
        let stale: Vec<String> = answer.stale.iter().map(|stale| stale.alias.clone()).collect();
        strings(w, "stale", &stale);
    })
}

/// `sr query invariants`: one row of another invariant of a package, or of a lock, with each finding and
/// the missing work.
pub(super) fn row(row: &crate::evidence::rows::Row) -> String {
    let text = |w: &mut Writer, value: Option<&str>| match value {
        Some(value) => w.string(value),
        None => w.null(),
    };
    record(|w| {
        for (key, value) in [("type", "invariant"), ("invariant", row.invariant)] {
            w.key(key);
            w.string(value);
        }
        // A row of a lock names its lock, and no package.
        w.key("package");
        match &row.lock {
            Some(lock) => {
                w.null();
                w.key("lock");
                w.string(lock);
            }
            None => w.string(&row.package),
        }
        w.key("level");
        text(w, row.level);
        w.key("result");
        w.string(row.result());
        w.key("coverage");
        w.string(row.coverage.name());
        w.key("findings");
        w.array_start();
        for finding in &row.findings {
            w.object_start();
            w.key("message");
            w.string(&finding.message);
            for (key, value) in [("place", &finding.place), ("fix", &finding.fix)] {
                w.key(key);
                text(w, value.as_deref());
            }
            w.object_end();
        }
        w.array_end();
        w.key("missing");
        w.strings(&row.missing);
    })
}

/// `sr build` and `sr check`: a question that the build-time code of an action that ran asked Cargo, and that subrosa
/// answered.
pub(super) fn asked(asked: &crate::exec::Asked) -> String {
    record(|w| {
        w.key("type");
        w.string("asked");
        w.key("package");
        w.string(&asked.package);
        w.key("version");
        w.string(&asked.version);
        w.key("action");
        w.string(if asked.run { "run" } else { "compile" });
        w.key(if asked.served { "file" } else { "query" });
        w.string(&asked.question);
    })
}

/// `sr package --list`: one file of the archive of `package`: its path in the archive, its file relative to
/// the root, or `null` for a file that subrosa generates, and the rule that selects it.
pub(super) fn file(package: &str, entry: &crate::source::Entry) -> String {
    record(|w| {
        w.key("type");
        w.string("file");
        w.key("package");
        w.string(package);
        w.key("path");
        w.string(&entry.path);
        w.key("source");
        match &entry.source {
            Some(source) => w.string(source),
            None => w.null(),
        }
        w.key("reason");
        w.string(entry.reason.as_str());
    })
}

/// `sr package`: one archive: the package, its file in `target/package/`, or `null` with `--list`, its
/// SHA-256, its count of files, the bytes of its tar, and its bytes. `verified` is whether a consumer built it.
pub(super) fn package(archive: &crate::source::Archive, file: Option<&Path>, verified: bool) -> String {
    record(|w| {
        w.key("type");
        w.string("package");
        w.key("name");
        w.string(&archive.name);
        w.key("version");
        w.string(&archive.version);
        w.key("archive");
        match file {
            Some(file) => w.string(&file.to_string_lossy()),
            None => w.null(),
        }
        w.key("sha256");
        w.string(archive.sha256.hex().digits(64));
        w.key("files");
        w.u64(archive.entries.len() as u64);
        w.key("bytes");
        w.u64(archive.tar);
        w.key("compressed");
        w.u64(archive.length);
        w.key("verified");
        w.bool(verified);
    })
}

/// `sr publish`: the publish of one archive, with the microseconds until its index listed it, and each
/// warning of the registry.
pub(super) fn publish(published: &crate::ops::publish::Published) -> String {
    record(|w| {
        w.key("type");
        w.string("publish");
        w.key("name");
        w.string(&published.name);
        w.key("version");
        w.string(&published.version);
        w.key("registry");
        w.string(&published.registry);
        w.key("sha256");
        w.string(&published.sha256);
        w.key("outcome");
        w.string(published.outcome.as_str());
        w.key("indexed");
        match published.indexed {
            Some(indexed) => w.u64(crate::sys::rt::micros(indexed)),
            None => w.null(),
        }
        w.key("warnings");
        w.strings(&published.warned);
    })
}

/// `sr yank`: the version and its state, with the microseconds until its index gave the state.
pub(super) fn yank(yanked: &crate::ops::publish::Yanked) -> String {
    record(|w| {
        w.key("type");
        w.string("yank");
        w.key("name");
        w.string(&yanked.name);
        w.key("version");
        w.string(&yanked.version);
        w.key("registry");
        w.string(&yanked.registry);
        w.key("yanked");
        w.bool(yanked.yanked);
        w.key("indexed");
        match yanked.indexed {
            Some(indexed) => w.u64(crate::sys::rt::micros(indexed)),
            None => w.null(),
        }
    })
}

/// `sr fetch`: the locks that it read, and the sources and toolchain components that a build can need, in the store.
pub(super) fn fetch(locks: usize, sources: usize, components: usize) -> String {
    record(|w| {
        w.key("type");
        w.string("fetch");
        for (key, value) in [("locks", locks), ("sources", sources), ("components", components)] {
            w.key(key);
            w.u64(value as u64);
        }
    })
}

/// `sr export`: one file of the export, by its path from the root, and its status: `written` or
/// `unchanged`, or with `--check` `fresh`, `stale`, `missing`, or `untracked`. A stale file gives `line`, the first
/// line that differs.
pub(super) fn export(file: &str, status: &str, line: Option<usize>) -> String {
    record(|w| {
        w.key("type");
        w.string("export");
        w.key("file");
        w.string(file);
        w.key("status");
        w.string(status);
        if let Some(line) = line {
            w.key("line");
            w.u64(line as u64);
        }
    })
}

/// `sr export --check`: whether the `export` obligation applies, because git tracks a path of the export, and the git
/// processes that the check started.
pub(super) fn export_check(applies: bool, processes: u64) -> String {
    record(|w| {
        w.key("type");
        w.string("export-check");
        w.key("applies");
        w.bool(applies);
        w.key("processes");
        w.u64(processes);
    })
}

/// `sr store gc`: what one sweep did: the physical bytes that it removed, its items, the bytes of the
/// store before and after it, the bytes that wait for operations that run, and each path that a removal left.
pub(super) fn gc(swept: &crate::store::Swept) -> String {
    record(|w| {
        w.key("type");
        w.string("gc");
        for (key, value) in [
            ("removed", swept.removed),
            ("items", swept.items),
            ("before", swept.before),
            ("after", swept.after),
            ("waiting", swept.waiting),
        ] {
            w.key(key);
            w.u64(value);
        }
        w.key("left");
        w.strings(&swept.left);
    })
}

/// `sr store stats`: one `class` record for each class, with its logical, physical, pinned, and reclaimable bytes and
/// its items, then one `store` record: its path, its bytes, its budget, the free bytes of its filesystem, the bytes that
/// wait for operations, and each path that a removal left.
pub(super) fn stats(stats: &crate::store::Stats) -> String {
    let mut text = String::new();
    for class in &stats.classes {
        text.push_str(&record(|w| {
            w.key("type");
            w.string("class");
            w.key("name");
            w.string(class.name);
            for (key, value) in [
                ("logical", class.logical),
                ("physical", class.physical),
                ("pinned", class.pinned),
                ("reclaimable", class.reclaimable),
                ("items", class.items),
            ] {
                w.key(key);
                w.u64(value);
            }
        }));
    }
    text.push_str(&record(|w| {
        w.key("type");
        w.string("store");
        w.key("path");
        w.display(stats.path.display());
        for (key, value) in [
            ("logical", stats.logical),
            ("physical", stats.physical),
            ("size", stats.size),
            ("working", stats.working),
            ("free", stats.free),
            ("waiting", stats.waiting),
        ] {
            w.key(key);
            w.u64(value);
        }
        w.key("left");
        w.strings(&stats.left);
    }));
    text
}

/// `sr clean`: the root of its workspace, the physical bytes that it removed, its slots, and each path that a removal
/// left.
pub(super) fn clean(cleaned: &crate::store::Cleaned) -> String {
    record(|w| {
        w.key("type");
        w.string("clean");
        w.key("root");
        w.display(cleaned.root.display());
        w.key("removed");
        w.u64(cleaned.removed);
        w.key("slots");
        w.u64(cleaned.slots);
        w.key("left");
        w.strings(&cleaned.left);
    })
}

/// `sr store verify`: the records, trees, and files that it verified.
pub(super) fn verify(verified: &crate::store::Verified) -> String {
    record(|w| {
        w.key("type");
        w.string("verify");
        for (key, value) in [
            ("records", verified.records),
            ("trees", verified.trees),
            ("files", verified.files),
        ] {
            w.key(key);
            w.u64(value);
        }
    })
}

/// `sr fmt`: the format check of one crate root: its package, its crate and kind, its file, and the
/// digest of the blob of its diff, or null with no drift.
pub(super) fn format(root: &Format) -> String {
    record(|w| {
        w.key("type");
        w.string("format");
        w.key("package");
        w.string(&root.package);
        w.key("crate");
        w.string(&root.krate);
        w.key("kind");
        w.string(root.kind.as_str());
        w.key("path");
        w.string(&root.path);
        w.key("drift");
        match root.drift {
            Some(drift) => w.display(drift),
            None => w.null(),
        }
    })
}

/// `sr test`: the case at `at` of the run unit `tested` and what it gave. A case that ran in a process of
/// its own gives how that process ended, its microseconds, and its output by the digests of its blobs. Each is `null`
/// for another case. A reused pass names its origin, the time in seconds since the Unix epoch at which its run began,
/// and the microseconds of that run. `reused` is `null` for another case. `seed` is the seed of
/// the entropy of a case that ran traced, or of the run of a reused pass, in 16 hex digits, else `null`.
pub(super) fn case(w: &mut Writer, tested: &Tested, case: CaseReport<'_>, verifying: bool, counts: &reuse::Summary) {
    let CaseReport {
        name,
        outcome,
        alone,
        origin,
        seed,
        ..
    } = case;
    w.key("type");
    w.string("case");
    unit(w, tested);
    w.key("name");
    w.string(name);
    w.key("outcome");
    w.string(outcome.as_str());
    if outcome == Case::Omitted {
        w.key("reason");
        w.string("unchanged-compile-fail-inputs");
    }
    w.key("status");
    match alone {
        Some(alone) => w.string(&super::plan::status(&alone.status)),
        None => w.null(),
    }
    w.key("duration");
    match alone {
        Some(alone) => w.u64(alone.duration),
        None => w.null(),
    }
    for key in ["stdout", "stderr"] {
        let blob = alone.and_then(|alone| if key == "stdout" { &alone.stdout } else { &alone.stderr }.as_ref());
        w.key(key);
        match blob {
            Some(blob) => w.b3(&blob.digest),
            None => w.null(),
        }
    }
    w.key("reused");
    match origin {
        Some(origin) => {
            w.object_start();
            w.key("origin");
            w.string("this machine");
            w.key("time");
            w.u64(origin.time);
            w.key("micros");
            w.u64(origin.micros);
            w.object_end();
        }
        None => w.null(),
    }
    w.key("seed");
    match seed {
        Some(seed) => w.hex64(seed),
        None => w.null(),
    }
    w.key("reuse");
    if outcome == Case::Filtered {
        w.null();
    } else {
        w.object_start();
        reuse::decision(w, &case, verifying, counts);
        w.object_end();
    }
}

/// `sr test`: what the run unit `tested` gave: how its last process ended, its microseconds, its output
/// by the digests of its blobs, and its counters. A campaign and a merge of `sr fuzz` also name each input that they
/// found, with the file of its blob.
pub(super) fn test(tested: &Tested) -> String {
    record(|w| {
        w.key("type");
        w.string("test");
        unit(w, tested);
        w.key("harness");
        w.string(tested.harness.as_str());
        w.key("class");
        w.string(tested.class.as_str());
        w.key("status");
        w.string(&super::plan::status(&tested.status));
        w.key("duration");
        w.u64(tested.duration);
        for (key, blob) in [("stdout", &tested.stdout), ("stderr", &tested.stderr)] {
            w.key(key);
            match blob {
                Some(blob) => w.b3(&blob.digest),
                None => w.null(),
            }
        }
        // A campaign of `sr fuzz` counts its runs, its new inputs, and its seed.
        w.key("counters");
        w.object_start();
        if let Some(campaign) = &tested.campaign {
            for (key, count) in [("runs", campaign.runs), ("new", campaign.new), ("seed", campaign.seed)] {
                w.key(key);
                match count {
                    Some(count) => w.u64(count),
                    None => w.null(),
                }
            }
        }
        w.object_end();
        // A campaign and a merge name each input that they found by its kind, its digest, and the file of its blob, as
        // SR5062 names it.
        let found = (tested.minimized.as_ref().map(|minimized| &minimized.found))
            .or_else(|| tested.campaign.as_ref().map(|campaign| &campaign.found));
        if let Some(found) = found {
            w.key("found");
            w.array_start();
            for found in found {
                w.object_start();
                w.key("kind");
                w.string(&found.kind);
                w.key("blob");
                w.b3(&found.blob.digest);
                w.key("path");
                w.string(&found.blob.path.to_string_lossy());
                w.object_end();
            }
            w.array_end();
        }
    })
}

/// `sr test --coverage`: the profile, the covered lines and functions of the lcov report, and the path of
/// each report from the root. With no lcov report, `lines` and `functions` are `null`.
pub(super) fn coverage(profile: &str, merged: &Merged) -> String {
    record(|w| {
        w.key("type");
        w.string("coverage");
        w.key("profile");
        w.string(profile);
        for (key, count) in [
            ("lines", merged.counts.map(|counts| counts.lines)),
            ("functions", merged.counts.map(|counts| counts.functions)),
        ] {
            w.key(key);
            match count {
                Some([ran, count]) => {
                    w.object_start();
                    w.key("count");
                    w.u64(count);
                    w.key("covered");
                    w.u64(ran);
                    w.object_end();
                }
                None => w.null(),
            }
        }
        w.key("reports");
        w.strings(&merged.reports);
    })
}

/// `sr test`: the number of cases that passed, failed, were ignored, were filtered, and did not start, of `runs` run
/// units, then the number of reused passes that `--verify-reuse` ran fresh, and of those that differed.
pub(super) fn tests(runs: usize, reuse: &reuse::Summary) -> String {
    let counts = reuse.cases;
    record(|w| {
        w.key("type");
        w.string("tests");
        w.key("runs");
        w.u64(runs as u64);
        for (case, count) in [
            Case::Passed,
            Case::Failed,
            Case::Ignored,
            Case::Filtered,
            Case::Unstarted,
        ]
        .into_iter()
        .zip(counts)
        {
            w.key(case.as_str());
            w.u64(count as u64);
        }
        if counts[Case::Omitted as usize] > 0 {
            w.key("omitted");
            w.u64(counts[Case::Omitted as usize] as u64);
        }
        reuse.write(w);
    })
}

/// The package, the crate, and the kind of the crate of a run unit.
fn unit(w: &mut Writer, tested: &Tested) {
    w.key("package");
    w.string(&tested.package);
    w.key("crate");
    w.string(tested.shown());
    w.key("kind");
    w.string(tested.kind.as_str());
}

/// `sr build`: the final file at `path` of a crate in `target/`, with the crate, its kind, its target, and
/// the profile.
pub(super) fn artifact(placed: &Placed, path: &Path, profile: &str) -> String {
    record(|w| {
        w.key("type");
        w.string("artifact");
        w.key("path");
        w.string(&path.to_string_lossy());
        w.key("crate");
        w.string(&placed.krate);
        w.key("kind");
        w.string(placed.kind.as_str());
        w.key("target");
        w.string(&placed.triple);
        w.key("profile");
        w.string(profile);
    })
}

/// A diagnostic of one action for `sr build` or `sr check`.
/// It follows the `compiler-message` format of Cargo and identifies the action from `header`.
/// It states whether the diagnostic comes from an earlier run.
/// Each machine-applicable suggestion holds edits that apply together. `message` is the object of rustc.
pub(super) fn diagnostic(header: &Header, given: &Given) -> String {
    let root = header.root.as_path();
    record(|w| {
        w.key("type");
        w.string("diagnostic");
        w.key("reason");
        w.string("compiler-message");
        if let Some(named) = &given.named {
            crate::view::cargo::unit(w, named, (root, &header.store));
        }
        w.key("operation");
        w.string(&header.operation);
        w.key("generation");
        w.u64(header.generation);
        w.key("action");
        w.u64(given.action.into());
        if let Some(named) = &given.named {
            w.key("crate");
            w.string(&named.krate);
        }
        w.key("reused");
        w.bool(given.reused);
        let suggestions = given.reported.suggestions();
        if !suggestions.is_empty() {
            w.key("suggestions");
            w.array_start();
            for suggestion in &suggestions {
                edit_group(w, root, suggestion);
            }
            w.array_end();
        }
        w.key("sources");
        w.array_start();
        for (file, digest) in sources(given) {
            w.object_start();
            w.key("file");
            w.string(&absolute(root, &file));
            w.key("digest");
            w.b3(&digest);
            w.object_end();
        }
        w.array_end();
        w.key("message");
        message(w, given, root);
    })
}

fn edit_group(w: &mut Writer, root: &Path, edits: &[crate::format::rustc::Edit]) {
    w.object_start();
    w.key("edits");
    w.array_start();
    for edit in edits {
        w.object_start();
        w.key("span");
        span(w, &edit.span, root);
        w.key("replacement");
        w.string(&edit.replacement);
        w.object_end();
    }
    w.array_end();
    w.object_end();
}

/// One record of a versioned editor check. Every record identifies the bytes the editor supplied.
pub(super) fn editor_record(
    (out, writer): (&mut impl std::io::Write, &mut Writer),
    (path, version, digest): (&Path, i32, &str),
    kind: &str,
    fields: impl FnOnce(&mut Writer),
) -> std::io::Result<()> {
    line(out, writer, |w| {
        w.key("type");
        w.string(kind);
        w.key("path");
        w.string(&path.to_string_lossy());
        w.key("version");
        w.i64(i64::from(version));
        w.key("digest");
        w.string(digest);
        fields(w);
    })
}

/// Reports only complete machine-applicable edit groups for the supplied document.
pub(super) fn buffer_message(w: &mut Writer, given: &Given, root: &Path, document: &Path) {
    w.key("message");
    message(w, given, root);
    w.key("suggestions");
    w.array_start();
    let relative = document.strip_prefix(root).ok();
    for edits in given.reported.suggestions() {
        if edits.iter().all(|edit| {
            let file = Path::new(&edit.span.file);
            file == document || Some(file) == relative
        }) {
            edit_group(w, root, &edits);
        }
    }
    w.array_end();
}

/// The object of rustc in `given` on one line, as the `message` of its `diagnostic` record (`sr editor`):
/// each relative `file_name` is absolute below `root`. A `typed` line is a `rustc` record that holds it as its `message`.
pub(super) fn rustc(given: &Given, root: &Path, typed: bool) -> String {
    let mut w = Writer::new();
    if typed {
        w.object_start();
        w.key("type");
        w.string("rustc");
        w.key("message");
    }
    message(&mut w, given, root);
    if typed {
        w.object_end();
    }
    let mut out = w.finish();
    out.push('\n');
    out
}

/// The project file `project` of rust-analyzer on one line: its `finished` line, or a `typed` `project`
/// record, with the manifest `buildfile`.
pub(super) fn project(buildfile: &Path, project: &str, typed: bool) -> String {
    record(|w| {
        w.key(if typed { "type" } else { "kind" });
        w.string(if typed { "project" } else { "finished" });
        w.key("buildfile");
        w.string(&buildfile.to_string_lossy());
        w.key("project");
        w.raw(project);
    })
}

/// The `error` line of rust-analyzer for `errors`: the first error, and the text of each one.
pub(super) fn unloaded(errors: &[Diagnostic]) -> String {
    let style = super::term::Style { color: false };
    record(|w| {
        w.key("kind");
        w.string("error");
        if let Some(first) = errors.first() {
            w.key("error");
            w.display(format_args!("error[{}]: {}", first.code, first.message));
        }
        w.key("source");
        w.string(
            &errors
                .iter()
                .map(|error| render::human(error, style))
                .collect::<String>(),
        );
    })
}

/// Each file below the root that a span of `given` names, with its source digest. The digest identifies the edit base.
/// A file in the store never changes, so it has none, and a file with no digest has none either.
fn sources(given: &Given) -> Vec<(Cow<'_, str>, B3)> {
    let Some(sources) = &given.sources else {
        return Vec::new();
    };
    let mut files = given.reported.files();
    // Match the displayed primary span. A source directive can already name the same root in a note.
    if let Some((_, root)) = &given.clippy_root
        && let Some(file) = root.to_str()
    {
        files.retain(|name| Path::new(&**name) != root);
        files.insert(0, Cow::Borrowed(file));
    }
    (files.into_iter())
        .filter(|file| !Path::new(&**file).is_absolute())
        .filter_map(|file| {
            let name = slashed(Path::new(&*file));
            let &(_, digest) = sources.iter().find(|(known, _)| *known == name)?;
            Some((file, digest))
        })
        .collect()
}

/// Show absolute paths, the effective severity and uncolored text. Only the primary span of the private
/// Clippy configuration moves to the crate root. Suggestions and secondary spans keep their original locations.
fn message(w: &mut Writer, given: &Given, root: &Path) {
    let json = given.reported.json();
    let Ok(mut reader) = Reader::new(json.as_bytes()) else {
        return w.null();
    };
    let (mut depth, mut name) = (0usize, None);
    let mut location = None;
    let review = given.reported.review().is_some();
    while let Ok(Some(event)) = reader.next_event() {
        // A member name names the value that comes next, and no value after it.
        let key = name.take();
        let is = |text: &str| key.is_some_and(|key: Str<'_>| key.is(text));
        match event {
            Event::Key(next) => {
                w.key(&next.decode());
                name = Some(next);
            }
            Event::Str(_)
                if is("file_name")
                    && depth == 2
                    && let Some(file) = location =>
            {
                w.display(root.join(file).display());
            }
            Event::Number(_) if location.is_some() && depth == 2 && (is("line_start") || is("line_end")) => w.u64(1),
            Event::Str(text) if is("file_name") => w.string(&absolute(root, &text.decode())),
            #[cfg(feature = "toolchain")]
            Event::Str(text)
                if is("suggested_replacement")
                    && let Some(change) = given.reported.correction()
                    && text.is(&change.original) =>
            {
                w.string(&change.edit.replacement);
            }
            #[cfg(feature = "toolchain")]
            Event::Str(_) if is("rendered") && depth == 1 && given.reported.correction().is_some() => {
                w.string(&render::reported(given, false));
            }
            Event::Str(text) if review && is("suggestion_applicability") && text.is("MachineApplicable") => {
                w.string("MaybeIncorrect");
            }
            Event::Str(_) if is("rendered") && depth == 1 && render::native(given).is_some() => {
                w.string(&render::reported(given, false));
            }
            Event::Str(text) if is("rendered") => {
                w.string(&render::heading(
                    render::uncolored(&text.decode()),
                    given.denied && depth == 1,
                ));
            }
            Event::Str(_) if is("level") && given.denied && depth == 1 => w.string("error"),
            Event::Str(text) => {
                // The reader stands after the closing quote of the string.
                let end = reader.offset();
                w.raw(json.get(end - text.raw().len() - 2..end).unwrap_or("\"\""));
            }
            Event::Number(number) => w.number(number),
            Event::Bool(value) => w.bool(value),
            Event::Null => w.null(),
            Event::ObjectStart => {
                depth += 1;
                if depth == 2 {
                    location = given
                        .clippy_root
                        .as_ref()
                        .filter(|(offset, _)| *offset == reader.offset())
                        .map(|(_, file)| file);
                }
                w.object_start();
            }
            Event::ObjectEnd => {
                depth -= 1;
                w.object_end();
            }
            Event::ArrayStart => w.array_start(),
            Event::ArrayEnd => w.array_end(),
        }
    }
}

/// `file`, a path that rustc reports: as it is when it is absolute, else below `root`.
pub(super) fn absolute(root: &Path, file: &str) -> String {
    match Path::new(file).is_absolute() {
        true => file.to_owned(),
        false => root.join(file).display().to_string(),
    }
}

/// `span` as an object: its file below `root`, its bytes, and the line and column of its start and of its end.
fn span(w: &mut Writer, span: &Span, root: &Path) {
    w.object_start();
    w.key("file");
    w.string(&absolute(root, &span.file));
    for (name, value) in [
        ("start", span.start),
        ("end", span.end),
        ("line", span.line),
        ("column", span.column),
        ("end_line", span.end_line),
        ("end_column", span.end_column),
    ] {
        w.key(name);
        w.u64(value);
    }
    w.object_end();
}

/// The actions of a build, whose event records name them: the operation, its generation, and the crate of
/// each action in plan order. It comes before the first event, so a completed stream gives each action one `end`, and a
/// stream that a kill cut names each action with no `end` as incomplete.
pub(super) fn actions(header: &Header) -> String {
    record(|w| {
        w.key("type");
        w.string("actions");
        w.key("operation");
        w.string(&header.operation);
        w.key("generation");
        w.u64(header.generation);
        w.key("crates");
        w.strings(&header.crates);
    })
}

/// An event of a build: schema v1. `attempt` counts the starts of the action, from 1, so a retry
/// keeps an identity of its own. `reason` is that of a wait or an end, and `duration`, the microseconds that
/// the process of an end ran.
pub(super) fn event(header: &Header, (sequence, attempt): (u64, u32), event: &events::Event) -> String {
    let (kind, reason) = match event.kind {
        Kind::Wait(wait) => ("wait", Some(wait.reason())),
        Kind::Start => ("start", None),
        Kind::Metadata => ("metadata", None),
        Kind::End(end, _) => ("end", Some(end.reason())),
    };
    record(|w| {
        w.key("type");
        w.string("event");
        w.key("operation");
        w.string(&header.operation);
        w.key("generation");
        w.u64(header.generation);
        w.key("sequence");
        w.u64(sequence);
        w.key("event");
        w.string(kind);
        w.key("action");
        w.u64(event.action.into());
        w.key("attempt");
        w.u64(attempt.into());
        w.key("crate");
        w.string(&header.crates[event.action as usize]);
        if let Some(reason) = reason {
            w.key("reason");
            w.string(reason);
        }
        if let Kind::End(_, duration) = event.kind {
            w.key("duration");
            w.u64(duration);
        }
    })
}

/// The whole surface as one JSON document: the machine-readable reference
/// that docs and external tools are generated from.
pub(super) fn surface(surface: &Surface) -> String {
    record(|w| {
        w.key("type");
        w.string("surface");
        w.key("version");
        w.string(crate::VERSION);
        w.key("commands");
        w.array_start();
        for command in surface.commands {
            command_record(w, command, Listing::Everything);
        }
        w.array_end();
        w.key("global_options");
        w.array_start();
        for opt in surface.global_options.iter().chain(surface.hidden_options) {
            option_record(w, opt);
        }
        w.array_end();
        w.key("env");
        w.array_start();
        for var in surface.env {
            w.object_start();
            w.key("name");
            w.string(var.name);
            w.key("summary");
            w.string(var.summary);
            w.object_end();
        }
        w.array_end();
        w.key("keys");
        w.array_start();
        for key in surface.keys {
            w.object_start();
            w.key("name");
            w.string(key.name);
            w.key("summary");
            w.string(key.summary);
            w.key("env");
            match key.env {
                Some(var) => w.string(var),
                None => w.null(),
            }
            w.object_end();
        }
        w.array_end();
        w.key("codes");
        w.array_start();
        for code in surface.codes {
            w.object_start();
            code_record(w, code);
            w.object_end();
        }
        w.array_end();
        w.key("legacy");
        w.array_start();
        for legacy in surface.legacy {
            w.object_start();
            for (key, value) in [
                ("form", legacy.form),
                ("code", legacy.code),
                ("since", legacy.since),
                ("way", legacy.way),
            ] {
                w.key(key);
                w.string(value);
            }
            w.object_end();
        }
        w.array_end();
    })
}

/// Which commands a record lists: help leaves hidden ones out at every
/// depth, while the surface dump documents them all.
#[derive(Clone, Copy)]
enum Listing {
    Everything,
    Visible,
}

impl Listing {
    fn shows(self, command: &Command) -> bool {
        matches!(self, Self::Everything) || !command.hidden
    }
}

fn command_record(w: &mut Writer, command: &Command, listing: Listing) {
    w.object_start();
    w.key("name");
    w.string(command.name);
    w.key("summary");
    w.string(command.summary);
    w.key("detail");
    w.string(command.detail);
    w.key("group");
    w.string(command.group.heading());
    w.key("hidden");
    w.bool(command.hidden);
    args_member(w, command.args);
    options_member(w, command.options.iter());
    w.key("subcommands");
    w.array_start();
    for sub in command.subcommands.iter().filter(|sub| listing.shows(sub)) {
        command_record(w, sub, listing);
    }
    w.array_end();
    w.object_end();
}

/// Help as one JSON record, with the facts that human help shows for `sr` or
/// for the innermost of `commands`. These are the version at the top level, the
/// visible subcommands, the arguments, and the options of the command, then the
/// global options.
pub(super) fn help(surface: &Surface, commands: &[&Command]) -> String {
    let command = commands.last();
    let subcommands = command.map_or(surface.commands, |command| command.subcommands);
    let own_options = command.map_or(&[][..], |command| command.options);
    record(|w| {
        w.key("type");
        w.string("help");
        w.key("command");
        w.string(&args::command_path(commands));
        if command.is_none() {
            w.key("version");
            w.string(crate::VERSION);
        }
        w.key("summary");
        w.string(command.map_or(help::TAGLINE, |command| command.summary));
        w.key("detail");
        w.string(command.map_or("", |command| command.detail));
        w.key("commands");
        w.array_start();
        for sub in subcommands.iter().filter(|sub| Listing::Visible.shows(sub)) {
            command_record(w, sub, Listing::Visible);
        }
        w.array_end();
        args_member(w, command.map_or(&[][..], |command| command.args));
        options_member(w, own_options.iter().chain(surface.global_options));
    })
}

fn args_member(w: &mut Writer, args: &[Arg]) {
    w.key("args");
    w.array_start();
    for arg in args {
        w.object_start();
        w.key("name");
        w.string(arg.name);
        w.key("summary");
        w.string(arg.summary);
        w.key("required");
        w.bool(arg.required);
        w.key("rest");
        w.bool(arg.rest);
        w.key("many");
        w.bool(arg.many);
        values_member(w, arg.values);
        w.object_end();
    }
    w.array_end();
}

fn options_member<'a>(w: &mut Writer, options: impl Iterator<Item = &'a Opt>) {
    w.key("options");
    w.array_start();
    for opt in options {
        option_record(w, opt);
    }
    w.array_end();
}

fn option_record(w: &mut Writer, opt: &Opt) {
    w.object_start();
    w.key("long");
    w.string(opt.long);
    w.key("short");
    match opt.short {
        Some(short) => w.string(short.encode_utf8(&mut [0; 4])),
        None => w.null(),
    }
    w.key("value");
    match opt.value {
        Some(value) => w.string(value),
        None => w.null(),
    }
    values_member(w, opt.values);
    w.key("repeatable");
    w.bool(opt.repeatable);
    w.key("summary");
    w.string(opt.summary);
    w.object_end();
}

fn code_record(w: &mut Writer, code: &Code) {
    w.key("code");
    w.string(code.code);
    w.key("summary");
    w.string(code.summary);
    w.key("explanation");
    w.string(code.explanation);
}

/// The `values` member: the closed set an argument or option accepts.
fn values_member(w: &mut Writer, values: &[&str]) {
    w.key("values");
    w.array_start();
    for value in values {
        w.string(value);
    }
    w.array_end();
}

/// Project policy before source directives. A catalog carries no check result or revision.
#[cfg(feature = "toolchain")]
pub(super) fn lint_catalog<'a>(
    scope: &str,
    rows: impl Iterator<Item = crate::project::lint::catalog::Row<'a>>,
) -> String {
    record(|w| {
        w.key("type");
        w.string("lint-catalog");
        w.key("scope");
        w.string(scope);
        w.key("toolchain");
        w.string(rsc_lint::catalog::CHANNEL);
        w.key("rules");
        w.array_start();
        for row in rows {
            w.object_start();
            w.key("name");
            w.string(row.entry.name);
            w.key("provider");
            w.string(row.provider);
            w.key("description");
            w.string(row.entry.description);
            w.key("groups");
            w.array_start();
            for group in row.entry.groups {
                w.string(group);
            }
            w.array_end();
            w.key("aliases");
            w.array_start();
            for alias in row.entry.aliases() {
                w.string(alias);
            }
            w.array_end();
            w.key("default");
            w.string(row.default);
            w.key("level");
            w.string(row.level);
            w.key("setting");
            match row.setting {
                Some((name, _)) => w.string(name),
                None => w.null(),
            }
            w.key("origin");
            match row.setting {
                Some((_, file)) => w.string(file),
                None => w.null(),
            }
            w.object_end();
        }
        w.array_end();
    })
}

/// A private prediction. A manifest range supports navigation only.
#[cfg(feature = "toolchain")]
pub(super) fn lint_comparison(report: &crate::project::lint::compare::Comparison) -> String {
    fn location(w: &mut Writer, file: &str, range: &std::ops::Range<usize>) {
        w.object_start();
        w.key("path");
        w.string(file);
        w.key("start");
        w.u64(range.start as u64);
        w.key("end");
        w.u64(range.end as u64);
        w.object_end();
    }

    record(|w| {
        w.key("type");
        w.string("lint-comparison");
        w.key("scope");
        w.string(&report.scope);
        w.key("toolchain");
        w.string(rsc_lint::catalog::CHANNEL);
        w.key("rule");
        w.string(report.rule);
        w.key("source");
        w.string(&report.source);
        w.key("project");
        w.string(report.project);
        w.key("setting");
        match &report.setting {
            Some((name, _)) => w.string(name),
            None => w.null(),
        }
        w.key("origin");
        match &report.setting {
            Some((_, file)) => w.string(file),
            None => w.null(),
        }
        w.key("effective");
        w.string(report.effective);
        w.key("directive");
        match &report.directive {
            Some(range) => location(w, &report.source, range),
            None => w.null(),
        }
        w.key("outcome");
        w.string(report.outcome);
        w.key("findings");
        w.array_start();
        for hit in report.findings.iter() {
            w.object_start();
            w.key("feature");
            w.string(&hit.feature);
            w.key("message");
            w.string(&hit.message);
            w.key("help");
            w.string(&hit.help);
            w.key("primary");
            location(w, &report.primary.0, &report.primary.1);
            w.key("manifest");
            match &hit.manifest {
                Some((file, range)) => location(w, file, &range.range()),
                None => w.null(),
            }
            w.object_end();
        }
        w.array_end();
    })
}

/// What rsc finds in one crate of the last check. It decides nothing: each finding is provisional, and each edit is a
/// proposal. The ranges hold for the bytes of `revision`. `compared` holds what only one of rsc and the compiler finds.
#[cfg(feature = "toolchain")]
pub(super) fn lint_crate(
    found: &crate::project::lint::krate::Found,
    files: &[&crate::project::lint::krate::Checked],
    compared: Option<&crate::project::lint::krate::Compared>,
) -> String {
    use crate::project::lint::krate::Finding;
    fn findings<'f>(w: &mut Writer, hits: impl Iterator<Item = (Option<&'f str>, &'f Finding)>) {
        w.array_start();
        for (path, hit) in hits {
            w.object_start();
            if let Some(path) = path {
                w.key("path");
                w.string(path);
            }
            for (key, text) in [("rule", &hit.rule), ("level", &hit.level), ("message", &hit.message)] {
                w.key(key);
                w.string(text);
            }
            range(w, hit.range);
            w.key("edits");
            w.array_start();
            for (at, applicability, replacement) in &hit.edits {
                w.object_start();
                range(w, *at);
                w.key("applicability");
                w.string(applicability);
                w.key("replacement");
                w.string(replacement);
                w.object_end();
            }
            w.array_end();
            w.object_end();
        }
        w.array_end();
    }
    fn range(w: &mut Writer, (start, end): (usize, usize)) {
        w.key("start");
        w.u64(start as u64);
        w.key("end");
        w.u64(end as u64);
    }

    record(|w| {
        w.key("type");
        w.string("lint-crate");
        w.key("source");
        w.string(&slashed(&found.source));
        w.key("toolchain");
        w.string(rsc_lint::catalog::CHANNEL);
        w.key("provisional");
        w.bool(true);
        w.key("partial");
        match &found.report.partial {
            Some(cause) => w.string(cause),
            None => w.null(),
        }
        w.key("files");
        w.array_start();
        for file in files {
            w.object_start();
            w.key("path");
            w.string(&slashed(&file.path));
            w.key("revision");
            w.string(&file.digest.to_string());
            w.key("findings");
            findings(w, file.findings.iter().map(|hit| (None, hit)));
            w.object_end();
        }
        w.array_end();
        w.key("comparison");
        let Some(compared) = compared else {
            w.null();
            return;
        };
        w.object_start();
        w.key("agreed");
        w.u64(compared.agreed as u64);
        for (key, only) in [("native", &compared.native), ("compiler", &compared.compiler)] {
            w.key(key);
            findings(w, only.iter().map(|(path, hit)| (Some(path.as_str()), hit)));
        }
        w.object_end();
    })
}

/// One private result per package. An incomplete selection gives no usable revision or partial findings.
#[cfg(feature = "toolchain")]
pub(super) fn lint(scope: &str, report: Option<&crate::project::lint::Report>) -> String {
    record(|w| {
        w.key("type");
        w.string("lint");
        w.key("scope");
        w.string(scope);
        w.key("complete");
        w.bool(report.is_some());
        w.key("revision");
        let Some((_, (revision, rules), files)) = report else {
            w.null();
            return;
        };
        w.string(&revision.to_string());
        w.key("rules");
        w.array_start();
        for (name, level, message) in rules {
            w.object_start();
            w.key("name");
            w.string(name);
            w.key("level");
            w.string(level);
            w.key("message");
            w.string(message);
            w.object_end();
        }
        w.array_end();
        w.key("files");
        w.array_start();
        for (path, digest, hits) in files {
            w.object_start();
            w.key("path");
            w.string(&slashed(path));
            w.key("revision");
            w.string(&digest.to_string());
            w.key("findings");
            w.array_start();
            for (index, (start, end), expected) in hits {
                let (rule, level, _) = &rules[*index];
                w.object_start();
                w.key("rule");
                w.string(rule);
                w.key("level");
                w.string(level);
                w.key("start");
                w.u64(*start as u64);
                w.key("end");
                w.u64(*end as u64);
                if let Some(name) = expected {
                    w.key("expected");
                    w.string(name);
                }
                w.object_end();
            }
            w.array_end();
            w.object_end();
        }
        w.array_end();
    })
}

/// One JSON object line built by `fill`.
fn record(fill: impl FnOnce(&mut Writer)) -> String {
    let mut w = Writer::new();
    w.object_start();
    fill(&mut w);
    w.object_end();
    let mut out = w.finish();
    out.push('\n');
    out
}

/// One directory from the offline Rust inventory.
pub(super) fn installation(
    item: &crate::toolchain::inventory::Installation,
    origin: &str,
    last: Option<&str>,
) -> String {
    record(|w| {
        w.key("type");
        w.string("rust-installation");
        w.key("path");
        w.display(item.path.display());

        for (name, text) in [
            ("origin", origin),
            ("channel", &item.channel),
            ("release", &item.release),
            ("host", &item.host),
        ] {
            w.key(name);
            w.string(text);
        }
        w.key("id");
        if item.manifest.is_some() {
            w.display(item.path.file_name().unwrap_or_default().display());
        } else {
            w.null();
        }
        w.key("retained");
        w.bool(item.retained);
        w.key("components");
        w.strings(&item.components);
        w.key("targets");
        w.strings(&item.targets);
        w.key("workspaces");
        w.array_start();
        for path in &item.workspaces {
            w.display(path.display());
        }
        w.array_end();
        for (name, value) in [("selected", item.selected.as_deref()), ("last_use", last)] {
            w.key(name);
            match value {
                Some(text) => w.string(text),
                None => w.null(),
            }
        }
        w.key("reclaimable");
        w.u64(item.reclaimable);
    })
}

/// The selected distribution before and after a Rust command.
pub(super) fn rust_change(item: &crate::ops::toolchain::Change, plan: bool) -> String {
    record(|w| {
        w.key("type");
        w.string("rust-change");
        w.key("plan");
        w.bool(plan);
        w.key("previous");
        match &item.previous {
            Some(release) => w.string(release),
            None => w.null(),
        }
        w.key("channel");
        w.string(&item.channel);
        w.key("release");
        w.string(&item.release);
        w.key("path");
        w.display(item.path.display());
    })
}

/// One cleanup decision, with all owners and the total across the selected installations.
pub(super) fn rust_removal(result: &crate::ops::toolchain::Removal, plan: bool) -> String {
    record(|w| {
        w.key("type");
        w.string("rust-removal");
        w.key("plan");
        w.bool(plan);
        w.key("items");
        w.array_start();
        for item in &result.items {
            w.object_start();
            w.key("path");
            w.display(item.path.display());
            w.key("remove");
            w.bool(item.reason.is_none());
            w.key("reason");
            if let Some(reason) = item.reason {
                w.string(reason);
            } else {
                w.null();
            }
            w.key("workspaces");
            w.array_start();
            for path in &item.workspaces {
                w.display(path.display());
            }
            w.array_end();
            w.object_end();
        }
        w.array_end();
        w.key("components");
        w.strings(&result.components);
        w.key("targets");
        w.strings(&result.targets);
        w.key("replacement");
        if let Some(path) = &result.replacement {
            w.display(path.display());
        } else {
            w.null();
        }
        w.key("bytes");
        w.u64(result.bytes);
        w.key("shared");
        w.u64(result.shared as u64);
    })
}
