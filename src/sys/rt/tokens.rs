//! The token pool of a root: the only CPU admission. Each child process holds a token while
//! it runs. During builds, the pool is a jobserver. Children acquire tokens for extra threads, and subrosa acquires
//! action tokens in the same way.

use std::{
    future::poll_fn,
    io,
    mem::DropGuard,
    path::Path,
    pin::pin,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering},
        mpsc,
    },
    task::Poll,
};

use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore, oneshot};

mod children;

use super::{Jobs, Lease, Mutex, Running, claims::Waiter, machine};
use crate::format::admission::{Choice, Class, Demand, Wait};

/// The most tokens that a jobserver serves. A fifo holds them all at once, far below the pipe capacity of each host.
pub const MOST_TOKENS: usize = 4096;

/// The least parts of work of [`Tokens::spread`], each about one [`LEAF`](crate::digest::LEAF) to hash, for which a
/// helper asks the machine for a slot. The slot comes after one round trip to the admission service and its custody,
/// and the work must outlast it.
const MACHINE_PARTS: usize = 8;

/// The CPU admission of a root: one token for each available core. A clone shares the pool.
#[derive(Clone, Debug)]
pub struct Tokens {
    pool: Arc<Semaphore>,
    count: usize,
    /// The jobserver that serves the pool while a build runs.
    served: Served,
    /// Wakes each wait for a token of the pool when the jobserver starts to serve.
    serving: Arc<Notify>,
    /// The threads of [`Tokens::spread`] that wait for work.
    helpers: Arc<Helpers>,
    /// The runtime of the root. A helper of [`Tokens::spread`] waits there for its machine slot.
    handle: tokio::runtime::Handle,
    machine: Arc<OnceLock<Arc<machine::Client>>>,
    machine_enabled: Arc<AtomicBool>,
    inherited: Arc<OnceLock<Arc<machine::Inherited>>>,
    /// The lender of the child jobservers of the root, while an action uses it.
    lender: children::Shared,
}

/// The jobserver that serves the pool, while one does.
type Served = Arc<Mutex<Option<Arc<Jobserver>>>>;

/// One run of [`Tokens::spread`] or [`Tokens::run`] on a helper thread.
type Job = Box<dyn FnOnce() + Send>;

/// The channel to a helper that waits for a run: the run, and its count as a job of the root.
type Helper = mpsc::Sender<(Job, Running)>;

/// Threads that each wait for one run of [`Tokens::spread`] or [`Tokens::run`] at a time. A spread starts a thread
/// only when no helper waits, because a thread start costs an output seal more CPU than its hash. Each run is a job of
/// the root until it returns. The root stops them as it drops.
#[derive(Debug)]
struct Helpers {
    /// The channel of each helper that waits for a run, or `None` once the root stopped them. Each helper wait uses a
    /// new channel without a sender held by that helper. Stopping closes the channel it awaits.
    waiting: Mutex<Option<Vec<Helper>>>,
    jobs: Arc<Jobs>,
    /// Each helper thread, which [`Helpers::stop`] joins.
    threads: Mutex<Vec<std::thread::JoinHandle<()>>>,
}

impl Helpers {
    /// Runs `job` on a helper that waits, or else on a new helper. A helper that cannot start returns the job, and so
    /// does a stopped root.
    fn run(self: &Arc<Self>, job: Job) -> Result<(), Job> {
        let mut job = (job, self.jobs.start());
        loop {
            let mut waiting = self.waiting.lock();
            let Some(waiting) = waiting.as_mut() else {
                return Err(job.0);
            };
            let Some(helper) = waiting.pop() else { break };
            match helper.send(job) {
                Ok(()) => return Ok(()),
                Err(mpsc::SendError(back)) => job = back,
            }
        }
        let (helper, mut jobs) = mpsc::channel::<(Job, Running)>();
        let helpers = Arc::clone(self);
        let thread = std::thread::Builder::new().stack_size(super::ROOT_STACK);
        let started = thread.name("sr-spread".to_owned()).spawn(move || {
            while let Ok((job, running)) = jobs.recv() {
                job();
                drop(running);
                let (helper, next) = mpsc::channel();
                match helpers.waiting.lock().as_mut() {
                    Some(waiting) => waiting.push(helper),
                    None => return,
                }
                jobs = next;
            }
        });
        let Ok(thread) = started else {
            return Err(job.0);
        };
        self.threads.lock().push(thread);
        helper.send(job).map_err(|mpsc::SendError((job, _))| job)
    }

    /// Ends each helper once its run returns, and waits for it.
    fn stop(&self) {
        drop(self.waiting.lock().take());
        let threads = std::mem::take(&mut *self.threads.lock());
        for thread in threads {
            // Shutdown waits for the worker to release its resources. There is no caller for a panic.
            drop(thread.join());
        }
    }
}

/// The token of a helper of [`Tokens::spread`]: an idle token, or local quota that asks the machine for an optional
/// slot until the receiver ends ([`Owner::admitted`]).
enum Spare {
    Held(Token),
    Asked(Box<Owner>, Arc<machine::Client>, oneshot::Receiver<()>),
}

/// One token. Dropping it returns the token.
#[derive(Debug)]
pub struct Token {
    owner: Arc<Owner>,
}

/// The local quota, native lease, invocation lock, and child account return together.
#[derive(Debug)]
struct Owner {
    paying: Mutex<Paying>,
    admission: Option<Backing>,
    reservation: Option<machine::Exclusive>,
    /// The invocation lock of the paid action. Native cleanup retains it with the quota.
    invocation: Option<Lease>,
    root: Tokens,
}

/// What an owner holds and pays for, under one lock.
#[derive(Debug)]
struct Paying {
    held: Held,
    account: Option<Arc<children::Children>>,
    /// The processes that the owner pays for now, each from its start to the end of its cleanup. The cases of one
    /// grant run at once under one owner.
    processes: usize,
    /// The processes whose cleanup goes on after their run ended. Each one keeps a token.
    cleaning: usize,
    /// The tokens that the grant gives back once the cleanups end that keep them.
    owed: usize,
    /// The count of a grant: the most tokens that it can hold ([`Token::more`]). 0 for a token of no grant.
    most: usize,
    /// The growths of the grant that wait for a token ([`Token::more`]). Each one holds its place in the count.
    growing: usize,
}

impl Paying {
    /// The lock of an owner that holds `held` and pays for no process yet.
    fn new(held: Held) -> Mutex<Self> {
        Mutex::new(Self {
            held,
            account: None,
            processes: 0,
            cleaning: 0,
            owed: 0,
            most: 0,
            growing: 0,
        })
    }

