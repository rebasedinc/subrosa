use super::{inputs::Env, *};

async fn load(
    runtime: &rt::Context,
    bytes: rt::Bytes,
    build: &str,
    kinds: &[Kind],
    env: FastMap<String, String>,
) -> Result<Engine, Discard> {
    let size = bytes.len() as u64;
    Engine::load(runtime, std::io::Cursor::new(bytes), size, build, kinds, env.into()).await
}

/// `Sum(i)`: the number in `v<i>`, plus `Sum(j)` when `d<i>` names an
/// earlier `j`. Which sums it reads depends on the environment.
struct Sum;

impl Query for Sum {
    const NAME: &'static str = "test-Sum";
    type Key = u64;
    type Value = u64;

    async fn compute(cx: &mut Cx<'_>, i: &u64) -> Result<u64, Failure> {
        let number = |text: &Option<String>| text.as_deref().and_then(|text| text.parse::<u64>().ok());
        let value = number(&*cx.get::<Env>(&format!("v{i}")).await?).unwrap_or(0);
        let below = number(&*cx.get::<Env>(&format!("d{i}")).await?).filter(|j| j < i);
        Ok(match below {
            Some(j) => value + *cx.get::<Sum>(&j).await?,
            None => value,
        })
    }
}

/// `Parity(i)`: whether `Sum(i)` is odd, which changes less often than the
/// sum, so its readers exercise early cutoff.
struct Parity;

impl Query for Parity {
    const NAME: &'static str = "test-Parity";
    type Key = u64;
    type Value = bool;

    async fn compute(cx: &mut Cx<'_>, i: &u64) -> Result<bool, Failure> {
        Ok(*cx.get::<Sum>(i).await? % 2 == 1)
    }
}

/// `Odd`: the indices below `n` whose sum is odd.
struct Odd;

impl Query for Odd {
    const NAME: &'static str = "test-Odd";
    type Key = u64;
    type Value = Vec<u64>;

    async fn compute(cx: &mut Cx<'_>, _: &u64) -> Result<Vec<u64>, Failure> {
        let n = cx
            .get::<Env>(&"n".to_owned())
            .await?
            .as_deref()
            .map_or(0, |n| n.parse().unwrap_or(0));
        let mut odd = Vec::new();
        for i in 0..n {
            if *cx.get::<Parity>(&i).await? {
                odd.push(i);
            }
        }
        Ok(odd)
    }
}

/// `Twice(i)`: twice `Sum(i)`, which it lowers into its own value.
struct Twice;

impl Query for Twice {
    const NAME: &'static str = "test-Twice";
    type Key = u64;
    type Value = u64;

    async fn compute(cx: &mut Cx<'_>, i: &u64) -> Result<u64, Failure> {
        Ok(2 * *cx.lower::<Sum>(i).await?)
    }
}

/// `Loop(i)`: reads itself.
struct Loop;

impl Query for Loop {
    const NAME: &'static str = "test-Loop";
    type Key = u64;
    type Value = u64;

    async fn compute(cx: &mut Cx<'_>, i: &u64) -> Result<u64, Failure> {
        cx.get::<Loop>(i).await.map(|value| *value)
    }
}

const KINDS: &[Kind] = &[
    Kind::of::<Env>(),
    Kind::of::<Sum>(),
    Kind::of::<Parity>(),
    Kind::of::<Odd>(),
    Kind::of::<Twice>(),
];

fn env(pairs: &[(&str, &str)]) -> FastMap<String, String> {
    pairs.iter().map(|&(k, v)| (k.to_owned(), v.to_owned())).collect()
}

/// The derived nodes `engine` computed this run, as `Kind(key)`.
fn recomputed(engine: &Engine) -> Vec<String> {
    let computed = &engine.work().computed;
    computed
        .iter()
        .filter(|&&id| !engine.is_input(id))
        .map(|&id| engine.describe(id))
        .collect()
}

/// Contract: a save holds only the facts of the kinds that its load takes, and each fact that reads only such facts.
/// So a state never names a kind that its load does not know, also for a new query that no kind table names. That
/// query computes its facts again in the next run, and each other fact stays. Catches a save of a kind that no kind
/// table names: each later load of the state then fails, so each command computes each fact again, and a sweep reads
/// no state and demotes no root (the runs of a bundle and the lowering of a trial met it). Oracle: by hand, `Twice`
/// reads `Sum`, and the kind table names `Sum` alone.
#[test]
fn a_save_holds_only_the_kinds_that_its_load_takes() {
    rt::Runtime::new().unwrap().run(async |runtime| {
        let vars = env(&[("v0", "3")]);
        let mut engine = Engine::new(runtime, vars.clone().into());
        assert_eq!(*engine.get::<Twice>(runtime, &0).await.unwrap(), 6);
        let known = &[Kind::of::<Env>(), Kind::of::<Sum>()];
        let saved = engine.save(runtime, "test", 1, known).await.unwrap();
        let mut engine = load(runtime, saved, "test", known, vars).await.unwrap();
        assert_eq!(*engine.get::<Twice>(runtime, &0).await.unwrap(), 6);
        assert_eq!(recomputed(&engine), ["test-Twice(0)"]);
    });
}

/// `Final(i)`: `Sum(i)`, which each save keeps.
struct Final;

impl Query for Final {
    const NAME: &'static str = "test-Final";
    const KEPT: bool = true;
    type Key = u64;
    type Value = u64;

    async fn compute(cx: &mut Cx<'_>, i: &u64) -> Result<u64, Failure> {
        cx.get::<Sum>(i).await.map(|value| *value)
    }
}

/// Contract: a request that no run reads in [`WINDOW`] revisions leaves the state, except the records of a query that
/// keeps them, with each record that they read. A sweep of CI expires those too, and each fact that a run read in the
/// window stays. Catches a store of CI that holds the outputs of a command which the jobs stopped running a year ago,
/// and a sweep that removes the outputs of a command which each job runs. Oracle: by hand, the first revision reads
/// the final value 0 and the sum 1, and each later one reads only the final value 2.
#[test]
fn a_request_that_no_run_reads_in_the_window_expires() {
    let kinds = &[Kind::of::<Env>(), Kind::of::<Sum>(), Kind::of::<Final>()];
    rt::Runtime::new().unwrap().run(async |runtime| {
        let vars = env(&[("v0", "3"), ("v1", "5"), ("v2", "7")]);
        let mut engine = Engine::new(runtime, vars.clone().into());
        engine.get::<Final>(runtime, &0).await.unwrap();
        engine.get::<Sum>(runtime, &1).await.unwrap();
        for generation in 1..=u64::from(WINDOW) + 1 {
            engine.get::<Final>(runtime, &2).await.unwrap();
            let saved = engine.save(runtime, "test", generation, kinds).await.unwrap();
            engine = load(runtime, saved, "test", kinds, vars.clone()).await.unwrap();
        }
        assert_eq!((engine.keys::<Final>(), engine.keys::<Sum>()), (vec![2, 0], vec![2, 0]));
        engine.expire();
        assert_eq!((engine.keys::<Final>(), engine.keys::<Sum>()), (vec![2], vec![2]));
    });
}

/// Contract (differential test): the engine is saved and loaded after
/// each edit. After any sequence of edits, a fact from this engine equals the
/// same fact computed from nothing. Catches a dependency that is not recorded
/// or not verified again, and a cutoff that keeps a changed value. Also catches
/// a dependency list numbered wrongly on save, and a stored value read back
/// wrong. Oracle: a new engine over the same environment.
#[test]
fn incremental_results_equal_a_clean_evaluation_after_random_edits() {
    rt::Runtime::new().unwrap().run(async |runtime| {
        // xorshift64: a fixed sequence on every machine.
        let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
        let mut random = |bound: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % bound
        };
        let mut vars = env(&[("n", "16")]);
        let mut saved: Option<rt::Bytes> = None;
        for generation in 0..300 {
            for _ in 0..=random(3) {
                let i = random(20);
                let (name, value) = match random(4) {
                    0 => (format!("v{i}"), random(5).to_string()),
                    1 => (format!("d{i}"), random(20).to_string()),
                    2 => (format!("d{i}"), "none".to_owned()),
                    _ => ("n".to_owned(), random(20).to_string()),
                };
                vars.insert(name, value);
            }
            let mut incremental = match saved.take() {
                Some(bytes) => load(runtime, bytes, "test", KINDS, vars.clone())
                    .await
                    .expect("own state file"),
                None => Engine::new(runtime, vars.clone().into()),
            };
            let mut clean = Engine::new(runtime, vars.clone().into());
            assert_eq!(
                incremental.get::<Odd>(runtime, &0).await.unwrap(),
                clean.get::<Odd>(runtime, &0).await.unwrap(),
                "generation {generation}"
            );
            for i in 0..20 {
                assert_eq!(
                    incremental.get::<Sum>(runtime, &i).await.unwrap(),
                    clean.get::<Sum>(runtime, &i).await.unwrap()
                );
            }
            saved = Some(incremental.save(runtime, "test", generation, KINDS).await.unwrap());
        }
    });
}

