//! Conformance of the plan file of `sr ci`.

use super::{Context, Item, Plan, Unit, read};
use crate::digest::B3;

/// A plan of two shards: the check of the library `util`, its MSRV context, and the whole obligation `features`. It
/// cannot check `supply-chain`.
fn plan() -> Plan {
    let unit = Unit {
        id: B3::of(b"util"),
        package: "util".to_owned(),
        krate: "util".to_owned(),
        kind: "lib".to_owned(),
        test: false,
    };
    let context = Context {
        package: "util".to_owned(),
        policy: "default".to_owned(),
        tests: false,
        target: None,
        msrv: Some("1.78.0".to_owned()),
        isolated: true,
        default_features: true,
        all_features: false,
        features: vec!["loud".to_owned()],
    };
    let item = |shard, obligation: &str, weight, context, unit| Item {
        shard,
        obligation: obligation.to_owned(),
        weight,
        context,
        unit,
    };
    Plan {
        subrosa: "0.1.0".to_owned(),
        shards: 2,
        head: format!("sha1:{}", "a".repeat(40)),
        overlay: B3::of(b""),
        toolchain: B3::of(b"rustc"),
        policy: ["check", "features", "msrv", "supply-chain"]
            .map(str::to_owned)
            .to_vec(),
        obligations: [
            ("check", true),
            ("features", true),
            ("msrv", true),
            ("supply-chain", false),
        ]
        .map(|(name, planned)| (name.to_owned(), planned))
        .to_vec(),
        items: vec![
            item(1, "check", 5, None, Some(unit.clone())),
            item(2, "msrv", 7, Some(context), Some(unit)),
            item(1, "features", 3, None, None),
        ],
    }
}

/// Contract: the records of a plan read back to the same plan, and the reader skips the records of each other type
/// around them. It refuses each fault that the doc of `read` lists, a second plan, a status that no plan states, and an
/// item of no shard. Catches a writer and a reader that disagree on a key, a field that the ID or the digest leaves
/// out, and an edited plan that reads, such as a `missing` check that the edit states `planned`. Oracle: the refusals
/// of the CI plans, on records edited by hand.
#[test]
fn a_plan_file_reads_back_whole_and_refuses_each_edit() {
    let plan = plan();
    let lines = plan.lines();
    let around = format!("{{\"type\":\"move\"}}\n{lines}{{\"type\":\"diagnostic\",\"code\":\"SR5030\"}}\n");
    assert_eq!(read(around.as_bytes()), Ok(plan));
    let refused = |edited: &str| read(edited.as_bytes()).unwrap_err();
    let first = lines.lines().next().unwrap();
    assert_eq!(refused(""), "it holds no `ci-plan` record");
    assert_eq!(
        refused(&lines.replace("\"version\":2", "\"version\":1")),
        "it is of version 1, and this subrosa reads version 2"
    );
    assert_eq!(refused(&format!("{lines}{first}\n")), "line 9 is a second plan");
    assert_eq!(
        refused(&lines.replacen("\"obligation\":\"check\"", "\"obligation\":\"check\",\"extra\":1", 1)),
        "line 2 is no record of a plan"
    );
    for (stated, edited) in [
        ("\"features\":[\"loud\"]", "\"features\":[]"),
        ("\"mode\":\"check\"", "\"mode\":\"test\""),
    ] {
        assert_eq!(
            refused(&lines.replacen(stated, edited, 1)),
            "the ID of item 2 does not match its fields"
        );
    }
    assert_eq!(
        refused(&lines.replacen("\"mode\":\"check\"", "\"mode\":\"run\"", 1)),
        "line 3 is no record of a plan"
    );
    assert_eq!(
        refused(&lines.replacen("\"shard\":2,\"obligation\"", "\"shard\":3,\"obligation\"", 1)),
        "item 2 names shard 3 of 2"
    );
    assert_eq!(
        refused(&lines.replace("\"status\":\"missing\"", "\"status\":\"passed\"")),
        "line 8 is no record of a plan"
    );
    for edited in [
        lines.replacen("\"weight\":5", "\"weight\":6", 1),
        lines.replace("\"status\":\"missing\"", "\"status\":\"planned\""),
        lines.replace("\"subrosa\":\"0.1.0\"", "\"subrosa\":\"0.1.1\""),
    ] {
        assert_eq!(refused(&edited), "its digest does not match its records");
    }
}

