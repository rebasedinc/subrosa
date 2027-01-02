use std::{
    cell::Cell,
    future::{Future, poll_fn},
    io::{Cursor, ErrorKind},
    pin::Pin,
    sync::{
        Arc,
        mpsc::{self, RecvTimeoutError, TryRecvError},
    },
    task::Poll,
    thread,
    time::Duration,
};

use super::{Account, BATCH, Budget, INLINE, INLINE_BYTES, Reservation, Runtime};
use crate::format::cfg::{Condition, Predicate};
use crate::format::json::{Event, Reader};

/// One event of a trace: its category, name, lane, and arguments as text.
/// A metadata event has no category. Its name is its kind, such as `thread_name`.
#[derive(Debug)]
pub(crate) struct Span {
    pub(crate) category: String,
    pub(crate) name: String,
    pub(crate) lane: u64,
    /// Microseconds since the trace started. A metadata event has none.
    pub(crate) start: f64,
    /// Microseconds. A metadata event has none.
    pub(crate) duration: f64,
    pub(crate) args: Vec<(String, String)>,
}

/// The events of a trace. Panics unless the trace is one JSON array of complete and metadata events.
pub(crate) fn spans(trace: &[u8]) -> Vec<Span> {
    let mut reader = Reader::new(trace).unwrap();
    let mut next = || reader.next_event().unwrap();
    assert_eq!(next(), Some(Event::ArrayStart));
    let mut spans = Vec::new();
    while next() == Some(Event::ObjectStart) {
        let (mut category, mut name, mut lane, mut start, mut duration, mut args) =
            (String::new(), String::new(), 0, 0.0, 0.0, Vec::new());
        while let Some(Event::Key(key)) = next() {
            match (key.decode().as_ref(), next()) {
                ("cat", Some(Event::Str(text))) => category = text.decode().into_owned(),
                ("name", Some(Event::Str(text))) => name = text.decode().into_owned(),
                ("ph", Some(Event::Str(text))) => assert!(text.is("X") || text.is("M")),
                ("tid", Some(Event::Number(number))) => lane = number.as_u64().unwrap(),
                ("dur", Some(Event::Number(number))) => duration = number.lexeme().parse().unwrap(),
                ("ts", Some(Event::Number(number))) => start = number.lexeme().parse().unwrap(),
                ("pid", Some(Event::Number(_))) => {}
                ("args", Some(Event::ObjectStart)) => {
                    while let Some(Event::Key(arg)) = next() {
                        let value = match next() {
                            Some(Event::Str(text)) => text.decode().into_owned(),
                            Some(Event::Bool(value)) => value.to_string(),
                            Some(Event::Number(number)) => number.as_u64().unwrap().to_string(),
                            other => panic!("unexpected argument {other:?}"),
                        };
                        args.push((arg.decode().into_owned(), value));
                    }
                }
                other => panic!("unexpected member {other:?}"),
            }
        }
        spans.push(Span {
            category,
            name,
            lane,
            start,
            duration,
            args,
        });
    }
    assert_eq!(next(), None, "the array ends the trace");
    spans
}

/// A class alone in its own account, with no reserve.
fn alone(bytes: usize, name: &'static str) -> Budget {
    Budget::class(&Account::new(bytes, 0), bytes, name, false)
}