/// Contract: an edit computes again exactly the facts that read what changed. A
/// fact whose new value equals its old value stops the change there (early
/// cutoff), also across a save and load. Catches green nodes computed again, an
/// unchanged fingerprint sent on, and `changed_at` lost on save. Oracle: the
/// dependency graph, traced by hand. `v0` feeds `Sum(0)`, `Sum(1)` reads it,
/// and both sums stay odd.
#[test]
fn an_edit_recomputes_only_what_read_it_and_stops_at_unchanged_values() {
    rt::Runtime::new().unwrap().run(async |runtime| {
        let before = env(&[("n", "2"), ("v0", "1"), ("v1", "2"), ("d1", "0")]);
        let mut engine = Engine::new(runtime, before.into());
        assert_eq!(*engine.get::<Odd>(runtime, &0).await.unwrap(), [0, 1]);
        let saved = engine.save(runtime, "test", 1, KINDS).await.unwrap();

        let after = env(&[("n", "2"), ("v0", "3"), ("v1", "2"), ("d1", "0")]);
        let mut engine = load(runtime, saved, "test", KINDS, after).await.unwrap();
        assert_eq!(*engine.get::<Odd>(runtime, &0).await.unwrap(), [0, 1]);
        assert_eq!(*engine.get::<Sum>(runtime, &1).await.unwrap(), 5);
        assert_eq!(
            recomputed(&engine),
            ["test-Sum(0)", "test-Parity(0)", "test-Sum(1)", "test-Parity(1)"]
        );

        let mut engine = load(
            runtime,
            engine.save(runtime, "test", 2, KINDS).await.unwrap(),
            "test",
            KINDS,
            env(&[("n", "2"), ("v0", "3"), ("v1", "2"), ("d1", "0")]),
        )
        .await
        .unwrap();
        assert_eq!(*engine.get::<Odd>(runtime, &0).await.unwrap(), [0, 1]);
        assert_eq!(recomputed(&engine), Vec::<String>::new());
    });
}

/// Contract (format version 34): a save writes these exact bytes, with the boot of the
/// host in its header. This is true for values computed in the run, values decoded from the loaded file, and values
/// never read from it. It is also true for a value past the 64 KiB inline limit, and for a value that a reader lowered.
/// A later reader decodes a lowered value without a computation. Catches a layout change that still loads its own
/// output, such as keys without shared prefixes. The same version would then name two layouts. Also catches a
/// lowered value saved from a wrong buffer, or computed again. Oracle: the layout table in
/// `format::state`, applied by hand to the graph of `Odd(0)`, one large input, and `Twice(1)`.
#[test]
fn a_save_writes_the_version_34_layout() {
    rt::Runtime::new().unwrap().run(async |runtime| {
        let large = "x".repeat(64 * 1024);
        // Five kind names in order of first use, then twelve records. Records hold kind, key prefix shared with the
        // previous same-kind key, remaining key bytes, and `changed_at`. Then come verification revision delta (0),
        // no stamp, dependencies, and value.
        let body = [
            &b"\x05\x08test-Odd\x03Env\x0btest-Parity\x08test-Sum\x0atest-Twice\x0c"[..],
            b"\x00\x00\x0a\x08test-Odd\x00\x01\x00\x00\x03\x01\x02\x06\x03\x02\x00\x01", // Odd(0) = [0, 1]
            b"\x01\x00\x06\x03Env\x01n\x01\x00\x00\x00\x03\x01\x012",                    // Env("n") = Some("2")
            b"\x02\x00\x0d\x0btest-Parity\x00\x01\x00\x00\x01\x03\x01\x01",              // Parity(0) = true
            b"\x03\x00\x0a\x08test-Sum\x00\x01\x00\x00\x02\x04\x05\x01\x01",             // Sum(0) = 1
            b"\x01\x04\x03\x02v0\x01\x00\x00\x00\x03\x01\x011",                          // Env("v0") = Some("1")
            b"\x01\x05\x02d0\x01\x00\x00\x00\x01\x00",                                   // Env("d0") = None
            b"\x02\x0c\x01\x01\x01\x00\x00\x01\x07\x01\x01",                             // Parity(1) = true
            b"\x03\x09\x01\x01\x01\x00\x00\x03\x08\x09\x03\x01\x03",                     // Sum(1) = 3
            b"\x01\x05\x02v1\x01\x00\x00\x00\x03\x01\x012",                              // Env("v1") = Some("2")
            b"\x01\x05\x02d1\x01\x00\x00\x00\x03\x01\x010",                              // Env("d1") = Some("0")
            // Env("large") = Some(large): 65,540 value bytes, with 65,536 bytes of text.
            b"\x01\x04\x06\x05large\x01\x00\x00\x00\x84\x80\x04\x01\x80\x80\x04",
            large.as_bytes(),
            b"\x04\x00\x0c\x0atest-Twice\x01\x01\x00\x00\x01\x07\x01\x06", // Twice(1) = 6, which lowers Sum(1)
        ]
        .concat();
        let file = |generation: u8, revision: u8| {
            let boot = crate::sys::fs::boot().unwrap_or_default();
            [
                &b"sr-state\x22\x04test"[..],
                &[u8::try_from(boot.len()).unwrap()],
                boot.as_bytes(),
                &[generation, revision],
                &crate::model::hash::checksum(&body).to_le_bytes()[..],
                &body[..],
            ]
            .concat()
        };
        let key = "large".to_owned();
        let mut vars = env(&[("n", "2"), ("v0", "1"), ("v1", "2"), ("d1", "0")]);
        vars.insert(key.clone(), large.clone());
        let mut engine = Engine::new(runtime, vars.clone().into());
        assert_eq!(*engine.get::<Odd>(runtime, &0).await.unwrap(), [0, 1]);
        assert_eq!(*engine.get::<Env>(runtime, &key).await.unwrap(), Some(large.clone()));
        assert_eq!(*engine.get::<Twice>(runtime, &1).await.unwrap(), 6);
        let saved = engine.save(runtime, "test", 1, KINDS).await.unwrap();
        assert_eq!(*saved, file(1, 1));
        let computed = engine.work().computed.len();
        assert_eq!(*engine.get::<Sum>(runtime, &1).await.unwrap(), 3);
        assert_eq!(engine.work().computed.len(), computed, "a lowered value decodes again");
        // The inputs compute again. `Odd(0)` is decoded, and the sums and parities stay stored.
        let mut engine = load(runtime, saved, "test", KINDS, vars).await.unwrap();
        assert_eq!(*engine.get::<Odd>(runtime, &0).await.unwrap(), [0, 1]);
        assert_eq!(*engine.get::<Env>(runtime, &key).await.unwrap(), Some(large));
        assert_eq!(*engine.get::<Twice>(runtime, &1).await.unwrap(), 6);
        assert_eq!(*engine.save(runtime, "test", 2, KINDS).await.unwrap(), file(2, 2));
    });
}

/// Contract: a query that reads itself fails with SR9002 instead of
/// recursing forever. Catches a missing or cleared in-progress mark.
/// Oracle: the code table (`cli/surface/codes.rs`).
#[test]
fn a_query_that_reads_itself_is_ts9002() {
    rt::Runtime::new().unwrap().run(async |runtime| {
        let failure = Engine::new(runtime, Default::default())
            .get::<Loop>(runtime, &7)
            .await
            .unwrap_err();
        assert_eq!(failure[0].code, "SR9002");
        assert_eq!(failure[0].message, "`test-Loop(7)` depends on itself");
    });
}

/// The digest that a package receipt uses for the bytes of its file.
struct ReceiptDigest;

impl Query for ReceiptDigest {
    const NAME: &'static str = "test-ReceiptDigest";
    type Key = PathBuf;
    type Value = Option<B3>;

    async fn compute(cx: &mut Cx<'_>, path: &PathBuf) -> Result<Self::Value, Failure> {
        Ok(cx.take_hashed(path).await?.map(|(digest, _)| digest))
    }
}