    /// Gives back each owed token that no process in cleanup keeps. Each kind of grant gives back only a token that it
    /// still holds.
    fn settle(&mut self, root: &Tokens) {
        while self.owed > self.cleaning {
            self.owed -= 1;
            match &mut self.held {
                Held::LocalGrant {
                    server: jobserver,
                    count,
                    ..
                } if *count > 0 => {
                    *count -= 1;
                    jobserver.give();
                    // Child accounts can borrow the local quota again, as after the drop of a shared grant.
                    root.wake_children();
                }
                // The token goes back to the pool or to the jobserver as it drops.
                Held::Grant(tokens) => drop(tokens.pop()),
                Held::LocalGrant { .. } | Held::Permit(..) | Held::Served(_) | Held::Case(_) => {}
            }
        }
    }
}

/// The paying owner of a token, held without its quota.
#[derive(Clone, Debug)]
pub(crate) struct Paid(std::sync::Weak<Owner>);

impl Paid {
    /// Whether a holder, such as unconfirmed native cleanup, still retains the paying owner.
    pub(crate) fn retained(&self) -> bool {
        self.0.strong_count() > 0
    }
}

/// Shared ownership keeps a process's counted reservation through its child jobserver's cleanup.
#[derive(Clone, Debug)]
enum Backing {
    Machine(Arc<machine::Lease>),
    Inherited(Arc<machine::Inherited>, Arc<machine::Client>),
}

impl Backing {
    fn alive(&self) -> bool {
        match self {
            Self::Machine(lease) => lease.alive(),
            Self::Inherited(parent, client) => parent.alive() && client.alive(),
        }
    }

    async fn lost(&self, context: &super::Context) {
        match self {
            Self::Machine(lease) => lease.lost().await,
            Self::Inherited(parent, client) => parent.lost(context, client).await,
        }
    }
}

impl Token {
    /// Prepare a compiler slot on its own token. A large copy must leave the file workers
    /// free for input checks and publication.
    pub(crate) async fn prepare<T: Send + 'static>(
        self,
        runtime: &super::Context,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> T {
        if super::interrupt::arrived() {
            super::yield_now().await;
        }
        let trace = runtime.trace().cloned();
        runtime
            .tokens()
            .run_admitted(self, move || super::trace::job(trace.as_deref(), "state", work))
            .await
    }

    /// Retains the complete paying owner through native cleanup.
    pub(crate) fn retained(&self) -> Self {
        Self {
            owner: Arc::clone(&self.owner),
        }
    }

    pub(crate) fn with_reservation(mut self, reservation: Option<machine::Exclusive>) -> Self {
        Arc::get_mut(&mut self.owner)
            .expect("a new token has one owner")
            .reservation = reservation;
        self
    }

    /// Retains the invocation lock of the paid action through native cleanup.
    pub(crate) fn with_invocation(mut self, lease: Option<Lease>) -> Self {
        Arc::get_mut(&mut self.owner)
            .expect("a new token has one owner")
            .invocation = lease;
        self
    }

    /// A handle on the paying owner of this token, which holds no quota.
    pub(crate) fn paid(&self) -> Paid {
        Paid(Arc::downgrade(&self.owner))
    }

    /// The preparation helper drops its token before returning the compiler state. Only the cleanup handle
    /// still refers to the owner. Restore that handle before launch and keep the original reservation.
    pub(crate) fn sample_as(&mut self, cleanup: &mut Option<Paid>, key: crate::digest::B3) {
        *cleanup = None;
        let owner = Arc::get_mut(&mut self.owner).expect("a prepared compiler owns its token");
        if let Some(Backing::Machine(lease)) = &mut owner.admission {
            let lease = Arc::get_mut(lease).expect("a compiler owns its machine lease");
            if let Some(unit) = &mut lease.unit {
                unit.key = key;
            }
        }
        *cleanup = Some(self.paid());
    }

    pub(crate) fn observe(&self, memory: crate::sys::process::Memory) {
        if let Some(Backing::Machine(lease)) = &self.owner.admission {
            lease.observe(memory);
        }
    }

    /// Each shared test tree borrows local CPU quota and owns a separate machine memory reservation.
    pub(crate) async fn test_process(
        &self,
        unit: crate::format::admission::Unit,
        priority: u64,
        wait: impl FnMut(Wait),
    ) -> io::Result<Self> {
        let root = &self.owner.root;
        let Some(client) = root.machine().filter(|_| self.owner.admission.is_none()) else {
            return Ok(self.retained());
        };
        let memory = client.acquire(root.case_demand(unit, priority), wait).await?;
        Ok(self.with_case(memory).1)
    }

    fn with_case(&self, memory: machine::Lease) -> (crate::digest::B3, Self) {
        let key = memory.unit.expect("each case memory lease has a unit").key;
        (
            key,
            Self {
                owner: Arc::new(Owner {
                    paying: Paying::new(Held::Case(self.retained())),
                    admission: Some(Backing::Machine(Arc::new(memory))),
                    reservation: None,
                    invocation: None,
                    root: self.owner.root.clone(),
                }),
            },
        )
    }

    /// The outer test owns the memory of each nested command that uses its implicit slot.
    #[cfg(unix)]
    pub(crate) fn test_memory(&self) -> bool {
        matches!(&self.owner.admission, Some(Backing::Machine(lease)) if lease.cores() == 0)
    }

    /// The process tree that this token pays for holds `bytes` now ([`machine::Lease::grow`]).
    pub(crate) fn grow(&self, bytes: u64) {
        if let Some(Backing::Machine(lease)) = &self.owner.admission {
            lease.grow(bytes);
        }
    }

    pub(crate) fn memory_estimate(&self) -> Option<u64> {
        match &self.owner.admission {
            Some(Backing::Machine(lease)) => Some(lease.memory),
            _ => None,
        }
    }

    pub(crate) fn alive(&self) -> bool {
        self.owner.admission.as_ref().is_none_or(Backing::alive)
    }

    pub(crate) async fn lost(&self, context: &super::Context) {
        match &self.owner.admission {
            Some(backing) => backing.lost(context).await,
            None => std::future::pending().await,
        }
    }

    /// Takes one more token for the grant of this token once one is free, as a waiter of the quota behind each older
    /// waiter. So a whole grant that waits before it gets each token first. Gives a token of the
    /// grant, or `None` when the grant holds its count.
    pub(crate) async fn more(&self) -> io::Result<Option<Token>> {
        // Each growth takes its place in the count before it waits. So two growths at once, or one that ends with an
        // error, never take the grant past its count.
        let local = {
            let mut paying = self.owner.paying.lock();
            let (held, local) = match &paying.held {
                Held::LocalGrant {
                    server: jobserver,
                    count,
                    ..
                } => (*count, jobserver.local.clone()),
                Held::Grant(held) => (held.len(), None),
                Held::Permit(..) | Held::Served(_) | Held::Case(_) => return Ok(None),
            };
            if held + paying.growing >= paying.most {
                return Ok(None);
            }
            paying.growing += 1;
            local
        };
        // The place goes back when the growth ends with no token: an error, or a drop of the growth by its caller.
        let place = DropGuard::new(&self.owner, |owner| {
            owner.paying.lock().growing -= 1;
        });
        let token = match local {
            Some(local) => {
                self.owner.root.take_local(&local, 1).await;
                None
            }
            None => Some(self.owner.root.request(self.owner.root.demand(0), |_| {}).await?),
        };
        DropGuard::dismiss(place);
        let mut paying = self.owner.paying.lock();
        paying.growing -= 1;
        let held = match &mut paying.held {
            Held::LocalGrant { count, .. } => {
                *count += 1;
                *count
            }
            Held::Grant(held) => {
                held.extend(token);
                held.len()
            }
            Held::Permit(..) | Held::Served(_) | Held::Case(_) => 1,
        };
        assert!(
            held + paying.growing <= paying.most,
            "a grant holds at most its count: {held} and {} growths of {}",
            paying.growing,
            paying.most
        );
        drop(paying);
        Ok(Some(self.retained()))
    }