/// Contract: a claim holds the file that its path names. A sweep of the evictor removes each claim file that no process
/// holds, also one that a claim opened and waits for. Catches a claim that then holds the removed file, beside the next
/// claim of the path, which makes a new file and holds it too: two holders of one claim. Oracle: by hand. The first
/// holder keeps the file until the waiting claim opened it, and then the file goes and the holder lets it go, as a
/// sweep after its release does. So the claim must open the path again, and a third lock of the path finds it busy.
#[test]
fn a_claim_holds_the_file_that_its_path_names_after_a_sweep() {
    let dir = std::env::temp_dir().join(format!("sr-rt-swept-{}", std::process::id()));
    drop(std::fs::remove_dir_all(&dir));
    std::fs::create_dir(&dir).unwrap();
    let store = crate::store::Store::new(dir.clone());
    let key = crate::digest::B3::of(b"a swept claim");
    let mut first = store.open_claim(&key).unwrap();
    first.take(crate::sys::fs::try_lock).unwrap();
    let claim = std::fs::read_dir(dir.join("locks-v1"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let (opened, open) = mpsc::channel();
    let removed = claim.clone();
    let sweep = thread::spawn(move || {
        open.recv_timeout(Duration::from_secs(10)).unwrap();
        std::fs::remove_file(&removed).unwrap();
        drop(first);
    });
    let held = Runtime::new().unwrap().run(async |context| {
        let claims = super::Claims::new(1);
        let wait = claims.take(
            context,
            move || {
                let lock = store.open_claim(&key);
                opened.send(()).unwrap();
                lock
            },
            std::future::pending(),
        );
        wait.unwrap().await.unwrap()
    });
    sweep.join().unwrap();
    let third = crate::sys::fs::lock_file(&claim)
        .map(drop)
        .map_err(|error| error.kind());
    drop(held);
    std::fs::remove_dir_all(&dir).unwrap();
    assert_eq!(third, Err(ErrorKind::WouldBlock));
}

/// A finished file operation releases its worker even while its caller holds the unread result.
/// Otherwise the admission service can wait for a file operation while it still owns completed lock probes.
#[test]
fn finished_file_operations_release_workers_before_their_results_are_read() {
    Runtime::new().unwrap().run(async |context| {
        let deadline = Duration::from_secs(5);
        let mut gates = Vec::new();
        let mut jobs = Vec::new();
        for value in 0..super::WORKERS {
            let (open, gate) = mpsc::channel();
            gates.push(open);
            jobs.push(Box::pin(context.blocking(usize::MAX, move || {
                gate.recv_timeout(deadline).unwrap();
                value
            })));
        }
        poll_fn(|cx| {
            for job in &mut jobs {
                assert!(job.as_mut().poll(cx).is_pending());
            }
            Poll::Ready(())
        })
        .await;
        for gate in gates {
            gate.send(()).unwrap();
        }
        let next = tokio::time::timeout(deadline, context.blocking(usize::MAX, || 17)).await;
        for (value, job) in jobs.into_iter().enumerate() {
            assert_eq!(job.await, value);
        }
        assert_eq!(next.expect("a finished file job still holds its worker"), 17);
    });
}

/// Contract: a claim wait retains its capacity, but no CPU token or file worker.
/// Metadata and full-result waits follow this rule. Cancellation and drop join each helper before root shutdown.
/// Catches shared worker admission and detached waits.
/// Oracle: two file workers meet at a barrier, all CPU tokens remain free, and shutdown precedes the holder's release.
#[test]
fn claim_waits_leave_workers_free_and_end_before_their_holder() {
    let dir = std::env::temp_dir().join(format!("sr-rt-claims-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let store = crate::store::Store::new(dir.clone());
    let invocation = crate::digest::B3::of(b"native claim cancellation");
    let super::Acquisition::Ready(held) = store.pipeline_claim(&invocation, true, None).unwrap() else {
        panic!("the first request holds both gates");
    };
    let (release, gate) = mpsc::channel();
    let holder = thread::spawn(move || {
        let released = gate.recv_timeout(Duration::from_secs(10));
        drop(held);
        released
    });
    for (offer, mode) in [false, true]
        .into_iter()
        .flat_map(|offer| ["before", "during", "drop"].map(|mode| (offer, mode)))
    {
        Runtime::new().unwrap().run(async |context| {
            let claims = super::Claims::new(1);
            let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
            let opened = store.clone();
            let wait = claims
                .work(
                    context,
                    move || opened.pipeline_claim(&invocation, offer, None),
                    async { drop(stopped.await) },
                )
                .unwrap();
            let mut wait = Box::pin(wait);
            if mode == "before" {
                stop.send(()).unwrap();
                assert_eq!(wait.await.unwrap_err().kind(), ErrorKind::Interrupted);
                return;
            }
            poll_fn(|cx| {
                assert!(wait.as_mut().poll(cx).is_pending());
                Poll::Ready(())
            })
            .await;
            assert!(
                claims
                    .take(context, || Err(ErrorKind::Other.into()), std::future::pending())
                    .is_none()
            );
            let barrier = Arc::new(std::sync::Barrier::new(2));
            let other = Arc::clone(&barrier);
            let workers = super::both(
                context.blocking(INLINE_BYTES + 1, move || {
                    barrier.wait();
                    17
                }),
                context.blocking(INLINE_BYTES + 1, move || {
                    other.wait();
                    23
                }),
            )
            .await;
            assert_eq!(workers, (17, 23));
            let tokens = async {
                let mut held = Vec::new();
                for _ in 0..context.tokens().count() {
                    held.push(context.tokens().acquire().await.unwrap());
                }
                held
            };
            drop(
                tokio::time::timeout(Duration::from_secs(2), tokens)
                    .await
                    .expect("claims hold no CPU token"),
            );
            poll_fn(|cx| {
                assert!(wait.as_mut().poll(cx).is_pending(), "the holder still owns the lock");
                Poll::Ready(())
            })
            .await;
            if mode == "during" {
                stop.send(()).unwrap();
                assert_eq!(wait.await.unwrap_err().kind(), ErrorKind::Interrupted);
            } else {
                drop(wait);
            }
        });
    }
    release.send(()).expect("root shutdown does not wait for the holder");
    assert_eq!(holder.join().unwrap(), Ok(()));
    assert!(matches!(
        store.pipeline_claim(&invocation, true, None).unwrap(),
        super::Acquisition::Ready(_)
    ));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// One root account bounds the sum of its classes. Optional classes leave the reserve to required ones.
/// A failed account charge refunds its class. Releases return capacity to both.
/// Catches a class that bypasses the account, an optional class that takes the reserve, and a lost refund.
/// Oracle: the literal limits below, derived by hand.
#[test]
fn root_account_bounds_classes_and_keeps_the_reserve_for_required_work() {
    let account = Account::new(100, 30);
    let input = Budget::class(&account, 80, "file", false);
    let state = Budget::class(&account, 80, "state", true);
    let account_limit = "runtime byte limit exceeded (100 bytes)";
    // 71 optional bytes would leave 29 of the 30-byte reserve.
    assert_eq!(state.reserve(71).unwrap_err().to_string(), account_limit);
    let cached = state.reserve(70).unwrap();
    // Required work takes the reserve, but not more.
    assert_eq!(input.reserve(31).unwrap_err().to_string(), account_limit);
    let read = input.read(Cursor::new([7; 30]), 30).unwrap();
    drop(cached);
    // The refused charges refunded their classes, so the file class has 50 of 80 left.
    assert_eq!(
        input.reserve(51).unwrap_err().to_string(),
        "file buffer limit exceeded (80 bytes)"
    );
    let held = input.reserve(50).unwrap();
    assert_eq!(&*read, &[7; 30]);
    drop((read, held));
    // Each release returned the account too: optional work again fits above the reserve.
    drop(state.reserve(70).unwrap());
}

/// A writer appends inline up to its capacity. A one-byte write past a spent budget fails with the limit, and the
/// writer keeps that failure. Catches an inline path that appends past the capacity, where the allocator aborts the
/// process on a refused charge. Oracle: the 4-byte limit of the class.
#[test]
fn a_writer_past_its_budget_fails_and_keeps_the_failure() {
    use crate::digest::Sink;
    let mut writer = alone(4, "state").writer(4).unwrap();
    writer.put(&[1, 2, 3]);
    writer.byte(4);
    writer.byte(5);
    writer.put(&[6]);
    assert_eq!(
        writer.finish().unwrap_err().to_string(),
        "state buffer limit exceeded (4 bytes)"
    );
}

/// Blocking work yields to the root and admits one job for each worker. Dropping a waiter retains its job's capacity.
/// The root waits for that job before `run` returns. The file workers and one compute thread progress separately from
/// the root. Buffers retain byte capacity through sharing and cancellation. Size hints never truncate reads. Growth
/// charges both allocations until it releases the old buffer. Batches borrow queued inputs until admission and return
/// at most 256 results in order. A small job runs on the root thread until the root has spent one turn on inline
/// jobs. Then it runs on a worker, and the next park of the root starts a new turn. Catches oversized or late inline
/// work and small work never running inline. Catches parks failing to end turns, eager cloning, shared admission,
/// early release, and detached shutdown. A compiler with a token must start preparation even when each
/// file worker has another job.
#[test]
fn blocking_jobs_retain_capacity_and_root_ownership_after_drop() {
    let (started, starts) = mpsc::channel();
    let (release_first, first_gate) = mpsc::channel();
    let (release_second, second_gate) = mpsc::channel();
    let (finished, finishes) = mpsc::channel();
    let (release_others, others_gate) = mpsc::channel::<()>();
    let others_gate = Arc::new(super::Mutex::new(others_gate));
    let timeout = Duration::from_secs(5);
    let (closing, close_started) = mpsc::channel();
    let (closed, close_finished) = mpsc::channel();
    let closer = thread::spawn(move || {
        let runtime = Runtime::new().unwrap();
        runtime.run(async move |context| {
            let root_thread = thread::current().id();
            let accepted = Cell::new(0);
            let mut inputs = (0..513).inspect(|_| accepted.set(accepted.get() + 1));
            let added = context
                .start_batch("add", BATCH, &mut inputs, |value| (value + 1, thread::current().id()))
                .await
                .finish()
                .await;
            assert_eq!(
                added.iter().map(|&(value, _)| value).collect::<Vec<_>>(),
                (1..=256).collect::<Vec<_>>()
            );
            assert!(
                added.iter().all(|&(_, thread)| thread != root_thread),
                "a large batch runs on workers"
            );
            assert_eq!(accepted.get(), 256);
            let spend = || (thread::current().id(), thread::sleep(INLINE)).0;
            assert_eq!(context.blocking(0, spend).await, root_thread);
            assert_ne!(context.blocking(0, || thread::current().id()).await, root_thread);
            // A park ends the turn. A worker that ends first spares the root its park, so a timer makes the root park.
            tokio::time::sleep(INLINE).await;
            assert_eq!(context.blocking(0, || thread::current().id()).await, root_thread);
            let buffers = alone(16, "file");
            let bytes = Arc::new(buffers.read(Cursor::new(b"12345678"), 0).unwrap());
            let held = Arc::clone(&bytes);
            drop(bytes);
            assert_eq!(&**held, b"12345678");
            let first_started = started.clone();
            let mut first = Box::pin(context.blocking(INLINE_BYTES + 1, move || {
                first_started.send((1, thread::current().id())).unwrap();
                first_gate.recv_timeout(Duration::from_secs(30)).unwrap();
                drop(held);
            }));
            let mut second = Box::pin(context.blocking(INLINE_BYTES + 1, move || {
                started.send((2, thread::current().id())).unwrap();
                second_gate.recv_timeout(Duration::from_secs(30)).unwrap();
                finished.send(22).unwrap();
                22
            }));
            let mut others: Vec<_> = (2..super::WORKERS)
                .map(|_| {
                    let gate = Arc::clone(&others_gate);
                    Box::pin(context.blocking(INLINE_BYTES + 1, move || {
                        gate.lock().recv_timeout(Duration::from_secs(30)).unwrap_err()
                    }))
                })
                .collect();
            poll_fn(|cx| {
                assert!(matches!(first.as_mut().poll(cx), Poll::Pending));
                assert_eq!(second.as_mut().poll(cx), Poll::Pending);
                for other in &mut others {
                    assert_eq!(other.as_mut().poll(cx), Poll::Pending);
                }
                Poll::Ready(())
            })
            .await;
            let mut running = [
                starts.recv_timeout(timeout).unwrap(),
                starts.recv_timeout(timeout).unwrap(),
            ];
            running.sort_by_key(|&(value, _)| value);
            assert_eq!([running[0].0, running[1].0], [1, 2]);
            let token = context.tokens().acquire().await.unwrap();
            let preparing = token.prepare(context, || thread::current().id());
            let prepared = tokio::time::timeout(timeout, preparing)
                .await
                .expect("a compiler with a token must not wait for a file worker");
            assert_ne!(prepared, root_thread);
            let (value, compute_thread) = context.compute(|| (17, thread::current().id())).await;
            assert_eq!(value, 17);
            assert_ne!(running[0].1, running[1].1);
            for (_, thread) in running {
                assert_ne!(thread, root_thread);
                assert_ne!(thread, compute_thread);
            }
            assert_ne!(compute_thread, root_thread);
            let mut queued = Box::pin(context.start_batch("add", BATCH, &mut inputs, |value| value + 1));
            poll_fn(|cx| {
                assert!(queued.as_mut().poll(cx).is_pending());
                Poll::Ready(())
            })
            .await;
            assert_eq!(accepted.get(), 256);
            drop(queued);
            assert_eq!(inputs.next(), Some(256));
            drop((first, second, others));
            let error = buffers.read(Cursor::new(b"123456789"), 9).unwrap_err();
            assert_eq!(error.kind(), ErrorKind::OutOfMemory);
            assert_eq!(error.to_string(), "file buffer limit exceeded (16 bytes)");
            let (submitted, submission) = mpsc::channel();
            let mut third = Box::pin(context.blocking(INLINE_BYTES + 1, move || submitted.send(33).unwrap()));
            poll_fn(|cx| {
                assert_eq!(third.as_mut().poll(cx), Poll::Pending);
                Poll::Ready(())
            })
            .await;
            drop(third);
            assert_eq!(submission.try_recv(), Err(TryRecvError::Disconnected));
            release_first.send(()).unwrap();
            // A large job waits for the slot that the first job releases.
            assert_eq!(context.blocking(INLINE_BYTES + 1, || 33).await, 33);
            let error = buffers.read(Cursor::new([0; 9]), 0).unwrap_err();
            assert_eq!(error.kind(), ErrorKind::OutOfMemory);
            assert_eq!(&*buffers.read(Cursor::new(b"short"), 16).unwrap(), b"short");
            closing.send(()).unwrap();
        });
        closed.send(()).unwrap();
    });
    close_started.recv_timeout(timeout).unwrap();
    assert_eq!(
        close_finished.recv_timeout(Duration::from_millis(50)),
        Err(RecvTimeoutError::Timeout)
    );
    release_second.send(()).unwrap();
    drop(release_others);
    close_finished.recv_timeout(timeout).unwrap();
    assert_eq!(finishes.recv_timeout(timeout).unwrap(), 22);
    closer.join().unwrap();
}

/// Contract: a batch holds a worker only for each job that it runs. A filter promises no input in its size hint, so a
/// batch of two inputs of a filter over 1000 values runs one job on one worker, and each other worker stays free. Catches
/// a batch that takes a worker for each chunk that the upper size hint allows: a small prefetch then stops each other
/// file job until its own job ends. Oracle: 1000 values promise a job for each worker of a root (`WORKERS`). While the job
/// of the batch waits for the test, a file job runs on another worker and returns.
#[test]
fn a_small_batch_of_a_filter_leaves_each_other_worker_free() {
    Runtime::new().unwrap().run(async |context| {
        let (release, gate) = mpsc::channel::<()>();
        let gate = Arc::new(super::Mutex::new(gate));
        let mut inputs = (0..1000).filter(|value| value % 500 == 0);
        let wait = move |value| {
            // The drop of the sender releases each input. The error of the receive is that release.
            assert_eq!(
                gate.lock().recv_timeout(Duration::from_secs(30)),
                Err(RecvTimeoutError::Disconnected)
            );
            value
        };
        let batch = context.start_batch("wait", BATCH, &mut inputs, wait).await;
        let other = tokio::time::timeout(Duration::from_secs(10), context.blocking(INLINE_BYTES + 1, || 7)).await;
        drop(release);
        assert_eq!(other.ok(), Some(7), "the batch of one job holds each worker");
        assert_eq!(batch.finish().await, [0, 500]);
    });
}

/// Exposes the fingerprint that a dependent query reads through the engine.
struct Fingerprint;

impl crate::engine::Query for Fingerprint {
    const NAME: &'static str = "test-Fingerprint";
    type Key = String;
    type Value = crate::digest::B3;

    async fn compute(cx: &mut crate::engine::Cx<'_>, key: &String) -> Result<Self::Value, crate::engine::Failure> {
        cx.fingerprint::<crate::engine::inputs::Env>(key).await
    }
}

/// Contract: a read goes on from the file that it opened, into the buffer that it filled.
/// A bounded fill stops past its bound, and a later fill from the same source gives each byte once, past its size
/// hint too. A file whose stat passes the bound of an inline read reads on from its open file, also after its path
/// names another file. Batch inputs run inline only during the inline turn. Later inputs use workers. Results retain
/// input order. Catches fills restarting or stopping at size hints, continuation reads reopening paths, batches
/// exceeding inline allowances, and continuations changing batch order. Oracle: the bytes that the test writes, and
/// the thread of each input.
#[test]
fn a_read_goes_on_from_the_file_that_it_opened() {
    use crate::sys::fs::{Started, start_read};
    let budget = alone(1024 * 1024, "file");
    let mut filling = budget.filling(2).unwrap();
    let mut source = Cursor::new(b"0123456789");
    assert!(!filling.fill(&mut source, 4).unwrap());
    assert!(filling.fill(&mut source, usize::MAX).unwrap());
    assert_eq!(&*filling.bytes(), b"0123456789");

    let dir = std::env::temp_dir().join(format!("sr-rt-read-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (opened, other) = (dir.join("opened"), dir.join("other"));
    std::fs::write(&opened, [b'a'; 100]).unwrap();
    std::fs::write(&other, [b'b'; 50]).unwrap();
    let Started::Partial(partial) = start_read(&opened, &budget, 64).unwrap() else {
        panic!("a file of 100 bytes passes a bound of 64");
    };
    std::fs::rename(&other, &opened).unwrap();
    let (metadata, bytes) = partial.finish().unwrap();
    assert_eq!((metadata.tuple.2, bytes.as_deref()), (100, Some(&[b'a'; 100][..])));

    let large = vec![b'c'; INLINE_BYTES + 1];
    for (name, bytes) in [("1", &b"one"[..]), ("2", &large), ("3", b"three")] {
        std::fs::write(dir.join(name), bytes).unwrap();
    }
    Runtime::new().unwrap().run(async |context| {
        let root = thread::current().id();
        // A park ends the turn, and the first input spends the next one.
        tokio::time::sleep(INLINE).await;
        let spend = |at: usize| {
            if at == 0 {
                thread::sleep(INLINE);
            }
            (at, thread::current().id())
        };
        let ran = context
            .start_batch("spend", BATCH, &mut (0..4), spend)
            .await
            .finish()
            .await;
        assert_eq!(ran.iter().map(|&(at, _)| at).collect::<Vec<_>>(), [0, 1, 2, 3]);
        assert_eq!(ran[0].1, root);
        assert!(ran[1..].iter().all(|&(_, thread)| thread != root), "{ran:?}");
        tokio::time::sleep(INLINE).await;
        let mut paths = ["1", "2", "3"].into_iter().map(|name| dir.join(name));
        let read = context.read_many(&mut paths).await.finish().await;
        let read: Vec<Vec<u8>> = read
            .into_iter()
            .map(|(_, read)| read.unwrap().1.unwrap().to_vec())
            .collect();
        assert_eq!(read, [b"one".to_vec(), large.clone(), b"three".to_vec()]);
    });
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Contract: during the inline turn, a read of a file of at most 64 KiB runs on the root,
/// and a digest of a larger file streams on a worker. After the turn, a digest on a worker takes the note that holds
/// its path and stat, with no read. Catches small reads on workers, large digests on the
/// root, and worker digests that skip their note. On macOS, a second linker path must share the note only
/// while it names the same file. Oracle: the thread name of the lane of each job in the trace, and a
/// note in the format of the store whose digest is of bytes that the file does not hold.
#[test]
fn file_effects_run_where_their_size_and_notes_say() {
    use crate::{digest::B3, sys::fs::metadata};
    let dir = std::env::temp_dir().join(format!("sr-rt-effects-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    #[cfg(target_os = "macos")]
    let dir = dir.canonicalize().unwrap();
    let (small, large, notes, trace) = (
        dir.join("small"),
        dir.join("large"),
        dir.join("notes"),
        dir.join("trace"),
    );
    let bytes = vec![b'l'; INLINE_BYTES + 1];
    std::fs::write(&small, b"small").unwrap();
    std::fs::write(&large, &bytes).unwrap();
    let (tuple, large_tuple) = (metadata(&small).unwrap().tuple, metadata(&large).unwrap().tuple);
    // The note: the path, the stat tuple in little-endian fields, the digest, then the BLAKE3 of those.
    let (dev, ino, size, modified, changed, mode) = tuple;
    let mut note = small.as_os_str().as_encoded_bytes().to_vec();
    for field in [dev, ino, size] {
        note.extend(field.to_le_bytes());
    }
    for field in [modified, changed] {
        note.extend(field.to_le_bytes());
    }
    note.extend(mode.to_le_bytes());
    note.extend(B3::of(b"noted").as_bytes());
    note.extend(B3::of(&note).as_bytes());
    std::fs::create_dir_all(&notes).unwrap();
    let name = B3::of(small.as_os_str().as_encoded_bytes()).hex();
    std::fs::write(notes.join(name.digits(32)), note).unwrap();
    let noted = Runtime::new().unwrap().run(async |context| {
        context.start_trace(&trace).unwrap();
        let digest = context.digest(large.clone(), Some(large_tuple), None).await;
        assert_eq!(digest.unwrap(), B3::of(&bytes));
        // A park ends the turn.
        tokio::time::sleep(INLINE).await;
        let (_, read) = context.read(small.clone()).await;
        assert_eq!(read.unwrap().1.as_deref(), Some(&b"small"[..]));
        // A job that sleeps through the turn on the root spends it.
        tokio::time::sleep(INLINE).await;
        context.blocking(0, || thread::sleep(INLINE)).await;
        let noted = context.digest(small.clone(), Some(tuple), Some(notes.clone())).await;
        assert!(context.end_trace().is_none());
        #[cfg(target_os = "macos")]
        {
            let alias = dir.join("alias");
            std::os::unix::fs::symlink(&small, &alias).unwrap();
            let first = context.digest(alias.clone(), Some(tuple), Some(notes.clone())).await;
            assert_eq!(first.unwrap(), B3::of(b"noted"));
            std::fs::remove_file(&alias).unwrap();
            std::os::unix::fs::symlink(&large, &alias).unwrap();
            let next = context.digest(alias, Some(large_tuple), Some(notes.clone())).await;
            assert_eq!(next.unwrap(), B3::of(&bytes));
        }
        noted.unwrap()
    });
    assert_eq!(noted, B3::of(b"noted"));
    let spans = spans(&std::fs::read(&trace).unwrap());
    let worker = |lane| {
        let named = |span: &&Span| span.name == "thread_name" && span.lane == lane;
        spans.iter().find(named).unwrap().args[0].1 == "sr-worker"
    };
    let jobs: Vec<(&str, bool)> = (spans.iter())
        .filter(|span| span.category == "job")
        .map(|span| (span.name.as_str(), worker(span.lane)))
        .collect();
    assert_eq!(
        jobs,
        [("digest", true), ("read", false), ("state", false), ("digest", true)]
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Wait until the file clock can distinguish a subsequent change to this fixture.
pub(crate) fn past_change(path: &std::path::Path) {
    use crate::sys::fs::{changes_from, metadata};

    let (.., modified, changed, _) = metadata(path).unwrap().tuple;
    let deadline = std::time::Instant::now() + Duration::from_secs(1);
    while changes_from() <= modified.max(changed) && std::time::Instant::now() < deadline {
        thread::sleep(Duration::from_millis(1));
    }
    assert!(
        changes_from() > modified.max(changed),
        "the clock passes the stamp within 1 s"
    );
}

/// Contract: one command reads a file for its digest once while the file keeps its stat tuple, also with no digest
/// note, when the clock that stamps changes passed the last change of the file before the read. A change of the file
/// after that read gives it a new tuple, so the next digest reads it again. Catches each case of a test that hashes
/// again a binary that the same command linked, which no note serves for 2 s, and a remembered digest that outlives a
/// change of its file. On macOS, simultaneous reads through two SDK names must also share the read.
/// A link that no longer reaches the file must report its own error.
/// Oracle: the digest jobs in the trace and the BLAKE3 of the bytes that the test wrote.
#[test]
fn a_command_reads_an_unchanged_file_for_its_digest_once() {
    use crate::{digest::B3, sys::fs::metadata};
    let dir = std::env::temp_dir().join(format!("sr-rt-memo-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (large, trace) = (dir.join("large"), dir.join("trace"));
    let (old, new) = (vec![b'o'; INLINE_BYTES + 1], vec![b'n'; INLINE_BYTES + 1]);
    std::fs::write(&large, &old).unwrap();
    past_change(&large);
    let digests = Runtime::new().unwrap().run(async |context| {
        context.start_trace(&trace).unwrap();
        #[cfg(target_os = "macos")]
        {
            let alias = dir.join("alias");
            std::os::unix::fs::symlink(&large, &alias).unwrap();
            let tuple = metadata(&alias).unwrap().tuple;
            let (file, link) = super::both(
                context.digest(large.clone(), Some(tuple), None),
                context.digest(alias.clone(), Some(tuple), None),
            )
            .await;
            assert_eq!(file.unwrap(), B3::of(&old));
            assert_eq!(link.unwrap(), B3::of(&old));
            std::fs::remove_file(&alias).unwrap();
            let missing = context.digest(alias, Some(tuple), None).await.unwrap_err();
            assert_eq!(missing.kind(), ErrorKind::NotFound);
        }
        let mut digests = Vec::new();
        for bytes in [&old, &old, &old, &new] {
            if bytes == &new {
                std::fs::write(&large, bytes).unwrap();
            }
            let tuple = metadata(&large).unwrap().tuple;
            digests.push(context.digest(large.clone(), Some(tuple), None).await.unwrap());
        }
        assert!(context.end_trace().is_none());
        digests
    });
    assert_eq!(digests, [B3::of(&old), B3::of(&old), B3::of(&old), B3::of(&new)]);
    let spans = spans(&std::fs::read(&trace).unwrap());
    let reads = (spans.iter()).filter(|span| span.category == "job" && span.name == "digest");
    assert_eq!(reads.count(), 2);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Cache exhaustion preserves values and fingerprints, and skips the whole save.
/// A released reservation permits a later save that keeps each value. Required input capacity stays separate.
/// Catches a fingerprint hashed in the wrong domain, and a save that drops values computed under pressure.
/// Oracle: the literal state encoding of Some("retained") is 01 08 followed by its eight UTF-8 bytes.
#[test]
fn state_pressure_preserves_queries_and_recovers_after_release() {
    use crate::{
        digest::{B3, Domain},
        engine::{Engine, Kind, inputs::Env},
        model::hash::FastMap,
    };

    let mut runtime = Runtime::new().unwrap();
    runtime.context.state = alone(1024, "state");
    runtime.run(async |context| {
        let held = context.state_buffers().read(Cursor::new([0; 1024]), 1024).unwrap();
        assert_eq!(&*context.buffers().read(Cursor::new(b"input"), 5).unwrap(), b"input");
        let key = "key".to_owned();
        let env: FastMap<_, _> = [(key.clone(), "retained".to_owned())].into_iter().collect();
        let mut engine = Engine::new(context, env.clone().into());
        let expected = B3::record(Domain::Fingerprint, b"\x01\x08retained");
        assert_eq!(
            *engine.get::<Env>(context, &key).await.unwrap(),
            Some("retained".to_owned())
        );
        assert_eq!(*engine.get::<Fingerprint>(context, &key).await.unwrap(), expected);
        let error = engine
            .save(context, "test", 1, &[Kind::of::<Env>(), Kind::of::<Fingerprint>()])
            .await
            .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::OutOfMemory);
        assert_eq!(error.to_string(), "state buffer limit exceeded (1024 bytes)");
        drop(held);
        let bytes = engine
            .save(context, "test", 1, &[Kind::of::<Env>(), Kind::of::<Fingerprint>()])
            .await
            .unwrap();
        let size = bytes.len() as u64;
        let kinds = &[Kind::of::<Env>(), Kind::of::<Fingerprint>()];
        let mut loaded = Engine::load(context, Cursor::new(bytes), size, "test", kinds, env.into())
            .await
            .unwrap();
        assert_eq!(*loaded.get::<Fingerprint>(context, &key).await.unwrap(), expected);
        let computed: Vec<_> = loaded.work().computed.iter().map(|&id| loaded.describe(id)).collect();
        assert_eq!(computed, ["Env(\"key\")"]);
    });
}

/// Vendored entries stay fixed. Restored values need no filesystem clock in this proof.
struct Directory;

impl crate::engine::Query for Directory {
    const NAME: &'static str = "test-Directory";
    type Key = u32;
    type Value = Option<crate::sys::fs::Entries>;

    async fn compute(cx: &mut crate::engine::Cx<'_>, _: &u32) -> Result<Self::Value, crate::engine::Failure> {
        let path = crate::scratch::root().join("tests/fixtures/semver");
        <crate::engine::inputs::DirEntries as crate::engine::Query>::compute(cx, &path).await
    }
}

/// Fresh and restored directory values retain their capacity through sharing and engine drop.
/// The oracle is the three vendored fixture names. Catches admission bypass during cache restoration.
#[test]
fn directory_values_retain_capacity_after_engine_drop() {
    use crate::{
        engine::{Engine, Kind},
        sys::fs::EntryKind,
    };
    let mut runtime = Runtime::new().unwrap();
    runtime.context.buffers = alone(256, "file");
    runtime.run(async |context| {
        let mut saved: Option<super::Bytes> = None;
        for generation in 1..=2 {
            let mut engine = match saved.take() {
                Some(bytes) => {
                    let size = bytes.len() as u64;
                    Engine::load(
                        context,
                        Cursor::new(bytes),
                        size,
                        "test",
                        &[Kind::of::<Directory>()],
                        Default::default(),
                    )
                    .await
                    .unwrap()
                }
                None => Engine::new(context, Default::default()),
            };
            let entries = engine.get::<Directory>(context, &0).await.unwrap();
            assert_eq!(engine.work().counts.read(), u64::from(generation == 1));
            saved = Some(
                engine
                    .save(context, "test", generation, &[Kind::of::<Directory>()])
                    .await
                    .unwrap(),
            );
            let held = entries.clone();
            drop(entries);
            drop(engine);
            let names: Vec<_> = held.iter().flatten().map(|entry| (entry.name, entry.kind)).collect();
            assert_eq!(
                names,
                [
                    (std::ffi::OsStr::new("SOURCE.md"), EntryKind::File),
                    (std::ffi::OsStr::new("reqs.jsonl"), EntryKind::File),
                    (std::ffi::OsStr::new("versions.jsonl"), EntryKind::File),
                ]
            );
            let error = context.buffers().read(Cursor::new(b"x"), 256).unwrap_err();
            assert_eq!(error.kind(), ErrorKind::OutOfMemory);
            assert_eq!(error.to_string(), "file buffer limit exceeded (256 bytes)");
            drop(held);
            assert_eq!(&*context.buffers().read(Cursor::new(b"x"), 256).unwrap(), b"x");
        }
    });
}

/// Interns a name as long as its key. The value holds a symbol, and the engine's names hold the text.
struct Named;

impl crate::engine::Query for Named {
    const NAME: &'static str = "test-Named";
    type Key = u32;
    type Value = crate::model::Sym;

    async fn compute(
        cx: &mut crate::engine::Cx<'_>,
        length: &u32,
    ) -> Result<crate::model::Sym, crate::engine::Failure> {
        cx.intern(&"n".repeat(*length as usize))
    }
}

/// The largest reservation that `budget` admits now.
fn free(budget: &Budget) -> usize {
    let (mut low, mut high) = (0_usize, super::GRAPH_BYTES);
    while low < high {
        let probe = low + (high - low).div_ceil(2);
        if budget.reserve(probe).is_ok() {
            low = probe;
        } else {
            high = probe - 1;
        }
    }
    low
}

/// Hold all but `bytes` of the free capacity without allocating the held memory.
pub(crate) fn leave(budget: &Budget, bytes: usize) -> Reservation {
    budget.reserve(free(budget) - bytes).unwrap()
}

/// Contract (root account): interned engine names charge the graph class until their final owner drops.
/// Includes projects retaining names beyond engine lifetime. Catches interned text that bypasses admission, and a
/// charge that ends with the engine. Oracle: names above the interner's 64 KiB chunk size receive exact-size chunks.
/// Thus, 128 KiB and 384 KiB names leave capacities 256 KiB apart. The whole class is free again when the names drop.
#[test]
fn interned_names_count_against_the_graph_class() {
    let mut runtime = Runtime::new().unwrap();
    runtime.context.graph = alone(8 << 20, "graph");
    runtime.run(async |context| {
        let free_while_named = async |length: u32| {
            let mut engine = crate::engine::Engine::new(context, Default::default());
            engine.get::<Named>(context, &length).await.unwrap();
            let names = Arc::clone(engine.names());
            drop(engine);
            let named = free(context.graph());
            drop(names);
            assert_eq!(free(context.graph()), 8 << 20);
            named
        };
        let short = free_while_named(128 * 1024).await;
        let long = free_while_named(384 * 1024).await;
        assert_eq!(short - long, 256 * 1024);
    });
}

/// Contract: a name that the graph class cannot admit fails its query with SR0013, and leaves no name and no
/// allocation. Catches an intern that allocates before the class admits it: the refused name, and its chunk, then stay
/// in the names past the limit until the last owner drops. Oracle: a name of 128 KiB takes a chunk of its own size,
/// and 32 KiB of the class stay free, which the node and its value take and the chunk does not fit.
#[test]
fn a_name_that_the_graph_class_cannot_admit_leaves_no_name() {
    let mut runtime = Runtime::new().unwrap();
    runtime.context.graph = alone(8 << 20, "graph");
    runtime.run(async |context| {
        let mut engine = crate::engine::Engine::new(context, Default::default());
        engine.get::<Named>(context, &1).await.unwrap();
        let held = context.graph().reserve(free(context.graph()) - 32 * 1024).unwrap();
        assert_eq!(
            engine.get::<Named>(context, &(128 * 1024)).await.unwrap_err(),
            [crate::diagnostic::Diagnostic::error(
                "SR0013",
                "graph buffer limit exceeded (8388608 bytes)"
            )]
        );
        assert_eq!(engine.names().read().get("n".repeat(128 * 1024).as_bytes()), None);
        drop((held, engine));
        assert_eq!(free(context.graph()), 8 << 20);
    });
}

/// Reads the environment variables `0` to `n - 1`, so its dependency list has `n` entries.
struct Wide;

impl crate::engine::Query for Wide {
    const NAME: &'static str = "test-Wide";
    type Key = u32;
    type Value = u32;

    async fn compute(cx: &mut crate::engine::Cx<'_>, n: &u32) -> Result<u32, crate::engine::Failure> {
        for index in 0..*n {
            cx.get::<crate::engine::inputs::Env>(&index.to_string()).await?;
        }
        Ok(*n)
    }
}

/// Contract: the dependency lists of an engine count against the graph class while it lives.
/// Catches a list arena outside admission. Oracle: after the same 100 nodes, a list of 100 node IDs of 4 bytes
/// takes exactly 400 bytes more than an empty list. Both keys and both values encode in one byte.
#[test]
fn dependency_lists_count_against_the_graph_class() {
    let mut runtime = Runtime::new().unwrap();
    runtime.context.graph = alone(8 << 20, "graph");
    runtime.run(async |context| {
        let charged = async |n: u32| {
            let mut engine = crate::engine::Engine::new(context, Default::default());
            for index in 0..100 {
                engine
                    .get::<crate::engine::inputs::Env>(context, &index.to_string())
                    .await
                    .unwrap();
            }
            let before = free(context.graph());
            engine.get::<Wide>(context, &n).await.unwrap();
            before - free(context.graph())
        };
        assert_eq!(charged(100).await - charged(0).await, 400);
    });
}

/// Contract: a node that the graph class cannot admit leaves no key. A retry after release creates
/// the node with its own record, and a save keeps it. Catches a key interned before its node is admitted: the
/// retry then finds a symbol that names no record. Oracle: the values of the two environment variables.
#[test]
fn a_node_that_cannot_be_admitted_leaves_no_key() {
    use crate::{
        diagnostic::Diagnostic,
        engine::{Engine, Kind, inputs::Env},
        model::hash::FastMap,
    };

    let mut runtime = Runtime::new().unwrap();
    runtime.context.graph = alone(2 << 20, "graph");
    runtime.run(async |context| {
        let env: FastMap<_, _> = [("a", "1"), ("b", "2")]
            .map(|(key, value)| (key.to_owned(), value.to_owned()))
            .into_iter()
            .collect();
        let (a, b) = ("a".to_owned(), "b".to_owned());
        let mut engine = Engine::new(context, env.clone().into());
        assert_eq!(*engine.get::<Env>(context, &a).await.unwrap(), Some("1".to_owned()));
        let held = context.graph().reserve(free(context.graph())).unwrap();
        assert_eq!(
            engine.get::<Env>(context, &b).await.unwrap_err(),
            [Diagnostic::error(
                "SR0013",
                "graph buffer limit exceeded (2097152 bytes)"
            )]
        );
        drop(held);
        assert_eq!(*engine.get::<Env>(context, &b).await.unwrap(), Some("2".to_owned()));
        let bytes = engine.save(context, "test", 1, &[Kind::of::<Env>()]).await.unwrap();
        let size = bytes.len() as u64;
        let mut loaded = Engine::load(
            context,
            Cursor::new(bytes),
            size,
            "test",
            &[Kind::of::<Env>()],
            env.into(),
        )
        .await
        .unwrap();
        assert_eq!(*loaded.get::<Env>(context, &b).await.unwrap(), Some("2".to_owned()));
        assert_eq!(*loaded.get::<Env>(context, &a).await.unwrap(), Some("1".to_owned()));
    });
}

/// Keeps spare string capacity so admission must count capacity rather than text length.
struct RetainedText;

impl crate::engine::Query for RetainedText {
    const NAME: &'static str = "test-RetainedText";
    type Key = u32;
    type Value = String;

    async fn compute(_: &mut crate::engine::Cx<'_>, _: &u32) -> Result<String, crate::engine::Failure> {
        let mut text = String::with_capacity(8192);
        text.push_str("retained");
        Ok(text)
    }
}

/// Required graph pressure reports SR0013, also when a reader decodes a stored value, and permits retry after release.
/// Fresh and restored values retain capacity after engine drop, until their last reader drops.
/// The oracle is the literal text and its 8192-byte requested capacity.
/// Catches omitted string capacity, an early release during cache restoration, and graph pressure at a decode
/// reported as an internal error (SR9001).
#[test]
fn graph_values_retain_capacity_after_engine_drop() {
    use crate::{
        diagnostic::Diagnostic,
        engine::{Engine, Kind},
    };
    let mut runtime = Runtime::new().unwrap();
    runtime.context.graph = alone(1024 * 1024, "graph");
    runtime.run(async |context| {
        let pressure = [Diagnostic::error(
            "SR0013",
            "graph buffer limit exceeded (1048576 bytes)",
        )];
        let mut saved: Option<super::Bytes> = None;
        for generation in 1..=2 {
            let mut engine = match saved.take() {
                Some(bytes) => {
                    let size = bytes.len() as u64;
                    let mut engine = Engine::load(
                        context,
                        Cursor::new(bytes),
                        size,
                        "test",
                        &[Kind::of::<RetainedText>()],
                        Default::default(),
                    )
                    .await
                    .unwrap();
                    let stored = engine.encoded::<RetainedText>(context, &0).await.unwrap();
                    let held = context.graph().reserve(free(context.graph())).unwrap();
                    assert_eq!(stored.decode().unwrap_err(), pressure);
                    drop(held);
                    assert_eq!(stored.decode().unwrap().as_str(), "retained");
                    engine
                }
                None => {
                    let held = context.graph().reserve(1024 * 1024).unwrap();
                    let mut engine = Engine::new(context, Default::default());
                    assert_eq!(engine.get::<RetainedText>(context, &0).await.unwrap_err(), pressure);
                    drop(held);
                    engine
                }
            };
            let value = engine.get::<RetainedText>(context, &0).await.unwrap();
            assert_eq!(value.as_str(), "retained");
            saved = Some(
                engine
                    .save(context, "test", generation, &[Kind::of::<RetainedText>()])
                    .await
                    .unwrap(),
            );
            let held = value.clone();
            drop(value);
            drop(engine);
            let probe = if generation == 1 {
                1024 * 1024 - 8192 + 1
            } else {
                1024 * 1024
            };
            let error = context.graph().reserve(probe).unwrap_err();
            assert_eq!(error.kind(), ErrorKind::OutOfMemory);
            assert_eq!(error.to_string(), "graph buffer limit exceeded (1048576 bytes)");
            assert_eq!(held.as_str(), "retained");
            drop(held);
            drop(context.graph().reserve(1024 * 1024).unwrap());
        }
    });
}

const PLATFORM: &str = "cfg(all(unix, not(a)))";

/// Parses [`PLATFORM`].
struct Platform;

impl crate::engine::Query for Platform {
    const NAME: &'static str = "test-Platform";
    type Key = u32;
    type Value = Condition;

    async fn compute(_: &mut crate::engine::Cx<'_>, _: &u32) -> Result<Condition, crate::engine::Failure> {
        Ok(Condition::parse(PLATFORM).unwrap())
    }
}

/// Contract: before parsing stored conditions, the graph class admits the value. Also admits one byte
/// and three predicates per text byte. One byte less is SR0013, and the bound decodes. Catches a smaller bound, which
/// lets hostile text parse past its admission. Oracle: that bound, and the size of a value: the condition, its
/// reservation, and the two counters of its `Arc`.
#[test]
fn a_stored_condition_admits_its_decode_bound() {
    use crate::{
        diagnostic::Diagnostic,
        engine::{Engine, Kind},
    };
    let mut runtime = Runtime::new().unwrap();
    runtime.context.graph = alone(2 << 20, "graph");
    runtime.run(async |context| {
        let mut engine = Engine::new(context, Default::default());
        engine.get::<Platform>(context, &0).await.unwrap();
        let bytes = engine
            .save(context, "test", 1, &[Kind::of::<Platform>()])
            .await
            .unwrap();
        let (size, kinds) = (bytes.len() as u64, [Kind::of::<Platform>()]);
        let mut engine = Engine::load(context, Cursor::new(bytes), size, "test", &kinds, Default::default())
            .await
            .unwrap();
        let stored = engine.encoded::<Platform>(context, &0).await.unwrap();
        let value = size_of::<Condition>() + size_of::<Reservation>() + 2 * size_of::<usize>();
        let bound = value + PLATFORM.len() * (1 + 3 * size_of::<Predicate>());
        let held = context.graph().reserve(free(context.graph()) - (bound - 1)).unwrap();
        let error = Diagnostic::error("SR0013", "graph buffer limit exceeded (2097152 bytes)");
        assert_eq!(stored.decode().unwrap_err(), [error]);
        drop(held);
        let _held = context.graph().reserve(free(context.graph()) - bound).unwrap();
        assert_eq!(*stored.decode().unwrap(), Condition::parse(PLATFORM).unwrap());
    });
}

/// An exhausted spool budget stops the child that feeds it, and its capture reports partial output.
/// Catches spooled bytes that bypass the disk budget. Oracle: a 1000-byte spool after a 64 KiB head.
#[cfg(unix)]
#[test]
fn an_exhausted_spool_stops_the_child() {
    use crate::sys::process::{Status, run, tests::spec};

    let mut runtime = Runtime::new().unwrap();
    runtime.context.spool = Budget::class(&Account::new(1000, 0), 1000, "spool", false);
    let noisy = spec("/bin/sh", &["-c", "yes out | head -n 250000"]);
    let result = runtime
        .run(async |context| {
            run(
                context,
                &noisy,
                &context.tokens().acquire().await.unwrap(),
                std::future::pending(),
                |_| {},
            )
            .await
        })
        .unwrap();
    assert_eq!((result.status, result.cleaned), (Status::CaptureFailed, true));
    assert!(!result.stdout.complete());
    assert!(result.stdout.bytes() <= 64 * 1024 + 1000, "{}", result.stdout.bytes());
}

/// Whether `job` is pending after one poll.
async fn pending(mut job: Pin<&mut impl Future>) -> bool {
    poll_fn(|cx| Poll::Ready(job.as_mut().poll(cx).is_pending())).await
}

/// Contract: `run` waits for every root job, including dropped waiters. Covers token-helper jobs
/// without slots and asks that release slots while awaiting answers. Catches a root that counts its jobs by their
/// slots, so `run` returns while such a job still runs. Oracle: the order that the test forces. Each job waits until
/// the test releases it, which the test does only after it saw that `run` has not returned.
#[test]
fn run_waits_for_each_job_whose_waiter_dropped() {
    type Release = Box<dyn FnOnce() + Send>;
    let timeout = Duration::from_secs(5);
    for ask in [false, true] {
        let (lend, lent) = mpsc::channel::<Release>();
        let (closed, close) = mpsc::channel();
        let closer = thread::spawn(move || {
            // The runtime outlives the signal, so its drop, which waits for each job too, does not hide `run`.
            let runtime = Runtime::new().unwrap();
            runtime.run(async move |context| {
                if ask {
                    // The job waits for an answer while the test holds the sender of the answers.
                    let serve = async move |_, answers| {
                        lend.send(Box::new(move || drop(answers))).unwrap();
                        std::future::pending::<()>().await;
                    };
                    let job = context.ask(|asker: &mut super::Asker<(), ()>| asker.answer(), serve);
                    assert!(pending(std::pin::pin!(job)).await);
                } else {
                    let (open, gate) = mpsc::channel::<()>();
                    let job = context.tokens().run(move || gate.recv_timeout(timeout).unwrap());
                    assert!(pending(std::pin::pin!(job)).await);
                    lend.send(Box::new(move || open.send(()).unwrap())).unwrap();
                }
            });
            closed.send(()).unwrap();
            drop(runtime);
        });
        let release = lent.recv_timeout(timeout).unwrap();
        assert_eq!(
            close.recv_timeout(Duration::from_millis(50)),
            Err(RecvTimeoutError::Timeout),
            "ask: {ask}"
        );
        release();
        close.recv_timeout(timeout).unwrap();
        closer.join().unwrap();
    }
}

/// Contract: a runtime ends each thread that it started as it drops, its token helpers too.
/// Catches a helper that waits for a run with no end, so each runtime leaves a thread behind for each core that it
/// used.
/// Oracle: the threads of the process before the runtime started, from the process table of the host. The test runs
/// again alone in a process of its own, because libtest runs the other tests of this binary as threads of its process.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn a_runtime_ends_its_helpers_as_it_drops() {
    if !crate::alone::alone("sys::rt::tests::a_runtime_ends_its_helpers_as_it_drops") {
        return;
    }
    let threads = || match cfg!(target_os = "linux") {
        true => std::fs::read_dir("/proc/self/task").unwrap().count(),
        false => {
            let ps = std::process::Command::new("ps")
                .args(["-M", "-p", &std::process::id().to_string()])
                .output()
                .unwrap();
            String::from_utf8(ps.stdout).unwrap().lines().count() - 1
        }
    };
    let before = threads();
    let runtime = Runtime::new().unwrap();
    let during = runtime.run(async |context| {
        context.tokens().run(|| ()).await.unwrap();
        threads()
    });
    assert!(during > before, "a run on a token helper starts a thread");
    drop(runtime);
    // On Linux a join returns when the kernel clears the thread ID, and the thread leaves `/proc` a moment later.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while threads() > before && std::time::Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(threads(), before);
}

/// Contract (process supervision): the pool has one token for each available core, and a dropped token
/// returns to it. Catches a pool of another size, and a token that never returns.
/// Oracle: the available parallelism of the host.
#[test]
fn the_token_pool_has_one_token_for_each_core() {
    let cores = thread::available_parallelism().unwrap().get();
    Runtime::new().unwrap().run(async |context| {
        let free = async || {
            (tokio::time::timeout(Duration::ZERO, context.tokens().acquire()).await)
                .ok()
                .map(Result::unwrap)
        };
        let mut held = Vec::new();
        while held.len() <= cores
            && let Some(token) = free().await
        {
            held.push(token);
        }
        assert_eq!(held.len(), cores);
        held.pop();
        assert!(free().await.is_some());
    });
}

/// Contract: with no give-back, a retained test-thread token keeps the whole quota of its grant through native cleanup.
/// Catches one owner per token of a grant, which returns other local slots before the retained tree ends.
/// Oracle: the configured grant has no idle slot until its last owner drops. It then returns each slot once.
#[test]
fn a_retained_test_thread_token_keeps_the_complete_grant() {
    let name = format!("sr-grant-{}", std::process::id());
    let dir = std::env::temp_dir().join(&name);
    std::fs::create_dir_all(&dir).unwrap();
    Runtime::new().unwrap().run(async |context| {
        let tokens = context.tokens();
        let count = tokens.count().min(4);
        let serving = context.serve(&dir, &name, count).unwrap();
        let grant = tokens.grant((count, true), tokens.demand(0), |_| {}, std::future::ready(Ok(None)));
        let grant = grant.await.unwrap();
        assert_eq!(grant.len(), count);
        let retained = grant[0].retained();
        drop(grant);
        let mut waiting = Box::pin(tokens.acquire());
        assert!(
            poll_fn(|cx| Poll::Ready(waiting.as_mut().poll(cx).is_pending())).await,
            "the retained owner keeps the complete local quota"
        );
        drop(retained);
        let returned = tokio::time::timeout(Duration::from_secs(10), async {
            let mut returned = vec![waiting.await.unwrap()];
            for _ in 1..count {
                returned.push(tokens.acquire().await.unwrap());
            }
            returned
        })
        .await
        .expect("the grant returns each token");
        assert_eq!(returned.len(), count, "the grant returns its complete quota once");
        let mut extra = Box::pin(tokens.acquire());
        assert!(poll_fn(|cx| Poll::Ready(extra.as_mut().poll(cx).is_pending())).await);
        drop((extra, returned, serving));
    });
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Contract (`sys::rt::reserve_descriptors`): a runtime makes room in the descriptor table of its process before its
/// first thread starts. So no thread of a build waits for a growth of the table. Catches a table that starts with 64
/// slots, whose growth makes a process start wait one RCU grace period on the thread of the scheduler. Oracle:
/// `FDSize` of proc(5), the slots of the table, against 4096 slots or the limit of the process.
#[cfg(target_os = "linux")]
#[test]
fn a_runtime_makes_room_for_its_descriptors_before_its_threads() {
    let _runtime = Runtime::new().unwrap();
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let slots = status.lines().find_map(|line| line.strip_prefix("FDSize:")).unwrap();
    let slots: u64 = slots.trim().parse().unwrap();
    let limit = crate::sys::fs::descriptor_limit().unwrap();
    assert!(slots >= limit.min(4096), "{slots} slots under a limit of {limit}");
}

/// Contract: a grant that is not whole starts with the tokens that are free, at least one, and
/// takes one more token at a time as one comes free, up to its count, as a waiter of the quota behind each older one. So
/// a whole grant that waits before a growth gets each token first, and no grant holds more than its count, also with two
/// growths at once. Catches a grant that waits until its count is free, a growth that passes an older whole grant, a
/// growth past the count, and a dropped growth that keeps its place.
/// Oracle, by hand: on a local quota of 4 tokens of machine admission, a whole grant holds 2. A grant of 4 then takes
/// the 2 free tokens at once. A whole grant of 2 and a growth of the first grant wait, in that order. When the first 2
/// go back, the whole grant takes both, and the growth still waits. When the whole grant goes, the growth takes one, the
/// next growth takes the last, and a growth at the count of 4 gives none. Each step is one poll, with no time.
#[test]
fn a_grant_starts_with_the_free_tokens_and_grows_behind_each_older_waiter() {
    let name = format!("sr-elastic-{}", std::process::id());
    let dir = std::env::temp_dir().join(&name);
    std::fs::create_dir_all(&dir).unwrap();
    let mut runtime = Runtime::new().unwrap();
    runtime.context.tokens = super::Tokens::new(4, Arc::clone(&runtime.context.jobs), runtime.context.handle.clone());
    runtime.run(async |context| {
        let tokens = context.tokens();
        tokens.enable_machine();
        let serving = context.serve(&dir, &name, 4).unwrap();
        let grant = |count, whole| tokens.grant((count, whole), tokens.demand(0), |_| {}, std::future::ready(Ok(None)));
        let first = grant(2, true).await.unwrap();
        let mut elastic = Box::pin(grant(4, false));
        let Poll::Ready(Ok(mut elastic)) = poll_fn(|cx| Poll::Ready(elastic.as_mut().poll(cx))).await else {
            panic!("a grant that is not whole waits for its count");
        };
        assert_eq!(elastic.len(), 2, "the grant takes each free token");
        let handle = elastic[0].retained();
        let mut whole = Box::pin(grant(2, true));
        let mut growth = Box::pin(handle.more());
        assert!(poll_fn(|cx| Poll::Ready(whole.as_mut().poll(cx).is_pending())).await);
        assert!(poll_fn(|cx| Poll::Ready(growth.as_mut().poll(cx).is_pending())).await);
        // Each growth that waits holds its place in the count: with 2 held and 2 that wait, a growth gives none at once.
        // A growth that its caller drops gives its place back.
        let mut second = Box::pin(handle.more());
        assert!(poll_fn(|cx| Poll::Ready(second.as_mut().poll(cx).is_pending())).await);
        let mut past = Box::pin(handle.more());
        assert!(
            matches!(
                poll_fn(|cx| Poll::Ready(past.as_mut().poll(cx))).await,
                Poll::Ready(Ok(None))
            ),
            "two growths that wait and a third one take the grant past its count"
        );
        drop((past, second));
        drop(first);
        let Poll::Ready(Ok(whole)) = poll_fn(|cx| Poll::Ready(whole.as_mut().poll(cx))).await else {
            panic!("the whole grant, the older waiter, does not take the tokens that came free");
        };
        assert_eq!(whole.len(), 2);
        assert!(
            poll_fn(|cx| Poll::Ready(growth.as_mut().poll(cx).is_pending())).await,
            "a growth takes a token that an older whole grant waits for"
        );
        drop(whole);
        let Poll::Ready(Ok(Some(grown))) = poll_fn(|cx| Poll::Ready(growth.as_mut().poll(cx))).await else {
            panic!("the growth does not take a token that came free");
        };
        elastic.push(grown);
        let mut next = Box::pin(handle.more());
        let Poll::Ready(Ok(Some(last))) = poll_fn(|cx| Poll::Ready(next.as_mut().poll(cx))).await else {
            panic!("the growth does not take the last free token");
        };
        elastic.push(last);
        let mut full = Box::pin(handle.more());
        assert!(matches!(
            poll_fn(|cx| Poll::Ready(full.as_mut().poll(cx))).await,
            Poll::Ready(Ok(None))
        ));
        drop((elastic, serving));
    });
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Contract: a grant gives back at once each token that its run no longer uses. It keeps a token
/// for each process whose cleanup goes on after its run, and that token goes when the cleanup ends. The
/// drop returns each other token once. Catches a give-back below the processes in cleanup, an owed token that never
/// goes, the end of a cleanup that gives back a token that is not owed, a given-back token that the drop returns again,
/// and a token that never returns. Oracle, by hand: a grant of the 4 tokens of a jobserver has a process that runs, a
/// process in cleanup, and a case whose process has not started. An earlier cleanup ended with no token owed. The grant
/// gives back 2 tokens. One is free at once, and the other once the cleanup ends. After the drop, the jobserver
/// holds 4 tokens. A count of the processes at that instant gives back both at once. The test runs on the local quota
/// of machine admission, and on the jobserver alone.
#[test]
fn a_grant_gives_back_each_token_once_and_keeps_one_for_each_cleanup() {
    for machine in [false, true] {
        let name = format!("sr-give-back-{}-{machine}", std::process::id());
        let dir = std::env::temp_dir().join(&name);
        std::fs::create_dir_all(&dir).unwrap();
        let mut runtime = Runtime::new().unwrap();
        runtime.context.tokens =
            super::Tokens::new(4, Arc::clone(&runtime.context.jobs), runtime.context.handle.clone());
        runtime.run(async |context| {
            let tokens = context.tokens();
            if machine {
                tokens.enable_machine();
            }
            let serving = context.serve(&dir, &name, 4).unwrap();
            let grant = |count| tokens.grant((count, true), tokens.demand(0), |_| {}, std::future::ready(Ok(None)));
            let held = grant(4).await.unwrap();
            drop(held[0].environment(context, &[], super::CaseStart::Ordinary).unwrap());
            drop(held[0].environment(context, &[], super::CaseStart::Ordinary).unwrap());
            held[0].cleaning();
            held[0].cleaned();
            held[0].cleaning();
            held[0].give_back();
            held[0].give_back();
            let free = async || {
                (tokio::time::timeout(Duration::ZERO, grant(1)).await)
                    .ok()
                    .map(Result::unwrap)
            };
            let mut back = vec![free().await.expect("a given-back token is free at once")];
            let mut owed = Box::pin(grant(1));
            assert!(
                poll_fn(|cx| Poll::Ready(owed.as_mut().poll(cx).is_pending())).await,
                "the grant keeps the token of the process in cleanup"
            );
            held[0].finish_process().await.unwrap();
            held[0].cleaned();
            let owed = tokio::time::timeout(Duration::from_secs(10), owed).await;
            back.push(owed.expect("the end of the cleanup gives back the owed token").unwrap());
            let mut last = Box::pin(grant(1));
            assert!(
                poll_fn(|cx| Poll::Ready(last.as_mut().poll(cx).is_pending())).await,
                "the grant keeps the tokens of its running cases"
            );
            held[0].finish_process().await.unwrap();
            drop(held);
            let last = tokio::time::timeout(Duration::from_secs(10), last).await;
            back.push(last.expect("the drop returns the tokens of the running cases").unwrap());
            back.push(free().await.expect("the drop returns each token that it holds"));
            let mut more = Box::pin(grant(1));
            assert!(
                poll_fn(|cx| Poll::Ready(more.as_mut().poll(cx).is_pending())).await,
                "the drop returns no token that the grant gave back"
            );
            drop((more, back, serving));
        });
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

/// Contract: the jobserver serves at once. Transfers free pool tokens immediately. Borrowed
/// tokens return to the jobserver, so none counts twice. A wait for a token of the pool takes a token of the
/// jobserver once it serves. When it stops, the pool has each of its tokens again. `spread` uses the calling thread
/// plus one thread per idle token, with at most `parts` total runs. Each run returns its token on completion. Catches
/// jobservers waiting for all pool tokens and tokens counted twice or never transferred. Catches pool waits hanging
/// during jobserver service and lost or extra tokens. Catches unused idle tokens, unreturned tokens, and runs
/// exceeding `parts`. Oracle: the count of the pool, and the protocol of the GNU make jobserver, one byte for each
/// free token. A jobserver of 3 tokens, one of which the test holds from the pool, has 2 idle tokens: 3 runs. Its
/// return makes 4. A jobserver of 1 token, while the test holds each token of the pool, has none, until the test
/// gives one back.
#[test]
fn the_jobserver_serves_at_once_and_takes_each_token_of_the_pool_that_returns() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let name = format!("sr-spread-{}", std::process::id());
    let dir = std::env::temp_dir().join(&name);
    std::fs::create_dir_all(&dir).unwrap();
    Runtime::new().unwrap().run(async |context| {
        let tokens = context.tokens();
        let runs = |parts| {
            let (caller, started) = (thread::current().id(), Arc::new(AtomicBool::new(false)));
            // The run of the caller comes last, so each other run holds its token until each run has started.
            let work = move || match thread::current().id() == caller {
                true => started.store(true, Ordering::Release),
                false => {
                    while !started.load(Ordering::Acquire) {
                        thread::yield_now();
                    }
                }
            };
            tokens.spread(parts, work).len()
        };
        let free = async || {
            (tokio::time::timeout(Duration::ZERO, tokens.acquire()).await)
                .ok()
                .map(Result::unwrap)
        };
        let held = tokens.acquire().await.unwrap();
        let serving = context.serve(&dir, &name, 3).unwrap();
        assert_eq!(runs(usize::MAX), 3);
        assert_eq!(runs(2), 2);
        drop(held);
        assert_eq!(runs(usize::MAX), 4);
        drop(serving);

        let mut held = Vec::new();
        while let Some(token) = free().await {
            held.push(token);
        }
        assert_eq!(held.len(), tokens.count());
        let mut waiter = std::pin::pin!(tokens.acquire());
        assert!(poll_fn(|cx| Poll::Ready(waiter.as_mut().poll(cx).is_pending())).await);
        let serving = context.serve(&dir, &name, 1).unwrap();
        held.pop();
        let taken = tokio::time::timeout(Duration::from_secs(10), waiter).await;
        drop((
            taken.expect("the wait takes the token that returned").unwrap(),
            held,
            serving,
        ));
        let mut pool = Vec::new();
        while let Some(token) = free().await {
            pool.push(token);
        }
        assert_eq!(pool.len(), tokens.count());
    });
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A command must refuse to start if the host denies its hash key.
/// A fresh process under a kernel denial catches a panic or use of a predictable key.
#[cfg(all(target_os = "linux", not(fuzzing)))]
#[test]
fn a_refused_hash_key_stops_startup() {
    if crate::alone::alone("sys::rt::tests::a_refused_hash_key_stops_startup") {
        crate::sys::tests::deny(libc::SYS_getrandom, None);
        assert_eq!(super::admission_role(&[]), Some(std::process::ExitCode::FAILURE));
        assert_eq!(
            Runtime::new().unwrap_err().to_string(),
            "the host refused randomness for the hash key"
        );
    }
}