/// Contract (overview §4.2): a file whose stamp matches and is not racy is trusted without a read. A file that
/// changed within the timestamp granularity of its stamp is read again. An edit in that window can leave every stat
/// field the same. An edited file is read again, and the next run trusts its new stamp. On Unix, a file of another
/// inode with the same size and times is read again. A later byte read sees a change. A package receipt rejects it with SR5032.
/// A build shares the digest of a source it read for planning only while the stamp proves the file stayed unchanged.
/// Catches a second read for the action key and reuse after an edit between planning and execution.
/// A missing file is trusted to be missing while a stat
/// finds nothing, and read again once it exists. Catches repeated file reads, a lost racy-timestamp rule, stale stamps
/// after reads, and a stamp that ignores the identity of its file. Also catches repeated missing-file reads and missed
/// file creation. Oracle: the rule, with modification times set by hand to an hour back, to 59 minutes back, and to
/// now, and a planted stamp with another inode. A replaced file always takes a new change time, so only a planted
/// stamp differs in the inode alone.
#[test]
fn stamps_skip_reads_unless_racy() {
    rt::Runtime::new().unwrap().run(async |runtime| {
        let kinds = &[Kind::of::<inputs::FileDigest>()];
        let path = std::env::temp_dir().join(format!("sr-stamp-{}", std::process::id()));
        let write = |contents: &str, modified: std::time::SystemTime| {
            std::fs::write(&path, contents).unwrap();
            let file = std::fs::File::options().write(true).open(&path).unwrap();
            file.set_modified(modified).unwrap();
        };
        let first = async || {
            let mut engine = Engine::new(runtime, Default::default());
            engine.get::<inputs::FileDigest>(runtime, &path).await.unwrap();
            engine
        };
        let action = async |mut engine: Engine, contents: &[u8], reads: u64| {
            let digest = engine.get::<inputs::Digest>(runtime, &path).await.unwrap();
            assert_eq!((*digest, engine.work().counts.read()), (Some(B3::of(contents)), reads));
        };
        // Saves and loads `engine`, then reads the file. Returns the loaded engine, its count of reads, and
        // whether it ran the input again.
        let next = async |engine: Engine, contents: Option<&[u8]>| {
            let saved = engine.save(runtime, "test", 1, kinds).await.unwrap();
            let mut next = load(runtime, saved, "test", kinds, FastMap::default()).await.unwrap();
            let digest = next.get::<inputs::FileDigest>(runtime, &path).await.unwrap();
            assert_eq!(*digest, contents.map(B3::of));
            let reads = next.work().counts.read();
            let reran = !next.work().computed.is_empty();
            (next, reads, reran)
        };
        let now = std::time::SystemTime::now();
        let hour_ago = now - std::time::Duration::from_secs(3600);
        write("contents", hour_ago);
        action(first().await, b"contents", 1).await;
        let (mut engine, reads, _) = next(first().await, Some(b"contents")).await;
        assert_eq!(reads, 0, "an old, unchanged file is not read");
        let planned = first().await;
        write("edited", hour_ago + std::time::Duration::from_secs(60));
        action(planned, b"edited", 2).await;
        let bytes = engine.read(runtime, &path).await.unwrap().unwrap();
        assert_eq!(&bytes[..], b"edited");
        let changed = engine.get::<ReceiptDigest>(runtime, &path).await.unwrap_err();
        assert_eq!(changed[0].code, "SR5032");
        assert_eq!(
            changed[0].message,
            format!("`{}` changed while subrosa used it", path.display())
        );
        let (engine, reads, _) = next(engine, Some(b"edited")).await;
        assert_eq!(reads, 1, "an edited file is read again");
        let (engine, reads, _) = next(engine, Some(b"edited")).await;
        assert_eq!(reads, 0, "the stamp of the second read is trusted");
        #[cfg(unix)]
        let engine = {
            let saved = engine.save(runtime, "test", 1, kinds).await.unwrap();
            let mut other = load(runtime, saved, "test", kinds, FastMap::default()).await.unwrap();
            let mut metadata = runtime.metadata(path.clone()).await.1.unwrap();
            metadata.tuple.1 += 1;
            let row = other.records[NodeId::from_raw(0)].stamp.unwrap();
            other.stamps[row] = inputs::Stamp::of(&metadata).at(inputs::now());
            let (engine, reads, _) = next(other, Some(b"edited")).await;
            assert_eq!(reads, 1, "a file of another identity is read again");
            engine
        };
        std::fs::remove_file(&path).unwrap();
        let (engine, _, reran) = next(engine, None).await;
        assert!(reran, "a removed file is looked for again");
        let (engine, _, reran) = next(engine, None).await;
        assert!(!reran, "a file that is still missing is not looked for again");
        write("contents", hour_ago);
        let (_, reads, _) = next(engine, Some(b"contents")).await;
        assert_eq!(reads, 1, "a created file is read");
        write("contents", now);
        action(first().await, b"contents", 2).await;
        let (_, reads, _) = next(first().await, Some(b"contents")).await;
        assert_eq!(reads, 1, "a racy file is read again");
        std::fs::remove_file(&path).unwrap();
    });
}

/// A direct save needs one read through execution and the next command on this boot.
/// Compiler inputs outside planning must also avoid a second read after a fresh checkout.
/// A restart or a read on the write tick cannot exclude a second edit.
/// A replacement with equal size and modification time must give its new digest and stop publication.
#[test]
fn a_fresh_save_can_share_its_digest_only_after_the_write_tick() {
    rt::Runtime::new().unwrap().run(async |runtime| {
        let scratch = crate::scratch::Scratch::new("fresh-save").unwrap();
        let path = scratch.join("lib.rs");
        std::fs::write(&path, "one").unwrap();
        let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
        let (_, _, _, written, changed, _) = runtime.metadata(path.clone()).await.1.unwrap().tuple;
        let verify = async |mut engine: Engine, bytes: &[u8], reads| {
            let digest = engine.get::<inputs::FileDigest>(runtime, &path).await.unwrap();
            assert_eq!((*digest, engine.work().counts.read()), (Some(B3::of(bytes)), reads));
            assert_eq!(
                engine.work().computed.is_empty(),
                reads == 0,
                "report only actual reads"
            );
            engine
        };
        let plan = async |start| {
            let mut engine = Engine::new(runtime, Default::default());
            engine.started = start;
            verify(engine, b"one", 1).await
        };
        let action = async |mut engine: Engine, bytes: &[u8], reads| {
            let digest = engine.get::<inputs::Digest>(runtime, &path).await.unwrap();
            assert_eq!((*digest, engine.work().counts.read()), (Some(B3::of(bytes)), reads));
            engine
        };
        let kinds = &[Kind::of::<inputs::FileDigest>(), Kind::of::<inputs::Digest>()];
        let reload = async |engine: Engine| {
            let saved = engine.save(runtime, "test", 1, kinds).await.unwrap();
            let mut next = load(runtime, saved, "test", kinds, FastMap::default()).await.unwrap();
            next.started = changed + 2;
            next
        };
        action(plan(changed).await, b"one", 2).await;
        verify(reload(plan(changed).await).await, b"one", 1).await;
        // Distinct times or whole seconds require another check of the bytes before and after execution.
        let (reads, extra) = if written == changed && changed % 1_000_000_000 != 0 {
            (1, 0)
        } else {
            (2, 1)
        };
        let mut saved = action(plan(changed + 1).await, b"one", reads).await;
        let dir = scratch.to_path_buf();
        saved.get::<inputs::Tree>(runtime, &(dir.clone(), true)).await.unwrap();
        let before = saved.work().counts.read();
        let moved = saved.get::<Drifts>(runtime, &(vec![dir], changed + 1)).await.unwrap();
        assert_eq!((*moved, saved.work().counts.read() - before), (false, extra));
        let planned = plan(changed + 1).await;
        let mut restarted = reload(plan(changed + 1).await).await;
        restarted.boot.clear();
        verify(restarted, b"one", 1).await;
        // A command that saves an unchecked record cannot vouch for the boot of the original read.
        let unchecked = reload(plan(changed + 1).await).await;
        verify(reload(unchecked).await, b"one", 1).await;
        let earlier = reload(plan(changed + 1).await).await;
        let expected = if crate::sys::fs::boot().is_some() { extra } else { 1 };
        let next = verify(reload(plan(changed + 1).await).await, b"one", expected).await;
        action(next, b"one", expected + extra).await;
        let module = async || {
            let mut engine = Engine::new(runtime, Default::default());
            engine.started = changed + 1;
            reload(action(engine, b"one", 1).await).await
        };
        action(module().await, b"one", expected).await;
        let mut restarted = module().await;
        restarted.boot.clear();
        action(restarted, b"one", 1).await;
        let compiled = module().await;
        let other = scratch.join("replacement");
        std::fs::write(&other, "two").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&other)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        std::fs::rename(other, &path).unwrap();
        verify(earlier, b"two", 1).await;
        action(compiled, b"two", 1).await;
        let mut engine = action(planned, b"two", 2).await;
        assert_eq!(engine.drifted(runtime).await.unwrap(), Some(path));
    });
}