    /// Gives back one token of the grant of this token, which the caller no longer uses. The
    /// token goes at once, unless a process in cleanup keeps it ([`Token::cleaning`]). Then it goes when that cleanup
    /// ends. A token of no grant gives back nothing. The drop of the owner returns each other token.
    pub(crate) fn give_back(&self) {
        let mut paying = self.owner.paying.lock();
        paying.owed += 1;
        paying.settle(&self.owner.root);
    }

    /// Counts a process of this owner whose cleanup goes on after its run ended. The owner keeps a token
    /// for it until [`Token::cleaned`].
    pub(crate) fn cleaning(&self) {
        let mut paying = self.owner.paying.lock();
        if let Held::Case(cpu) = &paying.held {
            cpu.cleaning();
        }
        paying.cleaning += 1;
    }

    /// Ends the count of [`Token::cleaning`] for one process. Each owed token that no other cleanup keeps goes back.
    pub(crate) fn cleaned(&self) {
        let mut paying = self.owner.paying.lock();
        if let Held::Case(cpu) = &paying.held {
            cpu.cleaned();
        }
        paying.cleaning = paying.cleaning.saturating_sub(1);
        paying.settle(&self.owner.root);
    }
}
#[derive(Debug)]
enum Held {
    /// A token of the pool, and the jobserver slot of the pool, which takes the token when one serves.
    Permit(Option<OwnedSemaphorePermit>, Served),
    Served(Arc<Jobserver>),
    /// A shared grant returns local quota and wakes children that can borrow it.
    LocalGrant {
        server: Arc<Jobserver>,
        count: usize,
        /// A capped case keeps its thread place through native cleanup.
        _cap: Option<OwnedSemaphorePermit>,
    },
    /// The tokens of a grant. Each token that the grant gives back leaves it.
    Grant(Vec<Token>),
    /// The local CPU grant of one separately accounted test process.
    Case(Token),
}

impl Owner {
    /// The token of this local quota ([`Tokens::quota`]) with an optional slot of the machine `client`, which never
    /// waits in the machine queue. None when the machine has no spare slot. The quota goes back with no token.
    async fn admitted(mut self, client: &machine::Client) -> io::Result<Option<Token>> {
        let Some(lease) = client.optional(self.root.demand(0)).await? else {
            return Ok(None);
        };
        self.admission = Some(Backing::Machine(Arc::new(lease)));
        Ok(Some(Token { owner: Arc::new(self) }))
    }
}

impl Drop for Owner {
    fn drop(&mut self) {
        let paying = self.paying.get_mut();
        if let Some(account) = paying.account.take() {
            // The serve task of a lender that this stop ends gives its slots back. No drop waits for it.
            drop(account.stop());
        }
        let held = &mut paying.held;
        match held {
            Held::Served(server) => server.give(),
            Held::LocalGrant {
                server: jobserver,
                count,
                ..
            } => {
                for _ in 0..*count {
                    jobserver.give();
                }
            }
            Held::Grant(tokens) => tokens.clear(),
            Held::Case(_) => {}
            // A token of the pool that returns while the jobserver serves goes to the jobserver, which counted it out.
            // The pool keeps it until the jobserver stops, so no wait for the pool takes it a second time.
            Held::Permit(permit, served) => {
                let served = served.lock();
                if let (Some(jobserver), Some(permit)) = (served.as_ref(), permit.take()) {
                    permit.forget();
                    jobserver.returned();
                }
            }
        }
        // A refused machine request returns local quota without making machine capacity available. A shared grant
        // returns local quota only, and child accounts can borrow it again.
        if self.admission.is_some() || !self.root.machine_enabled() || matches!(held, Held::LocalGrant { .. }) {
            self.root.wake_children();
        }
    }
}

impl Tokens {
    /// Shared root tests draw CPU from the command and memory from the machine.
    pub(crate) fn owns_test_quota(&self) -> bool {
        self.machine().is_some() && self.inherited().is_none()
    }

    /// One running case needs one local CPU place and one machine memory grant. Release the local place on
    /// a native wait so another binary can list its cases. Never keep a memory grant while waiting for CPU.
    pub(crate) async fn case_slot(
        &self,
        demand: (crate::format::admission::Unit, u64),
        cap: Option<&Arc<Semaphore>>,
        mut offers: impl FnMut(usize) -> Vec<Choice>,
        changed: &Notify,
        mut wait: impl FnMut(Wait),
    ) -> io::Result<(crate::digest::B3, Token, Token)> {
        let client = self.machine().expect("case selection needs machine admission");
        let server = self.served.lock().clone().expect("the command serves its local quota");
        let local = server.local.as_ref().expect("the root owns its local quota");
        loop {
            let cap_place = match cap {
                Some(cap) => Some(Arc::clone(cap).acquire_owned().await.map_err(io::Error::other)?),
                None => None,
            };
            self.take_local(local, 1).await;
            let cpu = |permit| Token {
                owner: Arc::new(self.local_owner(Held::LocalGrant {
                    server: Arc::clone(&server),
                    count: 1,
                    _cap: permit,
                })),
            };
            let mut place = Some(cpu(cap_place));
            let (memory, _) = client
                .choose(
                    self.case_demand(demand.0, demand.1),
                    &mut offers,
                    Some(changed),
                    |reason| {
                        drop(place.take());
                        wait(reason);
                    },
                )
                .await?;
            let held = place.or_else(|| {
                let permit = match cap {
                    Some(cap) => Some(Arc::clone(cap).try_acquire_owned().ok()?),
                    None => None,
                };
                local.try_acquire().ok()?.forget();
                Some(cpu(permit))
            });
            if let Some(cpu) = held {
                let (key, child) = cpu.with_case(memory);
                return Ok((key, cpu, child));
            }
            // A competing local job won the released place. Drop its provisional lease before waiting again.
            drop(memory);
        }
    }

    /// Takes currently idle machine capacity for a test thread. It never queues for required capacity.
    pub(crate) async fn optional(&self) -> io::Result<Option<Token>> {
        let Some(client) = self.machine.get() else {
            return Ok(self.idle());
        };
        match self.quota() {
            Some(quota) => quota.admitted(client).await,
            None => Ok(None),
        }
    }

