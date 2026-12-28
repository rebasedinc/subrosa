//! `sr store`: `gc` runs one sweep of the store, with the roots of each live workspace.

use std::{
    io,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use super::query::{Answer, Request, machine_of, state_path};
use crate::{
    diagnostic::{Diagnostic, bytes},
    engine::{Engine, inputs::Variables},
    model::hash::{FastMap, FastSet},
    store::{Budgets, Cleaned, Idle, Mismatch, Roots, Stats, Store, Swept, Verified},
    sys::{process::startup, rt},
};

/// The longest wait of a sweep of a CI store for the flushes of the builds before it.
const FLUSHES: Duration = Duration::from_secs(300);

/// The variables that name one job of a CI service. A pass that keys its whole environment holds only in that job.
const JOB: [&str; 6] = [
    "BUILDKITE_BUILD_ID",
    "BUILD_BUILDID",
    "BUILD_NUMBER",
    "CIRCLE_BUILD_NUM",
    "CI_JOB_ID",
    "GITHUB_RUN_ID",
];

/// Held while a pass of the evictor of this process runs ([`evict`]). The close of a command waits for it
/// ([`collect`]).
static PASS: rt::Mutex<()> = rt::Mutex::new(());

/// One sweep of the store that the machine keys of `request` name. It waits for a sweep that
/// runs. With `ci`, it keeps what the last builds of each workspace used, and the rest goes at any age. The budget then
/// takes only blobs and sources. It first waits for each flush, so nothing changes the store that the job then saves.
/// SR5001 when no store is configured, SR1016 for a budget key that does not read, and SR5002 when the store fails.
pub async fn gc(runtime: &rt::Context, request: &Request<'_>, ci: bool) -> Answer<Swept> {
    let machine = match machine_of(runtime, request).await {
        Ok(machine) => machine,
        Err(errors) => return Answer::failed(errors),
    };
    let Some(root) = machine.store.clone() else {
        let error = Diagnostic::error("SR5001", "no store is configured, so subrosa has nothing to collect");
        return Answer::failed(vec![error.help("set the `store` key to a directory")]);
    };
    let store = Store::new(root);
    if ci && let Err(error) = flushed(&store).await {
        return Answer::failed(vec![failed(&error)]);
    }
    let endpoint = std::env::var_os(startup::VARIABLE);
    let held = store.clone();
    let run = runtime
        .blocking(0, move || {
            if let Some(endpoint) = endpoint {
                let lock = held.try_run_lock();
                startup::acknowledge(&endpoint, lock.is_ok())?;
                lock
            } else {
                held.run_lock()
            }
        })
        .await;
    let _run = match run {
        Ok(lock) => lock,
        Err(error) => return Answer::failed(vec![failed(&error)]),
    };
    Answer::done(
        sweep(runtime, store, machine.budget, request.env, ci)
            .await
            .map_err(|error| vec![failed(&error)]),
    )
}

/// Waits for the flush of each operation of `store` that ended, at most [`FLUSHES`].
async fn flushed(store: &Store) -> io::Result<()> {
    let deadline = Instant::now() + FLUSHES;
    while !store.operations(true)?.is_empty() {
        if Instant::now() >= deadline {
            return Err(io::ErrorKind::TimedOut.into());
        }
        rt::sleep(Duration::from_millis(10)).await;
    }
    Ok(())
}

/// Sweeps a store whose caller holds the sweep lock. The worker checks for an interrupt at each item.
async fn sweep(runtime: &rt::Context, store: Store, budget: Budgets, env: &Variables, ci: bool) -> io::Result<Swept> {
    let mut roots = roots(runtime, &store, env, ci).await;
    let (filesystem, _) = crate::sys::fs::free(store.root())?;
    let target = move |_, working| budget.budget(filesystem, Some(working)) / 5 * 4;
    runtime
        .blocking(usize::MAX, move || {
            crate::toolchain::inventory::protect(&store, &mut roots)?;
            store.sweep(&roots, target, ci, None)
        })
        .await
}

/// Accounts for the command's writes. A due sweep runs before a foreground command returns.
pub(super) async fn collect(
    runtime: &rt::Context,
    store: Store,
    budget: Budgets,
    (set, collect, background): (Vec<(String, String)>, bool, bool),
    env: &Variables,
) -> (bool, Option<Diagnostic>) {
    let kept = store.clone();
    let (due, over) = runtime.blocking(0, move || due(&kept, budget, collect)).await;
    if !due {
        return (false, over);
    }
    if background {
        return (runtime.blocking(0, move || start_sweep(&store, &set)).await, over);
    }
    let held = store.clone();
    let _lock = match runtime.blocking(0, move || held.try_run_lock()).await {
        Ok(lock) => lock,
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => return (false, over),
        Err(error) => return (false, Some(failed(&error))),
    };
    match sweep(runtime, store, budget, env, false).await {
        Ok(_) => (true, over),
        Err(error) => (false, Some(failed(&error))),
    }
}

/// Accounts for the bytes of the command. Gives whether a sweep is due and the warning for a command over budget.
fn due(store: &Store, budget: Budgets, collect: bool) -> (bool, Option<Diagnostic>) {
    // A pass of the evictor of this command can still run after its build, and it holds the lock of the sweep. The
    // close waits for its end, so that lock hides no sweep that is due, and the close reads the store that it left. The
    // wait ends with the pass: at its target, at its last item, or at an interrupt.
    drop(PASS.lock());
    let Ok((filesystem, free)) = crate::sys::fs::free(store.root()) else {
        return (false, None);
    };
    let grown = store.grown();
    let written = grown.iter().fold(0, |sum: u64, bytes| sum.saturating_add(*bytes));
    let now = crate::sys::fs::nanos(std::time::SystemTime::now()).unsigned_abs();
    let growth = match written {
        0 if !collect => None,
        0 => store.growth(),
        _ => match store.change_growth(now, |growth| growth.written = growth.written.saturating_add(written)) {
            Ok(growth) => Some(growth),
            // The next close of this process tries the record again.
            Err(_) => {
                for (class, bytes) in crate::store::Class::ALL.into_iter().zip(grown) {
                    store.grew(class, bytes);
                }
                None
            }
        },
    };
    let sweep = store.swept();
    let working = sweep.as_ref().and_then(|sweep| sweep.working_set());
    let size = budget.size(filesystem, working);
    let largest = (crate::store::Class::ALL.iter().zip(grown)).max_by_key(|(_, bytes)| *bytes);
    let over = (written > size).then(|| largest.map(|(class, bytes)| over(written, size, (class.name(), bytes))));
    let over = over.flatten();
    if !collect
        || crate::sys::fs::held(&store.gc("run"))
        || !store
            .due(
                sweep.as_ref(),
                (budget, filesystem),
                free,
                growth.unwrap_or_default(),
                now,
            )
            .unwrap_or(false)
    {
        return (false, over);
    }
    (true, over)
}

/// Starts an automatic sweep with the machine settings of its command.
fn start_sweep(store: &Store, set: &[(String, String)]) -> bool {
    let options: Vec<String> = set.iter().map(|(key, value)| format!("{key}={value}")).collect();
    let mut args = Vec::new();
    for option in &options {
        args.extend([std::ffi::OsStr::new("--set"), std::ffi::OsStr::new(option)]);
    }
    args.extend(["store", "gc"].map(std::ffi::OsStr::new));
    startup::start(&args, store.root()).unwrap_or(false)
}

/// SR5049: the command wrote `written` bytes into the store, more than its budget `size`. The class of `largest` holds
/// the largest part of them.
fn over(written: u64, size: u64, (class, largest): (&str, u64)) -> Diagnostic {
    let message = format!(
        "the command wrote {} into the store, more than its budget of {} (`store-size`)",
        bytes(written),
        bytes(size)
    );
    Diagnostic::warning("SR5049", message)
        .note(format!("{class} hold {} of it", bytes(largest)))
        .help("raise `store-size`, or write less, such as less debug information (`debug` in a profile)")
}

/// Makes headroom on each filesystem that a command writes, before it begins its operation:
/// that of `store`, and that of the workspace at `start`, which holds `target/`. Below `store-free` free bytes on the
/// filesystem of the store, one sweep runs in this process until it has twice `store-free`, and starts no removal after
/// 10 s. Above the floor, a quarter of `store-free`, it runs at most once in each quarter of `store-free` that the
/// filesystem lost since the last sweep, and it keeps the slots of each live workspace. It does not run while another
/// sweep runs. Then SR5020 for a filesystem below the floor.
pub(super) async fn headroom(
    runtime: &rt::Context,
    (store, start): (Option<&Store>, &Path),
    budget: Budgets,
    request: &Request<'_>,
) -> Result<(), Vec<Diagnostic>> {
    let free = |path: PathBuf| runtime.blocking(0, move || crate::sys::fs::free(&path));
    if let Some(store) = store
        && let Ok((filesystem, mut left)) = free(store.root().to_path_buf()).await
        && left < budget.free(filesystem)
    {
        let wanted = budget.free(filesystem);
        let below = left < wanted / 4;
        let held = store.clone();
        // A record of time 0 is of no sweep.
        let lost = runtime.blocking(0, move || match held.swept() {
            Some(sweep) if sweep.time > 0 && !below => sweep.free.saturating_sub(left),
            _ => u64::MAX,
        });
        let mut waiting = 0;
        if lost.await >= wanted / 4 && !crate::sys::fs::held(&store.gc("run")) {
            let mut roots = roots(runtime, store, request.env, false).await;
            // The next compile of a live workspace writes its slots again.
            roots.slots = !below;
            let (held, short) = (store.clone(), wanted.saturating_mul(2).saturating_sub(left));
            let swept = runtime.blocking(0, move || {
                let _run = held.run_lock()?;
                crate::toolchain::inventory::protect(&held, &mut roots)?;
                let deadline = Instant::now() + Duration::from_secs(10);
                held.sweep(&roots, |bytes, _| bytes.saturating_sub(short), false, Some(deadline))
            });
            // A sweep that fails leaves the check of the floor to decide.
            waiting = swept.await.map_or(0, |swept| swept.waiting);
            left = free(store.root().to_path_buf()).await.map_or(left, |(_, free)| free);
        }
        if left < wanted / 4 {
            let mut error = crate::exec::full(("store", store.root()), left, wanted / 4);
            if waiting > 0 {
                error = error.note(format!("{} wait for operations that run", bytes(waiting)));
            }
            return Err(vec![error]);
        }
    }
    match free(start.to_path_buf()).await {
        Ok((filesystem, left)) if left < budget.free(filesystem) / 4 => Err(vec![crate::exec::full(
            ("workspace", start),
            left,
            budget.free(filesystem) / 4,
        )]),
        _ => Ok(()),
    }
}

/// The output of `work`, a build of the command of `request`, while the evictor frees room in `store` beside it
/// ([`evict`]). The end of `work` drops the evictor. A pass that runs then ends on its thread.
pub(super) async fn beside<T>(
    runtime: &rt::Context,
    (store, budget, request): (&Store, Budgets, &Request<'_>),
    room: &crate::exec::Room,
    work: impl Future<Output = T>,
) -> T {
    let Err(output) = rt::until(work, evict(runtime, (store, budget, request), room)).await;
    output
}

/// Frees space in `store` while the command of `request` works. Each 250 ms it reads the free bytes of the filesystem,
/// and the estimate of the store: its bytes after the last sweep or pass, and what it grew since. That growth is the
/// larger of the bytes that this process sealed and the free bytes that the filesystem lost, because an incremental
/// slot grows with no seal. A pass starts when a build asks for room, or when the estimate passes 95% of the budget or
/// the filesystem has less than twice its floor, a quarter of `store-free`. Then the estimate must also be 5% of the
/// budget past the store after the last pass, so a store that no pass can bring down does not scan again at once. The
/// pass removes items until the store is at 90% of its budget, and below that by what the filesystem lacks of twice its
/// floor ([`Store::evict`]). Above the floor, a pass keeps the slots of each live workspace, unless a build asks for
/// room. It runs on its own thread, beside the build, and skips while another sweep holds the store. It never ends: its
/// caller drops it. A pass that runs then ends on its thread, and the close of the command waits for it ([`PASS`]).
async fn evict(
    runtime: &rt::Context,
    (store, budget, request): (&Store, Budgets, &Request<'_>),
    room: &crate::exec::Room,
) -> ! {
    // The count of writes starts now, also of those before the first check of space.
    let mut grown = store.growing();
    let interval = Duration::from_millis(250);
    rt::sleep(interval).await;
    let held = store.clone();
    let (swept, growth) = runtime.blocking(0, move || (held.swept(), held.growth())).await;
    let physical = swept.as_ref().map_or(0, |sweep| sweep.physical);
    let working = swept.and_then(|sweep| sweep.working_set());
    let mut base = growth.map_or(physical, |growth| growth.used(physical));
    let (mut next, mut lost) = (0, None);
    loop {
        let path = store.root().to_path_buf();
        if let Ok((filesystem, free)) = runtime.blocking(0, move || crate::sys::fs::free(&path)).await {
            let most = budget.budget(filesystem, working);
            let since = *lost.get_or_insert(free);
            let sealed = store.growing().saturating_sub(grown);
            let estimate = base.saturating_add(sealed.max(since.saturating_sub(free)));
            let lacks = (budget.free(filesystem) / 2).saturating_sub(free);
            let due = (estimate > most / 100 * 95 || lacks > 0) && estimate >= next;
            let asked = room.asked();
            if asked || due {
                let target = (most / 10 * 9).min(estimate.saturating_sub(lacks));
                let mut roots = roots(runtime, store, request.env, false).await;
                // As in the sweep before a command: the next compile of a live workspace writes its slots again.
                roots.slots = !asked && free >= budget.free(filesystem) / 4;
                grown = store.growing();
                let held = store.clone();
                let evicted = runtime
                    .evict(move || {
                        let _pass = PASS.lock();
                        let _run = held.try_run_lock()?;
                        crate::toolchain::inventory::protect(&held, &mut roots)?;
                        held.evict(&roots, target)
                    })
                    .await;
                if let Ok(evicted) = &evicted {
                    base = evicted.after;
                }
                let path = store.root().to_path_buf();
                lost = runtime
                    .blocking(0, move || crate::sys::fs::free(&path))
                    .await
                    .ok()
                    .map(|(_, free)| free);
                next = base.saturating_add(most / 20);
                // A build that asks during another pass waits for the next one, because this one can keep its slots. It
                // also waits while another process sweeps the store.
                if asked && !matches!(&evicted, Err(busy) if busy.kind() == io::ErrorKind::WouldBlock) {
                    room.ended(evicted.ok());
                }
            }
        }
        rt::sleep(interval).await;
    }
}

/// The bytes of each class of the store that the machine keys of `request` name, with the roots of each live workspace.
/// It removes nothing. SR5001 when no store is configured, SR1016 for a budget key that does
/// not read, and SR5002 when the store fails.
pub async fn stats(runtime: &rt::Context, request: &Request<'_>) -> Answer<Stats> {
    let machine = match machine_of(runtime, request).await {
        Ok(machine) => machine,
        Err(errors) => return Answer::failed(errors),
    };
    let Some(root) = machine.store.clone() else {
        let error = Diagnostic::error("SR5001", "no store is configured, so subrosa has nothing to count");
        return Answer::failed(vec![error.help("set the `store` key to a directory")]);
    };
    let store = Store::new(root);
    let mut roots = roots(runtime, &store, request.env, false).await;
    let filesystem = match crate::sys::fs::free(store.root()) {
        Ok((filesystem, _)) => filesystem,
        Err(error) => return Answer::failed(vec![failed(&error)]),
    };
    let budgets = machine.budget;
    let stats = runtime
        .blocking(0, move || {
            crate::toolchain::inventory::protect(&store, &mut roots)?;
            store.stats(&roots, (budgets, filesystem))
        })
        .await;
    Answer::done(stats.map_err(|error| vec![failed(&error)]))
}

/// Removes the workspace state, unlocked slots, path receipts, `.last` file, and `target/` directory.
/// A collection removes outputs after their last root goes. With no store, the command removes only `target/`.
/// A measured store counts the remaining allocations under its collection lock.
/// Returns discovery errors, SR1016 for an unreadable machine key, or SR5002 if locking or accounting fails.
pub async fn clean(runtime: &rt::Context, request: &Request<'_>) -> Answer<Cleaned> {
    let machine = match machine_of(runtime, request).await {
        Ok(machine) => machine,
        Err(errors) => return Answer::failed(errors),
    };
    let mut engine = Engine::new(runtime, request.env.clone());
    let root = match crate::project::find(runtime, &mut engine, request.start).await {
        Ok(root) => root,
        Err(errors) => return Answer::failed(errors),
    };
    let mut store = machine.store.map(Store::new);
    // A clean waits for a concurrent scan, at most one minute, and holds no file worker meanwhile.
    let guard = if let Some(held) = store.clone() {
        let claims = rt::Claims::new(1);
        let limit = Duration::from_secs(60);
        let deadline = Instant::now() + limit;
        let claim = claims
            .take(
                runtime,
                move || held.clean_lock().map(crate::sys::fs::LockFile::from),
                rt::sleep(limit),
            )
            .expect("one clean takes one collection lock");
        match claim.await {
            Ok(guard) => Some(guard),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                store = None;
                None
            }
            Err(_) if Instant::now() >= deadline => {
                return Answer::failed(vec![failed(&io::ErrorKind::TimedOut.into())]);
            }
            Err(error) => return Answer::failed(vec![failed(&error)]),
        }
    } else {
        None
    };
    let cleaned = runtime.blocking(0, move || {
        let _guard = guard;
        crate::store::clean(store.as_ref(), (&root.dir, &root.out()))
    });
    Answer::done(cleaned.await.map_err(|error| vec![failed(&error)]))
}

/// Verifies the store that the machine keys of `request` name. It holds an operation, so no
/// sweep moves what it reads, and it changes nothing. SR5001 when no store is configured, SR5021 at the first file that
/// does not verify, and SR5002 when the store fails.
pub async fn verify(runtime: &rt::Context, request: &Request<'_>) -> Answer<Verified> {
    let machine = match machine_of(runtime, request).await {
        Ok(machine) => machine,
        Err(errors) => return Answer::failed(errors),
    };
    let Some(root) = machine.store.clone() else {
        let error = Diagnostic::error("SR5001", "no store is configured, so subrosa has nothing to verify");
        return Answer::failed(vec![error.help("set the `store` key to a directory")]);
    };
    let store = Store::new(root);
    let verified = runtime.blocking(0, move || {
        let operation = store.begin(&crate::sys::fs::operation_id())?;
        let verified = store.verify();
        operation.end(&store, Vec::new(), !cfg!(windows))?;
        Ok::<_, io::Error>(verified)
    });
    Answer::done(match verified.await {
        Ok(Ok(verified)) => Ok(verified),
        Ok(Err(mismatch)) => Err(vec![mismatched(&mismatch)]),
        Err(error) => Err(vec![failed(&error)]),
    })
}

/// SR5021: the file of `mismatch` does not verify. A source tree names its repair. The first run of a build script of a
/// dependency can change the tree that each project shares. The next build acquires a tree that
/// is gone.
fn mismatched(mismatch: &Mismatch) -> Diagnostic {
    let mut error = Diagnostic::error("SR5021", format!("`{}` in the store does not verify", mismatch.file));
    if let Some(record) = &mismatch.record {
        error = error.note(format!("the record `{record}` names it"));
    }
    error = error.note(match &mismatch.digests {
        Some((found, named)) => format!("it has `{found}`, and `{named}` is expected"),
        None => "it does not open or decode".to_owned(),
    });
    match mismatch.file.starts_with("src-v1/") {
        true => error.help(format!(
            "remove the tree `{}` from the store, and the next build acquires it again",
            mismatch.file
        )),
        false => error,
    }
}

/// The roots of the store at `store`: each workspace whose `root` file names a project that
/// exists, and that a command used in the last 7 days, with the time of its `root` file as its last use. Such a root
/// holds the items that the inputs of its state of this build of subrosa watch, the view that its `.last` file names,
/// and each item that the last project file of its editor names. Then each component and file that such a view of a
/// toolchain holds, with the last use of the view. The state file of each workspace that exists stays. A workspace whose
/// activity lock a command holds is live, and keeps its items. Each other one is idle, also past 7 days, and a demotion
/// can take it (disk spec D7). With `ci`, each root holds its items as a live one does, but the test programs that the
/// next job does not need ([`unneeded`]). Then each other item goes, so each item stays when no state can name what the
/// last commands used ([`Roots::unread`]).
async fn roots(runtime: &rt::Context, store: &Store, env: &Variables, ci: bool) -> Roots {
    let held = store.clone();
    let (workspaces, real) = runtime.blocking(0, move || held.workspaces()).await;
    let (mut roots, build) = (Roots::default(), crate::store::build());
    let now = crate::sys::fs::nanos(std::time::SystemTime::now());
    let named = JOB.iter().any(|name| env.vars.contains_key(*name));
    let mut unshown = ci;
    for Workspace {
        id,
        root,
        target,
        held,
        used,
    } in workspaces
    {
        let path = state_path(&store.root().join("state"), &root, &build);
        roots
            .items
            .extend(store.item_at(real.as_deref(), &path).map(|state| (state, used)));
        let state = store.root().join("state").join(&id);
        roots.workspaces.insert(id.clone());
        let active = crate::store::active(&state);
        roots.unread |= ci && state.join(crate::store::UNSAVED).exists();
        if !active {
            roots.idle.push(Idle { used, state, target });
        }
        if !active && now.saturating_sub(used) > crate::store::IDLE {
            continue;
        }
        let live = active || ci;
        for name in held {
            roots.hold(name, used, live);
        }
        match load(runtime, &path, &build, env).await {
            Ok(Some(mut engine)) => {
                let mut programs = FastMap::default();
                if ci {
                    // A CI job saves no `target/`, so no program there needs the outputs of an old build.
                    engine.expire();
                    programs = unneeded(runtime, &mut engine, &id, named).await;
                }
                let watched = reached(runtime, &mut engine).await;
                // A large state drops on a worker, off the root.
                runtime.release(engine).await;
                let item = |path: &PathBuf| store.item_at(real.as_deref(), path);
                let gone: FastSet<String> = programs.keys().filter_map(item).collect();
                let kept = watched.iter().chain(programs.values()).filter_map(item);
                for name in kept.filter(|name| !gone.contains(name)) {
                    roots.hold(name, used, live);
                }
                unshown &= gone.is_empty();
            }
            // A workspace with no state of this build of subrosa roots nothing of it.
            Ok(None) => {}
            // A state that does not read can hold each item, so the sweep holds each one ([`Roots::unread`]).
            Err(()) => roots.unread = true,
        }
    }
    // A command can stop before its build, in a new checkout, after an update of subrosa, or after a move of the store.
    // The outputs in the store are then of builds that no state shows.
    roots.unread |= unshown && !roots.items.keys().any(|name| name.starts_with("out/"));
    // A view of a toolchain holds the components that its lock names, and their files.
    let areas = ["sysroots", "borrowed"].map(|area| format!("{}/{area}/", crate::store::TOOLCHAINS));
    let views: Vec<(PathBuf, i64, bool)> = (roots.items.iter())
        .filter(|(name, _)| areas.iter().any(|area| name.starts_with(area)))
        .map(|(name, &used)| (store.root().join(name), used, roots.live.contains(name)))
        .collect();
    let held = store.clone();
    let toolchains = runtime
        .blocking(0, move || {
            (views.into_iter())
                .map(|(view, used, live)| {
                    (
                        crate::toolchain::held_by(&held, std::slice::from_ref(&view)),
                        used,
                        live,
                    )
                })
                .collect::<Vec<_>>()
        })
        .await;
    for (paths, used, live) in toolchains {
        for name in paths.iter().filter_map(|path| store.item_at(real.as_deref(), path)) {
            roots.hold(name, used, live);
        }
    }
    roots.idle.sort_by_key(|idle| idle.used);
    roots
}

/// Each string value of the JSON document `json`, also a nested one. None for a document that does not read.
fn strings(json: &[u8]) -> Vec<String> {
    let mut found = Vec::new();
    let Ok(mut reader) = crate::format::json::Reader::new(json) else {
        return found;
    };
    while let Ok(Some(event)) = reader.next_event() {
        if let crate::format::json::Event::Str(text) = event {
            found.push(text.decode().into_owned());
        }
    }
    found
}

/// The output directory of each test program that the next CI job does not need, with the record of its result
/// ([`crate::exec::Program`]). Each saved build of `engine` must do without the program, as only that of `sr test` can.
async fn unneeded(
    runtime: &rt::Context,
    engine: &mut Engine,
    workspace: &str,
    named: bool,
) -> FastMap<PathBuf, PathBuf> {
    let (mut programs, mut needed) = (FastMap::default(), FastSet::default());
    for key in engine.keys::<crate::exec::Built>() {
        let Some(build) = engine.saved::<crate::exec::Built>(runtime, &key).await else {
            continue;
        };
        let (root, request, (mode, store)) = &key;
        let store = Store::new(store.clone());
        let plan = crate::plan::Plan::key(root, request, *mode);
        let plan = match request.tests {
            true => engine.saved::<crate::plan::Plan>(runtime, &plan).await,
            false => None,
        };
        let tests = plan.map_or_else(Vec::new, |plan| {
            crate::exec::programs((&plan, &engine.names().read()), (&store, workspace), &build)
        });
        let dirs = build.done().map(|done| store.path(&done.dir));
        needed.extend(dirs.filter(|dir| !tests.iter().any(|test| test.dir == *dir)));
        for test in tests {
            programs.entry(test.dir.clone()).or_insert(test);
        }
    }
    let programs = (programs.into_iter())
        .filter(|(dir, _)| !needed.contains(dir))
        .map(|(dir, test)| runtime.blocking(usize::MAX, move || Some((dir, test.unneeded(named)?))));
    rt::all(programs.collect()).await.into_iter().flatten().collect()
}

/// Each path that the state `engine` names. A saved build names its invocations even when an impure action could publish
/// no result record. It also names its outputs, because a later build that failed read other ones for the same actions.
pub(super) async fn reached(runtime: &rt::Context, engine: &mut Engine) -> Vec<PathBuf> {
    let mut paths = engine.watched();
    for key in engine.keys::<crate::exec::Built>() {
        if let Some(build) = engine.saved::<crate::exec::Built>(runtime, &key).await {
            let store = Store::new(key.2.1);
            for done in build.done().chain(build.docs.iter().flatten()) {
                paths.push(store.invocation_path(&done.invocation));
                paths.extend((!done.dir.is_empty()).then(|| store.path(&done.dir)));
            }
        }
    }
    paths
}

/// The engine state at `path` of this `build` of subrosa, or `None` when there is no such file. An error when the file
/// does not read or load, as when the bytes of the state reading are short in a busy process.
async fn load(runtime: &rt::Context, path: &Path, build: &str, env: &Variables) -> Result<Option<Engine>, ()> {
    let file = match std::fs::File::open(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        opened => opened.map_err(drop)?,
    };
    let size = file.metadata().map_err(drop)?.len();
    let env = env.without_tokens();
    let loaded = Engine::load(runtime, file, size, build, crate::project::QUERIES, env).await;
    loaded.map(Some).map_err(drop)
}

/// SR5002: the store failed.
pub(super) fn failed(error: &io::Error) -> Diagnostic {
    Diagnostic::error("SR5002", format!("the store failed: {error}"))
}

/// A workspace of the store whose `root` file names a project that exists.
#[derive(Debug)]
struct Workspace {
    /// Its ID: the digest of its root.
    id: String,
    root: PathBuf,
    /// The directory of its outputs: `target/` below the root, or the output directory of a trial.
    target: PathBuf,
    /// Each item that its `.last` file and the last project file of its editor name.
    held: Vec<String>,
    /// Its last use, in nanoseconds since the epoch: the modification time of its `root` file.
    used: i64,
}

impl Store {
    /// Each workspace of the store whose `root` file names the root of a project that exists, with that root. Its ID is
    /// the digest of the root. Each also gives the items that its `.last` file and the last project
    /// file of its editor name. Then the real path of the store.
    fn workspaces(&self) -> (Vec<Workspace>, Option<PathBuf>) {
        let real = crate::sys::fs::real(self.root()).ok();
        let dirs = std::fs::read_dir(self.root().join("state"))
            .into_iter()
            .flatten()
            .flatten();
        let workspaces = dirs.filter_map(|dir| {
            let id = dir.file_name().to_str()?.to_owned();
            let (root, target) = crate::store::workspace_paths(&dir.path(), &id)?;
            let last = crate::store::last_view(&id);
            let mut held = vec![last.clone()];
            if let Ok(view) = std::fs::read_to_string(self.path(&last)) {
                held.push(format!("{}/{}", crate::store::VIEWS, view.trim()));
            }
            let editor = std::fs::read(dir.path().join("editor")).unwrap_or_default();
            held.extend(
                strings(&editor)
                    .iter()
                    .filter_map(|text| self.item_at(real.as_deref(), Path::new(text))),
            );
            let modified = std::fs::metadata(dir.path().join("root")).and_then(|metadata| metadata.modified());
            let used = crate::sys::fs::nanos(modified.ok()?);
            Some(Workspace {
                id,
                root,
                target,
                held,
                used,
            })
        });
        (workspaces.collect(), real)
    }
}

/// Publishes staged team builds. Only the protected signing job receives the signing seed.
///
/// # Errors
///
/// SR5080 identifies a refused producer, incomplete handoff, invalid closure, or failed exchange.
pub async fn publish_team(runtime: &rt::Context, request: &Request<'_>) -> Answer<usize> {
    let machine = match machine_of(runtime, request).await {
        Ok(machine) => machine,
        Err(errors) => return Answer::failed(errors),
    };
    let push = async {
        use crate::project::config;
        if !crate::store::team::protected_branch() {
            return Err(io::Error::other("only a protected branch push can publish team builds"));
        }
        let setting = config::value(&machine.settings, "remote")
            .ok_or_else(|| io::Error::other("configure the remote endpoint and verifier key"))?;
        let stage = config::value(&machine.settings, "remote-stage")
            .ok_or_else(|| io::Error::other("configure the remote-stage handoff directory"))?;
        let remote = crate::store::team::Team::new(
            setting,
            true,
            None,
            std::sync::Arc::new(crate::sys::net::client::Net::new(machine.net)),
        )?;
        let seed = crate::store::team::seed("SUBROSA_REMOTE_SIGNING_KEY")?;
        remote.publish(runtime, Path::new(stage), seed).await
    };
    Answer::done(push.await.map_err(|e| vec![Diagnostic::error("SR5080", e.to_string())]))
}

/// Gives the public verifier of the signing job without opening a project or a network connection.
///
/// # Errors
///
/// SR5080 identifies an invalid namespace or signing seed.
pub fn team_verifier(namespace: &str) -> Result<String, Diagnostic> {
    crate::store::team::verifier("SUBROSA_REMOTE_SIGNING_KEY", namespace)
        .map(|key| key.to_string())
        .map_err(|e| Diagnostic::error("SR5080", e.to_string()))
}

/// The saved compiler queries name both borrowed installations and managed component sets.
/// Read them without starting a session, which would change the workspace's last use.
pub(super) async fn compiler_users(
    runtime: &rt::Context,
    store: &Store,
    env: &Variables,
    installs: &mut [crate::toolchain::inventory::Installation],
) {
    let held = store.clone();
    let (workspaces, _) = runtime.blocking(0, move || held.workspaces()).await;
    let build = crate::store::build();
    for workspace in workspaces {
        let path = state_path(&store.root().join("state"), &workspace.root, &build);
        let Ok(Some(mut engine)) = load(runtime, &path, &build, env).await else {
            // Unreadable or missing compiler state gives no evidence of use.
            continue;
        };
        let mut paths = crate::model::hash::FastSet::default();
        for key in engine.keys::<crate::toolchain::Find>() {
            if let Some(tool) = engine.saved::<crate::toolchain::Find>(runtime, &key).await {
                paths.insert(tool.sysroot.clone());
            }
        }
        for key in engine.keys::<crate::toolchain::inventory::Borrowed>() {
            if let Some(found) = engine
                .saved::<crate::toolchain::inventory::Borrowed>(runtime, &key)
                .await
                && let Some(view) = found.as_ref()
            {
                paths.insert(view.clone());
            }
        }
        for key in engine.keys::<crate::toolchain::Sysroot>() {
            if let Some(view) = engine.saved::<crate::toolchain::Sysroot>(runtime, &key).await {
                paths.insert((*view).clone());
            }
        }
        runtime.release(engine).await;
        for install in installs.iter_mut().filter(|install| paths.contains(&install.path)) {
            install.workspaces.push(workspace.root.clone());
            if install.managed {
                install.last_use = install.last_use.max(Some(workspace.used));
            }
        }
    }
    for install in installs {
        install.workspaces.sort_unstable();
    }
}