/// Contract: each verification revision resolves canonical names, including final drift and a reload.
/// Equal hard-link metadata must not preserve a stale name after a path component changes.
/// Unchanged validation leaves state clean. Catches stamp-only reuse, missing drift checks, and needless state publication.
/// Absent paths and broken intermediate links return no canonical name.
/// Oracle: the named hard links and fresh host canonicalization.
#[test]
fn real_paths_follow_retargeted_components_with_equal_metadata() {
    rt::Runtime::new().unwrap().run(async |runtime| {
        let scratch = crate::scratch::Scratch::new("real-path").unwrap();
        let dir = crate::sys::fs::plain(std::fs::canonicalize(&*scratch).unwrap());
        let (first, second, via) = (dir.join("first"), dir.join("second"), dir.join("via"));
        std::fs::create_dir(&first).unwrap();
        std::fs::create_dir(&second).unwrap();
        std::fs::write(first.join("file"), "contents").unwrap();
        std::fs::hard_link(first.join("file"), second.join("file")).unwrap();
        std::fs::File::options()
            .write(true)
            .open(first.join("file"))
            .unwrap()
            .set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(3600))
            .unwrap();
        crate::sys::fs::relink(&first, &via, true).unwrap();
        let path = via.join("file");
        let metadata = runtime.metadata(path.clone()).await.1.unwrap();
        assert!(!inputs::Stamp::of(&metadata).at(inputs::now()).racy());
        let kinds = &[Kind::of::<inputs::RealPath>()];
        let mut engine = Engine::new(runtime, Default::default());
        assert_eq!(
            *engine.get::<inputs::RealPath>(runtime, &path).await.unwrap(),
            Some(first.join("file"))
        );
        let saved = engine.save(runtime, "test", 1, kinds).await.unwrap();

        crate::sys::fs::relink(&second, &via, false).unwrap();
        assert_eq!(runtime.metadata(path.clone()).await.1.unwrap().tuple, metadata.tuple);
        let expected = second.join("file");
        assert_eq!(crate::sys::fs::plain(std::fs::canonicalize(&path).unwrap()), expected);
        let drifted = engine.drifted(runtime).await.unwrap();
        let warm = engine.get::<inputs::RealPath>(runtime, &path).await.unwrap();
        let mut reloaded = load(runtime, saved, "test", kinds, FastMap::default()).await.unwrap();
        let restored = reloaded.get::<inputs::RealPath>(runtime, &path).await.unwrap();
        assert_eq!(
            (drifted, &*warm, &*restored),
            (Some(path.clone()), &Some(expected.clone()), &Some(expected.clone()))
        );

        let saved = reloaded.save(runtime, "test", 2, kinds).await.unwrap();
        let mut unchanged = load(runtime, saved, "test", kinds, FastMap::default()).await.unwrap();
        assert_eq!(
            *unchanged.get::<inputs::RealPath>(runtime, &path).await.unwrap(),
            Some(expected)
        );
        assert!(!unchanged.work().changed, "unchanged validation leaves state clean");
        assert_eq!(unchanged.drifted(runtime).await.unwrap(), None);
        assert!(!unchanged.work().changed, "unchanged drift leaves state clean");

        let absent = dir.join("absent");
        assert_eq!(
            *unchanged.get::<inputs::RealPath>(runtime, &absent).await.unwrap(),
            None
        );
        crate::sys::fs::relink(&absent, &via, false).unwrap();
        assert_eq!(unchanged.drifted(runtime).await.unwrap(), Some(path.clone()));
        assert_eq!(*unchanged.get::<inputs::RealPath>(runtime, &path).await.unwrap(), None);
    });
}

/// Contract: a reload verifies the value of a directory that a writer replaces, not its stamp. An edit in place of a
/// file in the directory keeps the stat of the directory. Catches a verification that trusts the stamp of an input
/// that must verify its value: the directory then keeps the value from before the edit. Oracle: the value that a new
/// engine computes, which the edit changes.
#[test]
fn a_reload_verifies_the_value_of_a_written_directory() {
    rt::Runtime::new().unwrap().run(async |runtime| {
        let scratch = crate::scratch::Scratch::new("written").unwrap();
        let dir = scratch.join("product");
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("file"), "one").unwrap();
        crate::sys::fs::settle(&dir).unwrap();
        let kinds = &[Kind::of::<inputs::Written<true>>()];
        let mut engine = Engine::new(runtime, Default::default());
        let before = *engine.get::<inputs::Written<true>>(runtime, &dir).await.unwrap();
        let saved = engine.save(runtime, "test", 1, kinds).await.unwrap();
        let stat = runtime.metadata(dir.clone()).await.1.unwrap().tuple;

        std::fs::write(dir.join("file"), "four").unwrap();
        assert_eq!(runtime.metadata(dir.clone()).await.1.unwrap().tuple, stat);
        let fresh = *Engine::new(runtime, Default::default())
            .get::<inputs::Written<true>>(runtime, &dir)
            .await
            .unwrap();
        assert_ne!(fresh, before);
        let mut reloaded = load(runtime, saved, "test", kinds, FastMap::default()).await.unwrap();
        assert_eq!(
            *reloaded.get::<inputs::Written<true>>(runtime, &dir).await.unwrap(),
            fresh
        );
    });
}