    /// Local job quota that is free now, with no wait, which still needs an optional machine slot
    /// ([`Owner::admitted`]). None in a nested root, which holds only the slot of its caller. None also before the
    /// build sets its jobs bound: early work beside the plan keeps only its implicit slot.
    fn quota(&self) -> Option<Owner> {
        if self.inherited.get().is_some() {
            return None;
        }
        let jobserver = self.served.lock().clone()?;
        jobserver.local.as_ref()?.try_acquire().ok()?.forget();
        Some(self.local_owner(Held::Served(jobserver)))
    }

    fn local_owner(&self, held: Held) -> Owner {
        Owner {
            paying: Paying::new(held),
            admission: None,
            reservation: None,
            invocation: None,
            root: self.clone(),
        }
    }

    /// Takes a grant of test threads of `count` tokens. A `whole` grant waits until each of its
    /// tokens is free, as a case of a group with `cores` and an exclusive run need. Another grant waits for one token,
    /// takes each other token that is free at once, and takes more later through [`Token::more`]. Each wait is a waiter
    /// of the quota in its order, so a token that comes free goes to the oldest waiter, and no grant starves. Waiting
    /// retains no machine slot or incomplete local grant. Only an exclusive grant holds machine CPU slots.
    /// Each shared case reserves its own memory. A nested command borrows the case's CPU and runs within its tree.
    /// An exclusive run takes the machine reservation of its benchmark after it receives the CPU slots.
    pub(crate) async fn grant(
        &self,
        (count, whole): (usize, bool),
        mut demand: Demand,
        mut wait: impl FnMut(Wait),
        reservation: impl Future<Output = io::Result<Option<machine::Exclusive>>>,
    ) -> io::Result<Vec<Token>> {
        let count = count.clamp(1, self.count());
        let whole = whole || demand.class == Class::Exclusive;
        let served = self.served.lock().clone();
        let local = served.as_ref().and_then(|jobserver| jobserver.local.as_ref());
        let held = if let (Some(jobserver), Some(local)) = (served.as_ref(), local) {
            let first = if whole { count } else { 1 };
            self.take_local(local, u32::try_from(first).map_err(io::Error::other)?)
                .await;
            let mut taken = first;
            while taken < count
                && let Ok(free) = local.try_acquire()
            {
                free.forget();
                taken += 1;
            }
            Held::LocalGrant {
                server: Arc::clone(jobserver),
                count: taken,
                _cap: None,
            }
        } else {
            let mut held = vec![self.request(demand.clone(), &mut wait).await?];
            while held.len() < count {
                let next = match whole {
                    true => Some(self.request(demand.clone(), &mut wait).await?),
                    false => self.idle(),
                };
                let Some(next) = next else { break };
                held.push(next);
            }
            Held::Grant(held)
        };
        let taken = match &held {
            Held::LocalGrant { count: taken, .. } => *taken,
            Held::Grant(held) => held.len(),
            Held::Permit(..) | Held::Served(_) | Held::Case(_) => 1,
        };
        let mut owner = Owner {
            paying: Paying::new(held),
            admission: None,
            reservation: None,
            invocation: None,
            root: self.clone(),
        };
        if let Held::Grant(tokens) = &owner.paying.get_mut().held {
            owner.admission = tokens.first().and_then(|token| token.owner.admission.clone());
        } else if let Some(client) = self.machine.get() {
            demand.cores = u16::try_from(count).map_err(io::Error::other)?;
            owner.admission = match self.inherited.get() {
                Some(parent) => Some(Backing::Inherited(Arc::clone(parent), Arc::clone(client))),
                None if demand.class != Class::Exclusive => None,
                None => Some(Backing::Machine(Arc::new(client.acquire(demand, wait).await?))),
            };
        }
        owner.reservation = reservation.await?;
        owner.paying.get_mut().most = count;
        let token = Token { owner: Arc::new(owner) };
        Ok((0..taken).map(|_| token.retained()).collect())
    }

    pub(super) fn new(count: usize, jobs: Arc<Jobs>, handle: tokio::runtime::Handle) -> Self {
        Self {
            pool: Arc::new(Semaphore::new(count)),
            count,
            served: Arc::new(Mutex::new(None)),
            serving: Arc::default(),
            helpers: Arc::new(Helpers {
                waiting: Mutex::new(Some(Vec::new())),
                jobs,
                threads: Mutex::default(),
            }),
            handle,
            machine: Arc::new(OnceLock::new()),
            machine_enabled: Arc::new(AtomicBool::new(false)),
            inherited: Arc::new(OnceLock::new()),
            lender: Arc::default(),
        }
    }

    /// Ends each helper thread, once its run returns. The root stops them as it drops.
    pub(super) fn stop(&self) {
        self.helpers.stop();
        if let Some(machine) = self.machine.get() {
            machine.stop();
        }
    }

    pub(super) fn enable_machine(&self) {
        self.machine_enabled.store(true, Ordering::Release);
    }

    pub(crate) fn machine_enabled(&self) -> bool {
        self.machine_enabled.load(Ordering::Acquire)
    }

    pub(super) fn machine(&self) -> Option<&Arc<machine::Client>> {
        self.machine.get()
    }

    pub(super) fn inherited(&self) -> Option<&Arc<machine::Inherited>> {
        self.inherited.get()
    }

    pub(super) fn inherit(&self, parent: Option<Arc<machine::Inherited>>) -> io::Result<()> {
        if let Some(parent) = parent {
            let count = u32::try_from(self.count.saturating_sub(1)).map_err(io::Error::other)?;
            Arc::clone(&self.pool)
                .try_acquire_many_owned(count)
                .map_err(io::Error::other)?
                .forget();
            self.inherited
                .set(parent)
                .map_err(|_| io::Error::other("the root already has an inherited reservation"))?;
        }
        Ok(())
    }

    fn wake_children(&self) {
        if let Some((lender, _)) = &*self.lender.lock() {
            lender.available();
        }
    }

    /// Queues for local quota before it asks the child jobserver to return loans.
    async fn take_local(&self, local: &Semaphore, count: u32) {
        let mut permits = pin!(local.acquire_many(count));
        let first = poll_fn(|cx| Poll::Ready(permits.as_mut().poll(cx))).await;
        let taken = match first {
            Poll::Ready(taken) => taken,
            Poll::Pending => {
                let _wait = self.lender.lock().as_ref().map(|(lender, _)| lender.waiter());
                permits.await
            }
        };
        taken.expect("local job quota stays open").forget();
    }

    pub(super) fn set_machine(&self, client: Arc<machine::Client>) -> io::Result<()> {
        self.machine
            .set(client)
            .map_err(|_| io::Error::other("the runtime already has a machine CPU account"))
    }