/// Contract: a shard record reads through each line that ends, and skips the records of each other type. A record cut
/// before its end reads with no end. The reader refuses each fault that the doc of `record` lists, and a status that no
/// shard writes. Catches a cut last line that counts, an announced action with no end that covers, and a field that the
/// writer and the reader name in two ways. Oracle: the writers of a shard, and the records of a build of two actions,
/// by hand.
#[test]
fn a_shard_record_reads_through_its_complete_lines_and_refuses_each_fault() {
    let plan = plan();
    let item = &plan.items[0];
    let result = B3::of(b"result");
    let actions = "{\"type\":\"actions\",\"operation\":\"op\",\"generation\":1,\"crates\":[\"util\",\"app\"]}\n";
    let end = |action: u32| {
        format!(
            "{{\"type\":\"event\",\"operation\":\"op\",\"generation\":1,\"sequence\":{action},\"event\":\"end\",\
             \"action\":{action},\"attempt\":1,\"crate\":\"util\",\"reason\":\"ran\",\"duration\":5}}\n"
        )
    };
    let start = "{\"type\":\"event\",\"operation\":\"op\",\"generation\":1,\"sequence\":0,\"event\":\"start\",\
                 \"action\":1,\"attempt\":1,\"crate\":\"app\"}\n";
    let head = format!(
        "{}{actions}{start}{}",
        super::shard(&plan, 1, Some("s390x-unknown-linux-gnu")),
        end(0)
    );
    let tail = format!("{}{}", super::item_end(item, ("ran", 9), &[result]), super::end(2));
    let whole = format!("{head}{}{{\"type\":\"build\"}}\n{tail}", end(1));
    let shard_record = |text: &str| super::record(text.as_bytes());
    let mut wanted = super::Record {
        plan: plan.digest(),
        shard: 1,
        shards: 2,
        head: plan.head.clone(),
        overlay: plan.overlay,
        toolchain: plan.toolchain,
        host: Some("s390x-unknown-linux-gnu".to_owned()),
        ends: vec![super::ItemEnd {
            item: item.id(),
            status: "ran".to_owned(),
            weight: 9,
            results: vec![result],
        }],
        items: Some(2),
        incomplete: Vec::new(),
    };
    assert_eq!(shard_record(&whole), Ok(wanted.clone()));
    wanted.items = None;
    assert_eq!(shard_record(whole.strip_suffix('\n').unwrap()), Ok(wanted.clone()));
    wanted.items = Some(2);
    wanted.incomplete = vec!["app".to_owned()];
    assert_eq!(shard_record(&format!("{head}{tail}")), Ok(wanted.clone()));
    assert_eq!(shard_record(&format!("{head}{}{}{tail}", end(1), end(1))), Ok(wanted));
    let refused = |text: &str| shard_record(text).unwrap_err();
    assert_eq!(refused(&tail), "it holds no `shard` record");
    assert_eq!(
        refused(&whole.replacen("\"version\":2", "\"version\":1", 1)),
        "it is of version 1, and this subrosa reads version 2"
    );
    assert_eq!(refused(&format!("{whole}{head}")), "line 9 is a second `shard` record");
    assert_eq!(
        refused(&format!("{whole}{}", super::end(2))),
        "line 9 is a second `shard-end` record"
    );
    assert_eq!(
        refused(&whole.replacen("\"shards\":2", "\"shards\":2,\"extra\":1", 1)),
        "line 1 is no record of a shard"
    );
    assert_eq!(
        refused(&whole.replace("\"status\":\"ran\"", "\"status\":\"passed\"")),
        "line 7 is no record of a shard"
    );
    assert_eq!(
        refused(&format!("{whole}{}", end(2))),
        "line 9 names an action that no `actions` record announces"
    );
}
