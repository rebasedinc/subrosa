//! The bounded system lookups of one network client. The network driver polls each admitted job.
//! Dropping the pool stops admission. A running system lookup keeps its worker until the system returns.

use std::{
    io,
    net::SocketAddr,
    num::NonZeroU64,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll, Waker},
    time::Instant,
};

use rsasync::{blocking, capacity::Budget};

use super::{Command, Inbox};

/// Four workers can resolve independent hosts. The queue and workers hold at most 64 lookups together.
const JOBS: u32 = 64;
/// This includes the four 2 MiB stacks and the service allocations.
const BUDGET: NonZeroU64 = NonZeroU64::new(16 << 20).expect("the resolver budget is positive");

pub(super) struct Resolver {
    pool: blocking::Service,
    jobs: Vec<Pin<Box<dyn Future<Output = Command> + Send>>>,
}

impl Resolver {
    pub(super) fn new() -> io::Result<Self> {
        let config = blocking::Config::new().threads(4).jobs(JOBS);
        let pool = blocking::Service::new(&Budget::new(BUDGET), config).map_err(io::Error::other)?;
        Ok(Self { pool, jobs: Vec::new() })
    }

    /// A full pool leaves the request on its origin queue with its original deadline.
    pub(super) fn submit(
        &mut self,
        origin: usize,
        deadline: Instant,
        (host, port): (&str, u16),
        lookup: impl FnOnce(&str, u16) -> io::Result<Vec<SocketAddr>> + Send + 'static,
    ) -> io::Result<bool> {
        if self.jobs.len() == JOBS as usize {
            return Ok(false);
        }
        let host = host.to_owned();
        let mut waiter = self
            .pool
            .submitter()
            .submit(move || {
                if Instant::now() >= deadline {
                    return Err(io::ErrorKind::TimedOut.into());
                }
                lookup(&host, port)
            })
            .map_err(|refused| io::Error::other(refused.reason()))?;
        self.jobs.push(Box::pin(async move {
            let addresses = waiter.wait().await.unwrap_or_else(|error| Err(io::Error::other(error)));
            Command::Resolved {
                origin,
                deadline,
                addresses,
            }
        }));
        Ok(true)
    }

    /// Register the driver wake before its wait. A completed job has already released its slot.
    pub(super) fn poll(&mut self, inbox: &Arc<Inbox>) {
        let waker = Waker::from(Arc::clone(inbox));
        let mut cx = Context::from_waker(&waker);
        self.jobs.retain_mut(|job| match job.as_mut().poll(&mut cx) {
            Poll::Pending => true,
            Poll::Ready(command) => {
                inbox.send(command);
                false
            }
        });
    }
}