    fn case_demand(&self, unit: crate::format::admission::Unit, priority: u64) -> Demand {
        let mut demand = self.demand(0);
        demand.cores = 0;
        demand.unit = Some(unit);
        demand.priority = priority;
        demand
    }

    pub(crate) fn demand(&self, memory: u64) -> Demand {
        Demand {
            cores: 1,
            memory,
            priority: 0,
            class: self.machine.get().map_or(Class::Ordinary, |client| client.class()),
            unit: None,
        }
    }

    /// The number of tokens.
    pub fn count(&self) -> usize {
        if self.inherited.get().is_some() { 1 } else { self.count }
    }

    /// Waits for a token, in FIFO order: from the jobserver while one serves, or else from the pool. A token of the
    /// jobserver that is free now needs no wait for its helper thread. A wait for the pool goes to the jobserver when
    /// it starts to serve. The rest of the command waits for this process, such as a probe of rustc, and the length of
    /// that critical path is not known. So the process goes before each action that waits for the machine.
    pub async fn acquire(&self) -> io::Result<Token> {
        let demand = Demand {
            priority: u64::MAX,
            ..self.demand(640 * 1024 * 1024)
        };
        self.request(demand, |_| {}).await
    }

    /// Waits for local job quota, then machine capacity. A wait owns no native machine slot.
    pub(crate) async fn request(&self, demand: Demand, wait: impl FnMut(Wait)) -> io::Result<Token> {
        self.choose(demand, |_| Vec::new(), None, wait)
            .await
            .map(|(token, _)| token)
    }

    /// One local place waits for one machine grant, also when a smaller action can take it.
    pub(crate) async fn choose(
        &self,
        demand: Demand,
        alternatives: impl FnMut(usize) -> Vec<Choice>,
        changed: Option<&tokio::sync::Notify>,
        wait: impl FnMut(Wait),
    ) -> io::Result<(Token, Option<Choice>)> {
        let mut owner = self.local_slot().await?;
        let mut selected = None;
        owner.admission = match (self.machine.get(), self.inherited.get()) {
            (None, _) => None,
            (Some(client), Some(parent)) => Some(Backing::Inherited(Arc::clone(parent), Arc::clone(client))),
            (Some(client), None) => {
                let (lease, choice) = client.choose(demand, alternatives, changed, wait).await?;
                selected = choice;
                Some(Backing::Machine(Arc::new(lease)))
            }
        };
        Ok((Token { owner: Arc::new(owner) }, selected))
    }

    /// A preview runs a complete `sr` command. It takes its own machine leases for its actions.
    /// An import inside an action must still pass that action's reservation to the preview.
    pub(crate) async fn preview(&self) -> io::Result<Token> {
        if self.inherited().is_some() {
            return self.acquire().await;
        }
        Ok(Token {
            owner: Arc::new(self.local_slot().await?),
        })
    }

    /// Waits for the local job quota of one token.
    async fn local_slot(&self) -> io::Result<Owner> {
        if self.machine_enabled() && self.machine.get().is_none() {
            return Err(io::Error::other("machine admission is not initialized"));
        }
        let held = loop {
            let mut serving = pin!(self.serving.notified());
            serving.as_mut().enable();
            let served = self.served.lock().clone();
            if let Some(jobserver) = served {
                if let Some(local) = &jobserver.local {
                    self.take_local(local, 1).await;
                } else if !jobserver.host.take_idle() {
                    jobserver.take().await;
                }
                break Held::Served(jobserver);
            }
            let mut pool = pin!(Arc::clone(&self.pool).acquire_owned());
            let permit = poll_fn(|cx| match pool.as_mut().poll(cx) {
                Poll::Ready(permit) => Poll::Ready(Some(permit.expect("admission stays open"))),
                Poll::Pending => serving.as_mut().poll(cx).map(|()| None),
            })
            .await;
            if let Some(permit) = permit {
                break Held::Permit(Some(permit), Arc::clone(&self.served));
            }
        };
        Ok(self.local_owner(held))
    }

    /// Whether a job has enough parts to request a helper.
    pub(crate) fn can_spread(&self, parts: usize) -> bool {
        parts >= if self.machine.get().is_some() { MACHINE_PARTS } else { 2 }
    }

    /// Runs `work` on this thread, and on one more helper thread for each spare token, at most `parts` runs in all.
    /// `work` has `parts` parts, each about one [`LEAF`](crate::digest::LEAF) to hash. A spare token is an idle token. Under machine
    /// admission, it is free local quota and an optional machine slot (`Tokens::optional`), for work of at least
    /// `MACHINE_PARTS` parts. Its helper asks for the slot while this thread runs, and runs once the slot comes. The
    /// end of the run of this thread ends each request with no answer, so no wait for the service follows. So `work`
    /// takes its parts from shared state, and a run that starts late takes fewer. Each helper holds its token while it
    /// runs, and gives it back before its result returns. Returns the result of each run, once each run ends.
    pub fn spread<T: Send + 'static>(&self, parts: usize, work: impl Fn() -> T + Send + Sync + 'static) -> Vec<T> {
        if !self.can_spread(parts) {
            return vec![work()];
        }
        let work = Arc::new(work);
        let (done, results) = mpsc::channel();
        // The drop of each sender ends the request of one helper for its machine slot.
        let mut ends = Vec::new();
        let mut helpers = 0;
        while helpers + 1 < parts {
            let spare = match self.machine.get() {
                None => self.idle().map(Spare::Held),
                Some(client) => self.quota().map(|quota| {
                    let (end, ended) = oneshot::channel::<()>();
                    ends.push(end);
                    Spare::Asked(Box::new(quota), Arc::clone(client), ended)
                }),
            };
            let Some(spare) = spare else { break };
            let (run, done, handle) = (Arc::clone(&work), done.clone(), self.handle.clone());
            let job: Job = Box::new(move || {
                let token = match spare {
                    Spare::Held(token) => Some(token),
                    // A slot that comes after the end goes back unused. A failed request leaves the work to the other
                    // runs, and the next required request of the root meets the same failure.
                    Spare::Asked(quota, client, ended) => {
                        let admitted = handle.block_on(super::until(ended, (*quota).admitted(&client)));
                        admitted.ok().and_then(Result::ok).flatten()
                    }
                };
                let result = token.map(|token| {
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run()));
                    drop(token);
                    result
                });
                drop(run);
                // A spread whose own run panicked waits for no result.
                done.send(result).unwrap_or_default();
            });
            // A helper that cannot start drops the job, which gives its token back, and fewer threads run.
            if self.helpers.run(job).is_err() {
                break;
            }
            helpers += 1;
        }
        drop(done);
        let mut ran = vec![work()];
        drop(ends);
        for result in results.iter().take(helpers).flatten() {
            ran.push(result.unwrap_or_else(|panic| std::panic::resume_unwind(panic)));
        }
        ran
    }

    /// Runs `work` on a token-holding helper and returns the token before the result. Lets the root overlap CPU work
    /// with other work. It waits for the token as [`Tokens::acquire`] does. A helper that cannot start
    /// runs `work` on this thread. A panic of `work` resumes here.
    ///
    /// # Errors
    ///
    /// Returns a host admission error before `work` runs.
    pub async fn run<T: Send + 'static>(&self, work: impl FnOnce() -> T + Send + 'static) -> io::Result<T> {
        let token = self.request(self.demand(0), |_| {}).await?;
        Ok(self.run_admitted(token, work).await)
    }

    /// Runs `work` on a helper with no token, and does not wait for it. It runs here when no helper can start. The
    /// caller bounds the runs that it starts, and the root waits for each one before it exits.
    pub(crate) fn detach(&self, work: impl FnOnce() + Send + 'static) {
        if let Err(job) = self.helpers.run(Box::new(work)) {
            job();
        }
    }

    /// Keep admission until the helper finishes, even if the caller cancels its wait.
    async fn run_admitted<T: Send + 'static>(&self, token: Token, work: impl FnOnce() -> T + Send + 'static) -> T {
        let (done, result) = tokio::sync::oneshot::channel();
        let job: Job = Box::new(move || {
            let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work));
            drop(token);
            // The caller can cancel its wait. The finished job has already released its token.
            drop(done.send(ran));
        });
        if let Err(job) = self.helpers.run(job) {
            job();
        }
        let ran = result.await.expect("a run sends its result");
        ran.unwrap_or_else(|panic| std::panic::resume_unwind(panic))
    }

    /// A token that is free now, with no wait, or none. A waiter takes each token that becomes free, so a free token is
    /// one that nothing waits for.
    pub(crate) fn idle(&self) -> Option<Token> {
        if self.machine_enabled() {
            return None;
        }
        let served = self.served.lock().clone();
        match served {
            Some(jobserver) => jobserver.host.take_idle().then(|| Token {
                owner: Arc::new(Owner {
                    reservation: None,
                    paying: Paying::new(Held::Served(jobserver)),
                    admission: None,
                    invocation: None,
                    root: self.clone(),
                }),
            }),
            None => (Arc::clone(&self.pool).try_acquire_owned().ok()).map(|permit| Token {
                owner: Arc::new(Owner {
                    reservation: None,
                    paying: Paying::new(Held::Permit(Some(permit), Arc::clone(&self.served))),
                    admission: None,
                    invocation: None,
                    root: self.clone(),
                }),
            }),
        }
    }
}