/// Contract (`sr import`): a check of the inputs of a run names the first input that changed
/// since the run read it. A file that reads the same is no change, also when its stamp is racy, and so is a file that
/// is still absent. An edit is a change, and so is an absent file that appears. Catches omitted verification, false
/// reports for unchanged content, and missed edits or new files. A derived query must not hide the changed path of
/// its input. Oracle: the edits of the test, by hand.
#[test]
fn a_check_of_the_inputs_names_the_first_that_changed() {
    rt::Runtime::new().unwrap().run(async |runtime| {
        let dir = std::env::temp_dir().join(format!("sr-drifted-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (file, absent) = (dir.join("file"), dir.join("absent"));
        let check = async |derived: bool, edit: &dyn Fn()| {
            std::fs::write(&file, "one").unwrap();
            std::fs::remove_file(&absent).unwrap_or_default();
            let mut engine = Engine::new(runtime, Default::default());
            if derived {
                engine.get::<inputs::Tree>(runtime, &(dir.clone(), true)).await.unwrap();
            }
            engine.read(runtime, &file).await.unwrap();
            engine.read(runtime, &absent).await.unwrap();
            edit();
            engine.drifted(runtime).await.unwrap()
        };
        assert_eq!(check(false, &|| std::fs::write(&file, "one").unwrap()).await, None);
        assert_eq!(
            check(false, &|| std::fs::write(&file, "two").unwrap()).await,
            Some(file.clone())
        );
        assert_eq!(
            check(false, &|| std::fs::write(&absent, "").unwrap()).await,
            Some(absent.clone())
        );
        assert_eq!(check(true, &|| std::fs::write(&file, "one").unwrap()).await, None);
        assert_eq!(
            check(true, &|| std::fs::write(&file, "two").unwrap()).await,
            Some(file.clone())
        );
        std::fs::remove_dir_all(&dir).unwrap();
    });
}

/// Contract: a directory that the run makes is a write of the run, and so is the new listing of the directory that holds
/// it. Catches a build that fails with SR5032 for its own directory, because the write of a file in the directory came
/// first. Oracle: no other writer changes the directory, in each order of the two writes.
#[test]
fn a_directory_that_the_run_makes_is_its_write_in_each_order() {
    rt::Runtime::new().unwrap().run(async |runtime| {
        let scratch = crate::scratch::Scratch::new("made").unwrap();
        let dir = crate::sys::fs::real(&scratch).unwrap();
        let (made, file) = (dir.join("made"), dir.join("made/file"));
        for order in [[&made, &file], [&file, &made]] {
            let mut engine = Engine::new(runtime, Default::default());
            engine.get::<inputs::DirEntries>(runtime, &dir).await.unwrap();
            std::fs::create_dir(&made).unwrap();
            std::fs::write(&file, "one").unwrap();
            order.into_iter().for_each(|path| engine.wrote(path).unwrap());
            assert_eq!(engine.drifted(runtime).await.unwrap(), None);
            std::fs::remove_dir_all(&made).unwrap();
        }
    });
}

/// Contract: another build of a project can make its directory of outputs, with the directories above it, while this run
/// reads the project. The new listing of the root is then no change of another writer. Catches a first build that fails
/// with SR5032 for `.` when an editor and a terminal both start one. The directory of a Cargo project lies three levels
/// below its root. Oracle: no source changes. A new file beside a source is still a change.
#[test]
fn a_directory_of_outputs_that_another_build_makes_changes_no_input() {
    rt::Runtime::new().unwrap().run(async |runtime| {
        let scratch = crate::scratch::Scratch::new("outputs").unwrap();
        let root = crate::sys::fs::real(&scratch).unwrap();
        let (sources, outputs) = (root.join("src"), root.join("target/.subrosa/app"));
        std::fs::create_dir(&sources).unwrap();
        let mut engine = Engine::new(runtime, Default::default());
        engine.root(&root);
        engine.outputs([outputs.clone()]);
        for dir in [&root, &sources] {
            engine.get::<inputs::DirEntries>(runtime, dir).await.unwrap();
        }
        std::fs::create_dir_all(&outputs).unwrap();
        assert_eq!(engine.drifted(runtime).await.unwrap(), None);
        std::fs::write(sources.join("lib.rs"), "").unwrap();
        assert_eq!(engine.drifted(runtime).await.unwrap(), Some(sources));
    });
}

/// Contract: a path above the root counts at its real path, also for a write
/// of the run. A path with no real path, also through its directory, is no write of the run. The run reads a file and
/// writes it, and then another writer removes the directory of the file. Catches a check that finds the write by the
/// text of the path: then the removal is a write of the run, and the command publishes what it read from a file that
/// is gone. Oracle: a path with no real path is no write of the build.
#[test]
fn a_path_above_the_root_with_no_real_path_is_no_write_of_the_run() {
    rt::Runtime::new().unwrap().run(async |runtime| {
        let dir = std::env::temp_dir().join(format!("sr-unreal-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("gone")).unwrap();
        // A traced write counts at its real path.
        let file = crate::sys::fs::real(&dir).unwrap().join("gone/file");
        std::fs::write(&file, "one").unwrap();
        let mut engine = Engine::new(runtime, Default::default());
        engine.read(runtime, &file).await.unwrap();
        engine.wrote(&file).unwrap();
        std::fs::remove_dir_all(dir.join("gone")).unwrap();
        assert_eq!(engine.drifted(runtime).await.unwrap(), Some(file));
        std::fs::remove_dir_all(&dir).unwrap();
    });
}

/// `Checked((path, (start, order, turn), opened))`: what the drift check of a run gives for the file `path`: `None` for
/// no change, and else whether the file moved. The run started at `start`, after the engine computed `order` values. Its
/// open of the file gave the index, the size, the change time, and its own time ([`crate::format::trace::Held`]). Each
/// `turn` is a check of its own.
struct Checked;

impl Query for Checked {
    const NAME: &'static str = "test-Checked";
    type Key = (PathBuf, (i64, u32, u32), Option<((u64, u64), (i64, i64))>);
    type Value = Option<bool>;

    async fn compute(cx: &mut Cx<'_>, (path, (time, order, _), opened): &Self::Key) -> Result<Option<bool>, Failure> {
        let opened = opened.map(|((index, size), (changed, at))| crate::format::trace::Held {
            index,
            size,
            changed,
            at,
        });
        let start = Moment {
            time: *time,
            order: *order,
        };
        let found = cx
            .changed::<inputs::Digest>([(path, opened)], (start, &inputs::Writes::default()))
            .await?;
        Ok(found.map(|(_, moved)| moved))
    }
}

/// Contract (`Cx::changed`): a compile keys the text that the engine read before the compile started. Another program
/// can write a second text and restore the first one while rustc runs, so equal text at the end proves nothing. A write
/// of the file after the start is a change, also of the same text. A change time that moves alone comes from a link too,
/// so it keeps no result and stops no build. An open of the file as the engine held it proves the text, and an open of
/// another file proves another one. Catches a result with the second text that each later build takes for the first one.
/// Oracle: the rule by hand, with the stat of the file.
#[test]
fn a_file_that_another_program_writes_during_a_run_proves_no_text() {
    rt::Runtime::new().unwrap().run(async |runtime| {
        let scratch = crate::scratch::Scratch::new("swapped").unwrap();
        let file = scratch.join("file");
        let hour = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        // Writes the text of the file again, with its old modification time when `restored` holds.
        let write = |restored: bool| {
            std::fs::write(&file, "one").unwrap();
            let opened = std::fs::File::options().write(true).open(&file).unwrap();
            restored.then(|| opened.set_modified(hour).unwrap());
        };
        let stat = async || runtime.metadata(file.clone()).await.1.unwrap().tuple;
        write(true);
        let mut engine = Engine::new(runtime, Default::default());
        engine.get::<inputs::Digest>(runtime, &file).await.unwrap();
        let (_, index, size, _, start, _) = stat().await;
        let as_held = ((index, size), (start, start));
        let turn = std::cell::Cell::new(0);
        let check = async |engine: &mut Engine, opened| {
            turn.set(turn.get() + 1);
            let key = (file.clone(), (start, u32::MAX, turn.get()), opened);
            *engine.get::<Checked>(runtime, &key).await.unwrap()
        };
        assert_eq!(check(&mut engine, None).await, None, "nothing wrote the file");
        while stat().await.4 == start {
            write(true);
        }
        assert_eq!(
            check(&mut engine, None).await,
            Some(false),
            "the change time moved alone"
        );
        write(false);
        assert_eq!(check(&mut engine, None).await, Some(true), "a write of the same text");
        assert_eq!(
            check(&mut engine, Some(as_held)).await,
            None,
            "an open of the held file"
        );
        let other = ((index + 1, size), (start, start));
        assert_eq!(
            check(&mut engine, Some(other)).await,
            Some(true),
            "an open of another file"
        );
    });
}

/// Contract (`Cx::changed`): a file that keying did not read, and that changed after the start of its run, shows no
/// change when the run opened it after that change. Its new stat then has the file index, the size, and the change
/// time of the open, and that change time comes before the open. An open in the tick of the change, another file,
/// another size, and another change time each keep the check against the start, which shows the change. Catches the
/// false SR5032 for a file that another process wrote after the start of a run and before its read, as MSBuild loads a
/// native image that NGen just wrote. Also catches a rule that takes the identity of another file, or one with no time
/// bound, for proof. Oracle: the rule by hand, with the stat of the file and times set around its change time.
#[test]
fn a_file_that_the_run_opened_after_its_last_change_shows_no_change() {
    rt::Runtime::new().unwrap().run(async |runtime| {
        let scratch = crate::scratch::Scratch::new("opened").unwrap();
        let file = scratch.join("file");
        std::fs::write(&file, "one").unwrap();
        let (_, index, size, _, changed, _) = runtime.metadata(file.clone()).await.1.unwrap().tuple;
        let mut engine = Engine::new(runtime, Default::default());
        engine.get::<inputs::Digest>(runtime, &file).await.unwrap();
        // The run started one hour before the change, so the check against the start shows the change.
        let start = changed - 3_600_000_000_000;
        // An open 3 s after the change comes after it on each file system (`RACY_NS`).
        let after = changed + 3_000_000_000;
        let shows = async |engine: &mut Engine, held: ((u64, u64), (i64, i64))| {
            let key = (file.clone(), (start, 0, 0), Some(held));
            engine.get::<Checked>(runtime, &key).await.unwrap().is_some()
        };
        assert!(
            !shows(&mut engine, ((index, size), (changed, after))).await,
            "an open after the change shows a change"
        );
        for (held, case) in [
            (((index, size), (changed, changed)), "an open in the tick of the change"),
            (((index + 1, size), (changed, after)), "another file"),
            (((index, size + 1), (changed, after)), "another size"),
            (((index, size), (changed - 1, after)), "another change time"),
        ] {
            assert!(shows(&mut engine, held).await, "{case} shows no change");
        }
    });
}

/// `Drifts((dirs, start))`: whether the drift check of a run that started at `start` shows a change of a tree of `dirs`.
struct Drifts;

impl Query for Drifts {
    const NAME: &'static str = "test-Drifts";
    type Key = (Vec<PathBuf>, i64);
    type Value = bool;

    async fn compute(cx: &mut Cx<'_>, (dirs, start): &(Vec<PathBuf>, i64)) -> Result<bool, Failure> {
        let trees: Vec<(PathBuf, bool)> = dirs.iter().map(|dir| (dir.clone(), true)).collect();
        Ok(cx
            .changed::<inputs::Tree>(
                trees.iter().map(|tree| (tree, None)),
                (
                    Moment {
                        time: *start,
                        order: u32::MAX,
                    },
                    &inputs::Writes::default(),
                ),
            )
            .await?
            .is_some())
    }
}

/// Contract (`Cx::changed`): the drift check of a run stats each input under its keys once. The trees `a` and `a/b`
/// share the listing of `a/b` and the file `a/b/f`. Catches a walk with no visited set, which stats them for each
/// tree: 5 stats. Oracle: the inputs of the two trees, counted by hand: the listings of `a` and `a/b`, and `a/b/f`.
#[test]
fn a_drift_check_stats_an_input_of_two_trees_once() {
    rt::Runtime::new().unwrap().run(async |runtime| {
        let scratch = crate::scratch::Scratch::new("shared-tree").unwrap();
        let below = scratch.join("a").join("b");
        std::fs::create_dir_all(&below).unwrap();
        std::fs::write(below.join("f"), "f").unwrap();
        let dirs = vec![scratch.join("a"), below];
        let (mut engine, counts) = (Engine::new(runtime, Default::default()), Arc::new(Counts::default()));
        engine.count_into(Arc::clone(&counts));
        for dir in &dirs {
            engine.get::<inputs::Tree>(runtime, &(dir.clone(), true)).await.unwrap();
        }
        let before = counts.statted();
        engine.get::<Drifts>(runtime, &(dirs, 0)).await.unwrap();
        assert_eq!(counts.statted() - before, 3);
    });
}

/// An interrupted metadata read must leave every input in the next check.
/// Catch a lost revision that hides an edit after the editor cancels a request.
#[test]
fn a_cancelled_metadata_read_keeps_the_full_set_of_inputs() {
    let scratch = crate::scratch::Scratch::new("cancel-stat").unwrap();
    let dir = scratch.join("src");
    std::fs::create_dir(&dir).unwrap();
    for index in 0..=rt::BATCH {
        std::fs::write(dir.join(index.to_string()), "first").unwrap();
    }
    rt::Runtime::new().unwrap().run(async |runtime| {
        let mut engine = Engine::new(runtime, Default::default());
        engine
            .get::<inputs::Tree>(runtime, &(dir.clone(), false))
            .await
            .unwrap();

        // Occupy the file workers so the check suspends before it can verify the tree.
        let mut gates = Vec::new();
        let mut waits = (0..rt::INPUT_BATCH).map(|_| {
            let (release, wait) = std::sync::mpsc::channel();
            gates.push(release);
            wait
        });
        let jobs = runtime
            .start_batch("hold", 1, &mut waits, |wait| {
                wait.recv_timeout(std::time::Duration::from_secs(30)).unwrap();
            })
            .await;
        let stopped = rt::until(engine.drifted(runtime), std::future::ready(())).await;
        for release in gates {
            release.send(()).unwrap();
        }
        jobs.finish().await;
        assert!(matches!(stopped, Ok(())), "the metadata read did not suspend");
        let edited = dir.join(rt::BATCH.to_string());
        std::fs::write(&edited, "second").unwrap();
        assert_eq!(engine.drifted(runtime).await.unwrap(), Some(edited));
    });
}

/// A new request can reach a saved subtree outside the initial verification batch.
/// One long name must not force individual reads of the other files or hide a change at the last path.
#[test]
fn a_new_request_batches_the_inputs_of_a_saved_subtree() {
    let scratch = crate::scratch::Scratch::new("nested-stamps").unwrap();
    let root = scratch.join("workspace");
    let dir = root.join("src");
    std::fs::create_dir_all(&dir).unwrap();
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
    for n in 0..128 {
        let path = dir.join(if n == 0 { "a".repeat(240) } else { format!("file{n:03}") });
        std::fs::write(&path, "first").unwrap();
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(old)
            .unwrap();
    }
    let trace = scratch.join("trace.json");
    rt::Runtime::new().unwrap().run(async |runtime| {
        let mut engine = Engine::new(runtime, Default::default());
        let subtree = (dir.clone(), false);
        let before = *engine.get::<inputs::Tree>(runtime, &subtree).await.unwrap();
        engine.next_revision();
        runtime.start_trace(&trace).unwrap();
        // Leave room for the common prefix of each path and 96 KiB for the names and metadata.
        let room = 129 * dir.as_os_str().len() + (96 << 10);
        let held = rt::tests::leave(runtime.graph(), room);
        engine
            .get::<inputs::Tree>(runtime, &(root.clone(), true))
            .await
            .unwrap();
        drop(held);
        assert!(runtime.end_trace().is_none());
        assert_eq!(*engine.get::<inputs::Tree>(runtime, &subtree).await.unwrap(), before);
        let edited = dir.join("file127");
        std::fs::write(&edited, "second").unwrap();
        engine.next_revision();
        engine.get::<inputs::Tree>(runtime, &(root, false)).await.unwrap();
        assert_ne!(*engine.get::<inputs::Tree>(runtime, &subtree).await.unwrap(), before);
        assert_eq!(
            *engine.get::<inputs::Digest>(runtime, &edited).await.unwrap(),
            Some(B3::of(b"second"))
        );
    });
    let spans = rt::tests::spans(&std::fs::read(trace).unwrap());
    let stats = spans
        .iter()
        .filter(|span| span.category == "job" && span.name == "stat");
    assert_eq!(stats.count(), 3, "one batch for the directory and 128 files");
}

/// Contract (`Engine::stat_ahead`): a revision stats each path once, whatever the number of inputs that watch it, in
/// one check and across the queries of a run. Catches a revision that stats a path for each of its inputs: a warm build
/// then stats each crate root two times, for the digest of its plan and for the digest of its compile, which two
/// queries read. Also catches a stat
/// that a revision keeps after its end, which hides an edit from the next revision, and a stat that a write of the run
/// leaves in place, which hides the write from a later query of the revision. Oracle: one file that two inputs
/// read, counted by hand: one stat for the check of the run, and one for the two queries of the next revision. Its time
/// is an hour old, so no stamp is racy, and no query reads the file again. After an edit, the next revision gives the
/// digest of the new text, which the test writes, and after a write of the run, so does the next query.
#[test]
fn a_revision_stats_a_path_of_two_inputs_once() {
    rt::Runtime::new().unwrap().run(async |runtime| {
        let scratch = crate::scratch::Scratch::new("shared-path").unwrap();
        let file = scratch.join("lib.rs");
        std::fs::write(&file, "pub fn f() {}\n").unwrap();
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        let opened = std::fs::File::options().write(true).open(&file).unwrap();
        opened.set_modified(old).unwrap();
        let (mut engine, counts) = (Engine::new(runtime, Default::default()), Arc::new(Counts::default()));
        engine.count_into(Arc::clone(&counts));
        engine.get::<inputs::FileDigest>(runtime, &file).await.unwrap();
        engine.get::<inputs::Digest>(runtime, &file).await.unwrap();
        let before = counts.statted();
        assert_eq!(engine.drifted(runtime).await.unwrap(), None);
        assert_eq!(counts.statted() - before, 1, "the check of the run");
        engine.next_revision();
        let before = counts.statted();
        engine.get::<inputs::FileDigest>(runtime, &file).await.unwrap();
        engine.get::<inputs::Digest>(runtime, &file).await.unwrap();
        assert_eq!(counts.statted() - before, 1, "the queries of a revision");
        // An edit between two queries of one revision: the second keeps the stat of the first, so it keeps its value and
        // its stamp from before the edit, and the next revision reads the edit.
        engine.next_revision();
        engine.get::<inputs::FileDigest>(runtime, &file).await.unwrap();
        std::fs::write(&file, "pub fn g() -> u8 {\n    1\n}\n").unwrap();
        let unedited = Some(B3::of(b"pub fn f() {}\n"));
        assert_eq!(*engine.get::<inputs::Digest>(runtime, &file).await.unwrap(), unedited);
        engine.next_revision();
        let edited = Some(B3::of(b"pub fn g() -> u8 {\n    1\n}\n"));
        assert_eq!(*engine.get::<inputs::Digest>(runtime, &file).await.unwrap(), edited);
        // A write of the run between two queries of one revision, as a process of a build writes a file: the second
        // query stats the path again and reads the write, also when its stamp matches the stat of the first.
        opened.set_modified(old).unwrap();
        engine.next_revision();
        engine.get::<inputs::Digest>(runtime, &file).await.unwrap();
        engine.next_revision();
        engine.get::<inputs::FileDigest>(runtime, &file).await.unwrap();
        std::fs::write(&file, "pub fn h() {}\n").unwrap();
        engine.wrote(&file).unwrap();
        let written = Some(B3::of(b"pub fn h() {}\n"));
        assert_eq!(*engine.get::<inputs::Digest>(runtime, &file).await.unwrap(), written);
    });
}

/// Contract: a worker goes on with the revision of its command, so it checks no input of the plan again. Catches
/// a worker that repeats the checks of its command. Oracle: the count of stats, by hand.
#[test]
fn a_worker_goes_on_with_the_revision_of_its_command() {
    rt::Runtime::new().unwrap().run(async |runtime| {
        let scratch = crate::scratch::Scratch::new("resumed").unwrap();
        let file = scratch.join("file");
        let kinds = &[Kind::of::<inputs::Digest>()];
        std::fs::write(&file, "text").unwrap();
        let mut first = Engine::new(runtime, Default::default());
        first.get::<inputs::Digest>(runtime, &file).await.unwrap();
        let saved = first.save(runtime, "test", 1, kinds).await.unwrap();
        let mut worker = load(runtime, saved, "test", kinds, FastMap::default()).await.unwrap();
        worker.resume(first.started());
        let counts = Arc::new(Counts::default());
        worker.count_into(Arc::clone(&counts));
        let held = worker.get::<inputs::Digest>(runtime, &file).await.unwrap();
        assert_eq!((*held, counts.statted()), (Some(B3::of(b"text")), 0));
    });
}

/// Contract: a run that starts in the tick of an edit that its command
/// published reads the file of the edit, and the directory of that file, as held since before its start, while each
/// keeps its stat after the edit and holds what the edit left. A later write of another writer at that time shows a
/// move: the same bytes again, a new file, a new entry of the directory, and new bytes with the stat of the edit, which
/// Windows can give in one tick. Catches the false SR5032 of a compile that starts in the tick of a write of `sr fix`
/// (15.625 ms on Windows, one coarse tick on Linux), and an edit that hides a later change of another writer. Oracle:
/// the rule, with each start set by hand to the change time of the entry, which a coarse clock gives, and modification
/// times set by hand.
#[test]
fn an_edit_of_the_command_in_the_tick_of_a_start_shows_no_move() {
    rt::Runtime::new().unwrap().run(async |runtime| {
        let scratch = crate::scratch::Scratch::new("own-edit").unwrap();
        let (edited, other, absent) = (scratch.join("edited"), scratch.join("other"), scratch.join("absent"));
        std::fs::write(&edited, "new").unwrap();
        let modified = std::fs::metadata(&edited).unwrap().modified().unwrap();
        let mut engine = Engine::new(runtime, Default::default());
        let edits = [(edited.clone(), Some(B3::of(b"new")))];
        engine.published(runtime, edits).await.unwrap();
        // Whether a run that read `path`, and that started at the change time of `at`, shows a move of `path`.
        let turn = std::cell::Cell::new(0);
        let moved = async |engine: &mut Engine, path: &PathBuf, at: &Path| {
            engine.get::<inputs::Digest>(runtime, path).await.unwrap();
            let start = runtime.metadata(at.to_path_buf()).await.1.unwrap().changed();
            turn.set(turn.get() + 1);
            let key = (path.clone(), (start, 0, turn.get()), None);
            *engine.get::<Checked>(runtime, &key).await.unwrap() == Some(true)
        };
        // Writes `text` to the edited file with the modification time `at`, and takes the next revision.
        let write = async |engine: &mut Engine, text: &str, at: std::time::SystemTime| {
            std::fs::write(&edited, text).unwrap();
            std::fs::File::options()
                .write(true)
                .open(&edited)
                .unwrap()
                .set_modified(at)
                .unwrap();
            engine.drifted(runtime).await.unwrap();
        };
        assert!(!moved(&mut engine, &edited, &edited).await, "the edit moves");
        assert!(
            !moved(&mut engine, &absent, &scratch).await,
            "an absent entry of its directory moves"
        );
        write(&mut engine, "new", modified - std::time::Duration::from_secs(3600)).await;
        assert!(
            moved(&mut engine, &edited, &edited).await,
            "the same bytes of another writer show no move"
        );
        write(&mut engine, "two", modified).await;
        assert!(
            moved(&mut engine, &edited, &edited).await,
            "new bytes of another writer show no move"
        );
        std::fs::write(&other, "").unwrap();
        assert!(
            moved(&mut engine, &other, &other).await,
            "a new file of another writer shows no move"
        );
        assert!(
            moved(&mut engine, &absent, &scratch).await,
            "a new entry of the directory shows no move"
        );
    });
}

/// `Number(path)`: the number in the file at `path`. Each other text is a failure, with the stamp of its file.
struct Number;

impl Query for Number {
    const NAME: &'static str = "test-Number";
    const INPUT: bool = true;
    type Key = PathBuf;
    type Value = u64;

    async fn compute(cx: &mut Cx<'_>, path: &PathBuf) -> Result<u64, Failure> {
        cx.stamp = Some(Stamp::of(&cx.runtime.metadata(path.clone()).await.1.unwrap()));
        std::fs::read_to_string(path).unwrap().parse().map_err(|_| Vec::new())
    }

    fn watched(path: PathBuf) -> Option<PathBuf> {
        Some(path)
    }
}

/// `Double(path)`: twice `Number(path)`. It fails with it.
struct Double;

impl Query for Double {
    const NAME: &'static str = "test-Double";
    type Key = PathBuf;
    type Value = u64;

    async fn compute(cx: &mut Cx<'_>, path: &PathBuf) -> Result<u64, Failure> {
        Ok(2 * *cx.get::<Number>(path).await?)
    }
}

/// `Fallback(path)`: `Number(path)`, or 0 when it fails.
struct Fallback;

impl Query for Fallback {
    const NAME: &'static str = "test-Fallback";
    type Key = PathBuf;
    type Value = u64;

    async fn compute(cx: &mut Cx<'_>, path: &PathBuf) -> Result<u64, Failure> {
        Ok(cx.get::<Number>(path).await.map_or(0, |number| *number))
    }
}

/// Contract: a failure holds for its revision only. The next revision goes on from the last value, in the same run and
/// from a saved state. Catches a failure that drops the last value: each fact that read it then computes again, and the
/// build after a compile error knows no earlier build. Catches a last value that the stamp of the failure vouches for,
/// as when a new compiler fails its first probe. Catches a value that came from a failure and stays when the read gives
/// its last value again. Oracle: the number in the file, by hand.
#[test]
fn a_failure_holds_for_its_revision_only() {
    rt::Runtime::new().unwrap().run(async |runtime| {
        let kinds = &[Kind::of::<Number>(), Kind::of::<Double>(), Kind::of::<Fallback>()];
        for reload in [false, true] {
            let scratch = crate::scratch::Scratch::new("failure").unwrap();
            let path = scratch.join("number");
            let hour_ago = std::time::SystemTime::now() - Duration::from_secs(3600);
            // An old modification time lets a stamp vouch for its file.
            let write = |text: &str, minute: u64| {
                std::fs::write(&path, text).unwrap();
                let file = std::fs::File::options().write(true).open(&path).unwrap();
                file.set_modified(hour_ago + Duration::from_secs(60 * minute)).unwrap();
            };
            let next = async |mut engine: Engine| {
                if !reload {
                    engine.next_revision();
                    return engine;
                }
                let saved = engine.save(runtime, "test", 1, kinds).await.unwrap();
                load(runtime, saved, "test", kinds, FastMap::default()).await.unwrap()
            };
            write("1", 0);
            let mut engine = Engine::new(runtime, Default::default());
            assert_eq!(*engine.get::<Double>(runtime, &path).await.unwrap(), 2);
            write("none", 1);
            for _ in 0..2 {
                engine = next(engine).await;
                let failed = engine.get::<Double>(runtime, &path).await.is_err();
                assert!(failed, "the file still holds no number, reload: {reload}");
            }
            write("1", 2);
            engine = next(engine).await;
            let before = engine.work().computed.len();
            assert_eq!(*engine.get::<Double>(runtime, &path).await.unwrap(), 2);
            let ran: Vec<String> = (engine.work().computed[before..].iter())
                .map(|&id| engine.describe(id))
                .collect();
            assert_eq!(ran, [format!("test-Number({path:?})")], "reload: {reload}");
            write("none", 3);
            engine = next(engine).await;
            assert_eq!(*engine.get::<Fallback>(runtime, &path).await.unwrap(), 0);
            write("1", 4);
            engine = next(engine).await;
            assert_eq!(
                *engine.get::<Fallback>(runtime, &path).await.unwrap(),
                1,
                "reload: {reload}"
            );
        }
    });
}

/// The leaf yields after reading an input. Its parent exercises verification cleanup.
struct Suspended;

impl Query for Suspended {
    const NAME: &'static str = "test-Suspended";
    type Key = u64;
    type Value = Option<String>;

    async fn compute(cx: &mut Cx<'_>, depth: &u64) -> Result<Option<String>, Failure> {
        if *depth > 0 {
            return Ok((*cx.get::<Self>(&(*depth - 1)).await?).clone());
        }
        let value = cx.get::<Env>(&"value".to_owned()).await?;
        rt::yield_now().await;
        Ok((*value).clone())
    }
}

/// Writes a sealed record whose tag 2 cannot decode as `Option<String>`.
struct Undecodable;

impl Query for Undecodable {
    const NAME: &'static str = Suspended::NAME;
    type Key = u64;
    type Value = u64;

    async fn compute(_: &mut Cx<'_>, _: &u64) -> Result<u64, Failure> {
        Ok(2)
    }
}

/// Cancellation clears computation and verification marks without publishing a partial value.
/// A stale busy mark causes SR9002 on retry. Early verification keeps the old value after an edit.
/// Cancelled repair of an unreadable stored value must also retry.
/// Large encoding yields under compute saturation and publishes no partial record.
/// The fixture supplies the leaf values and the exact nodes that a retry computes.
#[test]
fn cancelled_evaluation_retries_without_partial_results_or_false_cycles() {
    rt::Runtime::new().unwrap().run(async |runtime| {
        let kinds = &[Kind::of::<Env>(), Kind::of::<Suspended>()];
        let mut saved = None;
        for (generation, value) in [(1, "before"), (2, "after"), (3, "after")] {
            if generation == 3 {
                let mut older = Engine::new(runtime, Default::default());
                drop(older.get::<Undecodable>(runtime, &1).await.unwrap());
                saved = Some(older.save(runtime, "test", 1, kinds).await.unwrap());
            }
            let vars = env(&[("value", value)]);
            let mut engine = match saved.take() {
                Some(bytes) => load(runtime, bytes, "test", kinds, vars).await.unwrap(),
                None => Engine::new(runtime, vars.into()),
            };
            let mut evaluation = Box::pin(engine.get::<Suspended>(runtime, &1));
            std::future::poll_fn(|cx| {
                assert!(
                    evaluation.as_mut().poll(cx).is_pending(),
                    "the leaf yields before publication"
                );
                std::task::Poll::Ready(())
            })
            .await;
            drop(evaluation);
            assert_eq!(recomputed(&engine), Vec::<String>::new());
            assert_eq!(
                *engine.get::<Suspended>(runtime, &1).await.unwrap(),
                Some(value.to_owned())
            );
            assert_eq!(recomputed(&engine), ["test-Suspended(0)", "test-Suspended(1)"]);
            saved = Some(engine.save(runtime, "test", generation, kinds).await.unwrap());
        }
        let (started, starts) = std::sync::mpsc::channel();
        let (release, gate) = std::sync::mpsc::channel();
        let mut blocker = Box::pin(runtime.compute(move || {
            started.send(()).unwrap();
            gate.recv_timeout(std::time::Duration::from_secs(30)).unwrap();
        }));
        std::future::poll_fn(|cx| {
            assert!(blocker.as_mut().poll(cx).is_pending());
            std::task::Poll::Ready(())
        })
        .await;
        starts.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        let text = "x".repeat(128 * 1024);
        let key = "large".to_owned();
        let mut engine = Engine::new(
            runtime,
            [(key.clone(), text.clone())]
                .into_iter()
                .collect::<FastMap<_, _>>()
                .into(),
        );
        let mut evaluation = Box::pin(engine.get::<Env>(runtime, &key));
        std::future::poll_fn(|cx| {
            assert!(
                evaluation.as_mut().poll(cx).is_pending(),
                "large encoding waits for compute admission"
            );
            std::task::Poll::Ready(())
        })
        .await;
        drop(evaluation);
        assert_eq!(engine.work().computed, Vec::<NodeId>::new());
        release.send(()).unwrap();
        blocker.await;
        assert_eq!(
            engine.get::<Env>(runtime, &key).await.unwrap().as_deref(),
            Some(text.as_str())
        );
    });
}

/// Contract (`Env`, Windows): Windows compares the names of variables without case. Where an environment holds one
/// name in two cases, the name spelled as asked wins, else the first by text. Catches selection by hash-map order,
/// which can change persisted `Env` values between runs. The map has a new process seed. For 24 case pairs, all
/// selections repeat with probability 1 in 2^24. Oracle: the rule above, applied by hand.
#[cfg(windows)]
#[test]
fn a_name_in_two_cases_gives_one_value() {
    rt::Runtime::new().unwrap().run(async |runtime| {
        let pairs: Vec<(String, String)> = (0..24)
            .flat_map(|i| {
                [
                    (format!("SUBROSA_CASE_{i}"), "upper".to_owned()),
                    (format!("subrosa_case_{i}"), "lower".to_owned()),
                ]
            })
            .collect();
        let mut engine = Engine::new(runtime, pairs.into_iter().collect::<FastMap<_, _>>().into());
        for i in 0..24 {
            for (name, value) in [
                ("subrosa_case", "lower"),
                ("SUBROSA_CASE", "upper"),
                ("Subrosa_Case", "upper"),
            ] {
                let found = engine.get::<Env>(runtime, &format!("{name}_{i}")).await.unwrap();
                assert_eq!(found.as_deref(), Some(value), "{name}_{i}");
            }
        }
    });
}

/// Contract (Windows `Env`): native case rules apply to valid and unreadable values. When names differ only by case,
/// the exact spelling wins, also over an unreadable value of another spelling. Catches ASCII-only lookup that reports
/// an existing value as absent. Catches an unreadable value of another case that hides an exact valid value.
/// Oracle: a child reads the native variable through .NET. The engine reads the same name. The rule of `var` decides
/// between two spellings.
#[cfg(windows)]
#[test]
fn non_ascii_environment_names_match_windows() {
    use std::{ffi::OsString, os::windows::ffi::OsStringExt, process::Command};

    let native = |value: &std::ffi::OsStr, script: &str| {
        let output = Command::new("pwsh")
            .args(["-NoLogo", "-NoProfile", "-Command", script])
            .env("SUBROSA_ä", value)
            .output()
            .unwrap();
        assert!(output.status.success(), "{:?}", output.stderr);
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    assert_eq!(
        native(
            std::ffi::OsStr::new("value"),
            "[Environment]::GetEnvironmentVariable('SUBROSA_Ä')"
        ),
        "value"
    );
    assert_eq!(
        native(
            &OsString::from_wide(&[0xd800]),
            "[int][char][Environment]::GetEnvironmentVariable('SUBROSA_Ä')"
        ),
        "55296"
    );
    rt::Runtime::new().unwrap().run(async |runtime| {
        let mut engine = Engine::new(runtime, env(&[("SUBROSA_ä", "value")]).into());
        assert_eq!(
            engine
                .get::<Env>(runtime, &"SUBROSA_Ä".to_owned())
                .await
                .unwrap()
                .as_deref(),
            Some("value")
        );
        let mut variables = super::inputs::Variables::default();
        let lone = OsString::from_wide(&[0xd800]);
        variables.unreadable.push(("SUBROSA_ä".to_owned(), lone.clone()));
        let mut engine = Engine::new(runtime, variables);
        let errors = engine.get::<Env>(runtime, &"SUBROSA_Ä".to_owned()).await.unwrap_err();
        assert_eq!(errors[0].code, "SR0016");
        assert_eq!(errors[0].message, "the value of `SUBROSA_Ä` is not valid UTF-8");
        let mut variables = super::inputs::Variables {
            vars: env(&[("SUBROSA_a", "value")]),
            ..super::inputs::Variables::default()
        };
        variables.unreadable.push(("SUBROSA_A".to_owned(), lone));
        let mut engine = Engine::new(runtime, variables);
        assert_eq!(
            engine
                .get::<Env>(runtime, &"SUBROSA_a".to_owned())
                .await
                .unwrap()
                .as_deref(),
            Some("value")
        );
    });
}

/// Contract: each kind of query of the state of a command has a name of its own, which the state file records.
/// Catches two queries of one name: a load decodes the records of one as the other and fails, so each command computes
/// each fact again, and a sweep reads no state and demotes no root (the lowering of a trial took the name of the
/// lowering of a plan). Oracle: the names of the kinds of `project::QUERIES`.
#[test]
fn each_kind_of_the_state_has_a_name_of_its_own() {
    let mut names: Vec<&str> = crate::project::QUERIES.iter().map(|kind| kind.name).collect();
    names.sort_unstable();
    let twice: Vec<&str> = names
        .windows(2)
        .filter(|pair| pair[0] == pair[1])
        .map(|pair| pair[0])
        .collect();
    assert_eq!(twice, Vec::<&str>::new());
}

/// The native lookup of the tests: a stat on Unix, and the information of a handle on Windows.
#[cfg(unix)]
const LOOKUP: crate::format::trace::Call = crate::format::trace::Call::Stat;
#[cfg(windows)]
const LOOKUP: crate::format::trace::Call = crate::format::trace::Call::File;

/// `Natives(paths)`: the reply of the native lookup of each path of `paths`.
struct Natives;

impl Query for Natives {
    const NAME: &'static str = "test-Natives";
    type Key = Vec<PathBuf>;
    type Value = Vec<Option<B3>>;

    async fn compute(cx: &mut Cx<'_>, paths: &Vec<PathBuf>) -> Result<Vec<Option<B3>>, Failure> {
        let mut replies = Vec::with_capacity(paths.len());
        for chunk in paths.chunks(rt::STAT_INPUT_BATCH) {
            let keys = chunk.iter().map(|path| (path.clone(), LOOKUP)).enumerate();
            let mut batch = inputs::NativeBatch::read(cx, keys).await;
            for (at, path) in chunk.iter().enumerate() {
                let reply = match batch.as_mut().and_then(|batch| batch.take(at)) {
                    Some((key, reply)) => inputs::NativeMetadata::observed(cx, key, Some(reply)).await?,
                    None => *cx.get::<inputs::NativeMetadata>(&(path.clone(), LOOKUP)).await?,
                };
                replies.push(reply);
            }
        }
        Ok(replies)
    }
}

/// A drift check keeps each native reply with its exact path. A trailing slash requires a directory on Unix.
/// A map keyed by `PathBuf` confused the two replies and reported a change to an unchanged file.
#[cfg(unix)]
#[test]
fn native_verification_preserves_a_trailing_slash() {
    let scratch = crate::scratch::Scratch::new("native-slash").unwrap();
    let file = scratch.join("file");
    std::fs::write(&file, "f").unwrap();
    rt::Runtime::new().unwrap().run(async |runtime| {
        let mut engine = Engine::new(runtime, Default::default());
        let paths = vec![file.clone(), scratch.join("file/")];
        engine.get::<Natives>(runtime, &paths).await.unwrap();
        assert_eq!(engine.drifted(runtime).await.unwrap(), None);
        std::fs::write(&file, "longer").unwrap();
        assert_eq!(engine.drifted(runtime).await.unwrap(), Some(file));
    });
}

/// A first read and each verification batch native lookups. A changed file supplies its new reply.
/// Distinct worktrees used to dispatch one job for each of thousands of compiler header lookups.
/// A deep header path must not exhaust the budget of the short paths. Only the first eight need an initial read.
/// The filesystem supplies the expected reply after an edit.
#[test]
fn a_verification_makes_the_native_lookups_of_its_inputs_ahead() {
    let scratch = crate::scratch::Scratch::new("natives-ahead").unwrap();
    let mut paths: Vec<PathBuf> = (0..128).map(|n| scratch.join(format!("f{n}"))).collect();
    let deep = scratch
        .join("a".repeat(200))
        .join("b".repeat(200))
        .join("c".repeat(200));
    std::fs::create_dir_all(&deep).unwrap();
    paths[0] = deep.join("header.h");
    for path in &paths {
        std::fs::write(path, "f").unwrap();
    }
    let trace = scratch.join("trace.json");
    let replies = rt::Runtime::new().unwrap().run(async |runtime| {
        let mut engine = Engine::new(runtime, Default::default());
        engine.get::<Natives>(runtime, &paths[8..].to_vec()).await.unwrap();
        runtime.start_trace(&trace).unwrap();
        let room = paths.len() * scratch.as_os_str().len() + (96 << 10);
        let held = rt::tests::leave(runtime.graph(), room);
        let before = engine.get::<Natives>(runtime, &paths).await.unwrap()[7];
        drop(held);
        std::fs::write(&paths[7], "longer").unwrap();
        engine.next_revision();
        let _held = rt::tests::leave(runtime.graph(), room);
        let after = engine.get::<Natives>(runtime, &paths).await.unwrap()[7];
        assert!(runtime.end_trace().is_none());
        (before, after)
    });
    let spans = rt::tests::spans(&std::fs::read(trace).unwrap());
    let mut reads = spans.split_inclusive(|span| span.category == "query" && span.name == Natives::NAME);
    for revision in ["first read", "verification"] {
        let read = reads.next().unwrap();
        assert_eq!(read.last().unwrap().name, Natives::NAME, "{revision}");
        let mut jobs = read.iter().filter(|span| span.category == "job");
        assert!(jobs.clone().any(|span| span.name == "native"), "{revision}");
        assert!(!jobs.any(|span| span.name == "state"), "{revision}");
    }
    assert_ne!(replies.0, replies.1);
    assert_eq!(replies.1, crate::sys::fs::observed(&paths[7], LOOKUP));
}