impl super::Context {
    /// Serves `tokens` tokens as a jobserver in the directory `dir`, named `name` on Windows, until the guard drops.
    /// It serves at once. Takes free pool tokens immediately. Outstanding tokens transfer to the jobserver on return.
    /// Tokens never count twice, and calls never wait for each other.
    ///
    /// # Errors
    ///
    /// The fifo or semaphore cannot be created.
    pub fn serve(&self, dir: &Path, name: &str, tokens: usize) -> io::Result<Serving<'_>> {
        let root = &self.tokens;
        let tokens = tokens.clamp(1, MOST_TOKENS);
        let tokens = if root.machine_enabled() {
            tokens.min(root.count())
        } else {
            tokens
        };
        // No token of the pool returns while this holds the slot of the jobserver.
        let mut served = root.served.lock();
        let permits = loop {
            let free = u32::try_from(root.pool.available_permits()).unwrap_or(u32::MAX);
            // A wait can take a token meanwhile. The pool never closes.
            if let Ok(permits) = Arc::clone(&root.pool).try_acquire_many_owned(free) {
                break permits;
            }
        };
        let out = root.count().saturating_sub(permits.num_permits()).min(tokens);
        let jobserver = Arc::new(Jobserver::create(dir, name, tokens, out, root.machine_enabled())?);
        *served = Some(Arc::clone(&jobserver));
        drop(served);
        root.serving.notify_waiters();
        root.wake_children();
        Ok(Serving {
            tokens: root,
            jobserver,
            _permits: permits,
        })
    }
}

/// A jobserver that serves the pool, until it drops.
#[derive(Debug)]
pub struct Serving<'t> {
    tokens: &'t Tokens,
    jobserver: Arc<Jobserver>,
    _permits: OwnedSemaphorePermit,
}

impl Serving<'_> {
    /// Child `MAKEFLAGS`, as Cargo supplies it. Uses two inherited Unix descriptors or a Windows semaphore name.
    #[must_use]
    pub fn makeflags(&self) -> &str {
        &self.jobserver.flags
    }
}

impl Drop for Serving<'_> {
    fn drop(&mut self) {
        *self.tokens.served.lock() = None;
        self.jobserver.stop();
        // Each token of the pool that returned to the jobserver goes back to the pool.
        let returned = self.jobserver.returned.load(Ordering::Acquire);
        self.tokens
            .pool
            .add_permits(usize::try_from(returned).unwrap_or(usize::MAX));
    }
}

/// One jobserver and the helper thread that waits for its tokens. A token that `sr` takes goes back through `give`.
#[derive(Debug)]
struct Jobserver {
    /// The value of `MAKEFLAGS` for a child.
    flags: String,
    /// Each wait for a token, which the helper thread answers in order.
    requests: Mutex<Option<mpsc::Sender<oneshot::Sender<()>>>>,
    host: host::Pool,
    /// The tokens of the pool that were out when it started to serve, and that it does not hold yet.
    owed: AtomicUsize,
    /// The tokens of the pool that returned to it.
    returned: AtomicU32,
    /// Mandatory action quota in machine mode. Child bytes stay empty until machine-backed optional borrowing serves them.
    local: Option<Arc<Semaphore>>,
    count: usize,
    helper: Mutex<Option<Waiter>>,
}

impl Jobserver {
    /// A jobserver of `tokens` tokens, of which `out` are tokens of the pool that are out: each comes when it returns.
    fn create(dir: &Path, name: &str, tokens: usize, out: usize, machine: bool) -> io::Result<Self> {
        let (host, flags) = host::Pool::create(dir, name, (if machine { 0 } else { tokens - out }, tokens))?;
        let (requests, waits) = mpsc::channel::<oneshot::Sender<()>>();
        let pool = host.clone();
        let helper = if machine {
            None
        } else {
            Some(Waiter::start("sr-jobserver", move |cancel| {
                for wait in waits {
                    if pool.wait(cancel).is_err() {
                        return;
                    }
                    // A wait that ended before its token came gives the token back.
                    if wait.send(()).is_err() {
                        pool.give();
                    }
                }
            })?)
        };
        Ok(Self {
            flags,
            requests: Mutex::new(Some(requests)),
            host,
            owed: AtomicUsize::new(out),
            returned: AtomicU32::new(0),
            local: machine.then(|| Arc::new(Semaphore::new(tokens - out))),
            count: tokens,
            helper: Mutex::new(helper),
        })
    }

    /// A token of the pool returned: the jobserver holds it when it was out at the start.
    fn returned(&self) {
        self.returned.fetch_add(1, Ordering::AcqRel);
        if self
            .owed
            .try_update(Ordering::AcqRel, Ordering::Acquire, |owed| owed.checked_sub(1))
            .is_ok()
        {
            self.give();
        }
    }

    /// Waits for a token. A jobserver that stopped gives none, so the wait never ends.
    async fn take(&self) {
        let (sender, receiver) = oneshot::channel();
        let sent = (self.requests.lock().as_ref()).is_some_and(|requests| requests.send(sender).is_ok());
        if !sent || receiver.await.is_err() {
            std::future::pending::<()>().await;
        }
    }

    fn give(&self) {
        match &self.local {
            Some(local) => local.add_permits(1),
            None => self.host.give(),
        }
    }

    /// Ends the helper thread after its current wait, and removes the fifo or semaphore of the host.
    fn stop(&self) {
        self.requests.lock().take();
        self.host.remove();
        let helper = self.helper.lock().take();
        drop(helper);
    }
}

/// The ordinary child jobserver, or the private implicit place of a Unix case.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum CaseStart {
    #[default]
    Ordinary,
    #[cfg(target_os = "macos")]
    Helper,
    #[cfg(unix)]
    Direct,
}

/// Establishes the case scope before user code can start a nested command.
/// An empty jobserver pipe gives the case its one implicit place and no spare places.
#[cfg(unix)]
pub(crate) fn start_case(
    scope: &std::path::Path,
    command: &mut std::process::Command,
) -> io::Result<(std::io::PipeReader, std::io::PipeWriter)> {
    use std::os::fd::AsRawFd;
    if !scope
        .file_name()
        .and_then(std::ffi::OsStr::to_str)
        .is_some_and(crate::format::admission::scope_name)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the start helper has an invalid case scope",
        ));
    }
    machine::Scope::name_child(scope)()?;
    let (read, write) = std::io::pipe()?;
    let fds = [read.as_raw_fd(), write.as_raw_fd()];
    host::inherit(fds)?;
    command.env("MAKEFLAGS", host::flags(fds));
    Ok((read, write))
}

#[cfg(unix)]
mod host {
    use std::{
        ffi::CString,
        fs::File,
        io::{self, Read, Write},
        os::{
            fd::{AsRawFd, FromRawFd, OwnedFd},
            unix::{ffi::OsStrExt, fs::OpenOptionsExt},
        },
        path::{Path, PathBuf},
        sync::Arc,
    };

    pub(super) fn flags(fds: [std::os::fd::RawFd; 2]) -> String {
        let [read, write] = fds;
        format!("-j --jobserver-fds={read},{write} --jobserver-auth={read},{write}")
    }

    /// Makes the selected descriptors part of the child program. Also used between fork and exec.
    #[expect(
        unsafe_code,
        reason = "fcntl changes only the descriptor flags of the calling process"
    )]
    pub(super) fn inherit(fds: [std::os::fd::RawFd; 2]) -> io::Result<()> {
        for fd in fds {
            // SAFETY: fcntl validates the descriptor. Neither call accesses a pointer.
            unsafe {
                let flags = libc::fcntl(fd, libc::F_GETFD);
                if flags < 0 || libc::fcntl(fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC) < 0 {
                    return Err(io::Error::last_os_error());
                }
            }
        }
        Ok(())
    }

    /// A fifo with one byte for each free token.
    #[derive(Clone, Debug)]
    pub(super) struct Pool {
        path: PathBuf,
        /// Opened to read and write, so no open blocks and a write never fails for want of a reader.
        file: Arc<File>,
        /// Opened to read with no wait, for a token that is free now.
        idle: Arc<File>,
        /// The ends that each child inherits, to read and to write: GNU make before 4.4 takes no fifo, only two
        /// descriptors. They are open files apart from those of subrosa, so a flag that a child sets on them leaves subrosa alone.
        children: Arc<(OwnedFd, OwnedFd)>,
    }

    /// The byte of a token, as the jobserver of Cargo writes it.
    const TOKEN: u8 = b'|';

    impl Pool {
        /// A pool of `tokens` tokens, of which `free` are free. A fifo holds any count.
        pub(super) fn create(dir: &Path, _name: &str, (free, _): (usize, usize)) -> io::Result<(Self, String)> {
            Self::created(dir, free, false)
        }

        pub(super) fn child(dir: &Path, _name: &str, (free, _): (usize, usize)) -> io::Result<(Self, String)> {
            Self::created(dir, free, true)
        }

        fn created(dir: &Path, free: usize, private: bool) -> io::Result<(Self, String)> {
            let path = dir.join("jobserver");
            let c_path = CString::new(path.as_os_str().as_bytes()).map_err(io::Error::other)?;
            // SAFETY: the path is a NUL-terminated string that lives across the call.
            #[expect(unsafe_code, reason = "a foreign call")]
            if unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) } != 0 {
                return Err(io::Error::last_os_error());
            }
            Self::open(path, &c_path, free, private)
        }

        /// Opens the parent's descriptors apart from the descriptors that children inherit.
        fn open(path: PathBuf, c_path: &std::ffi::CStr, free: usize, private: bool) -> io::Result<(Self, String)> {
            let file = File::options().read(true).write(true).open(&path)?;
            let idle = File::options().read(true).custom_flags(libc::O_NONBLOCK).open(&path)?;
            (&file).write_all(&vec![TOKEN; free])?;
            let (children, flags) = Self::ends(c_path, private)?;
            Ok((
                Self {
                    path,
                    file: Arc::new(file),
                    idle: Arc::new(idle),
                    children,
                },
                flags,
            ))
        }

        /// Two new ends of the fifo at `c_path` for children, and the value of `MAKEFLAGS` that names them.
        fn ends(c_path: &std::ffi::CStr, private: bool) -> io::Result<(Arc<(OwnedFd, OwnedFd)>, String)> {
            let inherited = |flags| {
                // SAFETY: the path is a NUL-terminated string that lives across the call. The open has no
                // `O_CLOEXEC` for shared descriptors. The child hook selects the two private inherited ends.
                #[expect(unsafe_code, reason = "a foreign call")]
                let fd = unsafe { libc::open(c_path.as_ptr(), flags | if private { libc::O_CLOEXEC } else { 0 }) };
                if fd < 0 {
                    return Err(io::Error::last_os_error());
                }
                // SAFETY: the descriptor is new, open, and owned here.
                #[expect(unsafe_code, reason = "a descriptor from a foreign call")]
                Ok(unsafe { OwnedFd::from_raw_fd(fd) })
            };
            let children = (inherited(libc::O_RDONLY)?, inherited(libc::O_WRONLY)?);
            let flags = flags([children.0.as_raw_fd(), children.1.as_raw_fd()]);
            Ok((Arc::new(children), flags))
        }

        /// The same pool with two new ends for the children of another action. So a flag that a child sets on its
        /// ends leaves the children of each other action alone.
        pub(super) fn share(&self) -> io::Result<(Self, String)> {
            let c_path = CString::new(self.path.as_os_str().as_bytes()).map_err(io::Error::other)?;
            let (children, flags) = Self::ends(&c_path, true)?;
            Ok((
                Self {
                    children,
                    ..self.clone()
                },
                flags,
            ))
        }

        /// Takes a byte that is in the fifo now. `false` when none is.
        pub(super) fn take_idle(&self) -> bool {
            matches!((&*self.idle).read(&mut [0]), Ok(1))
        }

        /// Blocks until a byte comes. An interrupt that finds `cancel` set ends the wait.
        pub(super) fn wait(&self, cancel: &std::sync::atomic::AtomicBool) -> io::Result<()> {
            fn take(mut file: &File) -> io::Result<()> {
                match file.read(&mut [0])? {
                    1 => Ok(()),
                    _ => Err(io::ErrorKind::UnexpectedEof.into()),
                }
            }
            crate::sys::fs::wait_until(self.file.try_clone()?, cancel, take).map(drop)
        }

        #[cfg(target_os = "macos")]
        pub(super) fn path(&self) -> &Path {
            &self.path
        }

        pub(super) fn descriptors(&self) -> [std::os::fd::RawFd; 2] {
            [self.children.0.as_raw_fd(), self.children.1.as_raw_fd()]
        }

        pub(super) fn give(&self) {
            (&*self.file).write_all(&[TOKEN]).unwrap_or_default();
        }

        /// Removes the name of the fifo. Open handles still work until they close.
        pub(super) fn remove(&self) {
            std::fs::remove_file(&self.path).unwrap_or_default();
        }
    }
}

#[cfg(windows)]
mod host {
    use std::{
        io,
        os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
        path::Path,
        ptr,
        sync::Arc,
    };

    use windows_sys::Win32::{
        Foundation::{HANDLE, WAIT_OBJECT_0},
        System::Threading::{
            CreateEventW, CreateSemaphoreW, INFINITE, ReleaseSemaphore, ResetEvent, SetEvent, WaitForMultipleObjects,
            WaitForSingleObject,
        },
    };

    /// A named semaphore with one count for each free token.
    #[derive(Clone, Debug)]
    pub(super) struct Pool {
        semaphore: Arc<OwnedHandle>,
        cancel: Arc<OwnedHandle>,
        /// The value of `MAKEFLAGS` that names the semaphore.
        flags: Arc<str>,
    }

    impl Pool {
        /// A pool of `tokens` tokens, of which `free` are free. The semaphore holds at most `tokens`, so each token of the
        /// pool that was out has room when it returns.
        #[expect(unsafe_code, reason = "a Windows call")]
        pub(super) fn create(_dir: &Path, name: &str, (free, tokens): (usize, usize)) -> io::Result<(Self, String)> {
            // Restricted compilers resolve unqualified names in a private object directory.
            let auth = format!(r"Global\sr-jobserver-{name}");
            let wide: Vec<u16> = auth.encode_utf16().chain([0]).collect();
            let count = |count| i32::try_from(count).map_err(io::Error::other);
            let (free, most) = (count(free)?, count(tokens)?);
            // SAFETY: null attributes are allowed, and the name is a NUL-terminated string that lives across the call.
            let handle = unsafe { CreateSemaphoreW(ptr::null(), free, most, wide.as_ptr()) };
            if handle.is_null() {
                return Err(io::Error::last_os_error());
            }
            Self::opened(handle, &auth)
        }

        /// Takes ownership of a valid semaphore handle and gives its child flags.
        #[expect(unsafe_code, reason = "takes ownership of a native semaphore")]
        fn opened(handle: HANDLE, auth: &str) -> io::Result<(Self, String)> {
            // SAFETY: the handle is new, valid, and owned here.
            let semaphore = unsafe { OwnedHandle::from_raw_handle(handle) };
            // SAFETY: null attributes and name are allowed. The event starts clear and resets manually.
            let cancel = unsafe { CreateEventW(ptr::null(), 1, 0, ptr::null()) };
            if cancel.is_null() {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: the new event handle is valid and owned here.
            let cancel = unsafe { OwnedHandle::from_raw_handle(cancel) };
            let flags = format!("-j --jobserver-auth={auth}");
            Ok((
                Self {
                    semaphore: Arc::new(semaphore),
                    cancel: Arc::new(cancel),
                    flags: flags.as_str().into(),
                },
                flags,
            ))
        }

        /// The same pool for the children of another action, which open the semaphore by its name.
        pub(super) fn share(&self) -> io::Result<(Self, String)> {
            Ok((self.clone(), self.flags.to_string()))
        }

        pub(super) fn child(dir: &Path, name: &str, counts: (usize, usize)) -> io::Result<(Self, String)> {
            Self::create(dir, name, counts)
        }

        /// Blocks until a count comes, or until [`Pool::cancel`].
        #[expect(unsafe_code, reason = "a cancellable native semaphore wait")]
        pub(super) fn wait(&self, _cancel: &std::sync::atomic::AtomicBool) -> io::Result<()> {
            let handles = [self.semaphore.as_raw_handle(), self.cancel.as_raw_handle()];
            // SAFETY: both handles remain owned across the wait. The slice has two valid handles.
            match unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, INFINITE) } {
                WAIT_OBJECT_0 => Ok(()),
                code if code == WAIT_OBJECT_0 + 1 => Err(io::ErrorKind::Interrupted.into()),
                _ => Err(io::Error::last_os_error()),
            }
        }

        /// Starts the next wait of the child lender after the previous wait joined.
        #[expect(unsafe_code, reason = "resets the cancellation event of the sole waiter")]
        pub(super) fn reset(&self) -> io::Result<()> {
            // SAFETY: the pool owns this event. The next wait checks again whether the lender stopped.
            if unsafe { ResetEvent(self.cancel.as_raw_handle()) } == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        }

        #[expect(unsafe_code, reason = "cancel the native semaphore wait")]
        pub(super) fn cancel(&self) {
            // SAFETY: the event remains owned by this pool.
            unsafe {
                SetEvent(self.cancel.as_raw_handle());
            }
        }

        /// Takes a count that is free now. `false` when none is.
        #[expect(unsafe_code, reason = "a Windows call")]
        pub(super) fn take_idle(&self) -> bool {
            // SAFETY: the handle stays open while `self` lives.
            unsafe { WaitForSingleObject(self.semaphore.as_raw_handle(), 0) == WAIT_OBJECT_0 }
        }

        #[expect(unsafe_code, reason = "a Windows call")]
        pub(super) fn give(&self) {
            // SAFETY: the handle stays open while `self` lives, and the count goes back to a semaphore that held it.
            unsafe {
                ReleaseSemaphore(self.semaphore.as_raw_handle(), 1, ptr::null_mut());
            }
        }

        /// A named semaphore goes with its last handle.
        pub(super) fn remove(&self) {
            self.cancel();
        }
    }
}
