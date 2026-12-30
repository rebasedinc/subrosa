//! The root interns drafts before dispatch. The compute worker publishes into the shared revision.
//! A dropped waiter cannot release the worker's lock or repeat work that already started.

use std::sync::{Arc, OnceLock, Weak};

use rsc_syntax::OwnedRevision;

use super::{
    Action, DOCUMENTS, Error, Key, REQUESTS, Session, Source,
    analysis::{Answer, Job},
    rt,
};
use crate::project::syntax;

const REVISIONS: usize = 2 * DOCUMENTS + REQUESTS;
const RETAINED: usize = 64 * 1024 * 1024;
const ANSWERS: usize = 8;

/// One line per distinct live revision. The copies share their allocations with the readers.
#[derive(Debug, Default)]
pub(super) struct Ledger {
    parsed: Vec<(Weak<Revision>, OwnedRevision)>,
    charge: Option<rt::Reservation>,
    bytes: usize,
}

impl Ledger {
    fn measure(&self) -> usize {
        OwnedRevision::buffer_bytes(self.parsed.iter().map(|(_, tree)| tree))
    }

    fn insert(&mut self, owner: &Arc<Revision>, parsed: &OwnedRevision, budget: &rt::Budget) -> Result<(), Error> {
        self.parsed.push((Arc::downgrade(owner), parsed.clone()));
        let bytes = self.measure();
        let admitted = bytes <= RETAINED
            && match &mut self.charge {
                Some(charge) => charge.resize(bytes).is_ok(),
                None => {
                    self.charge = budget.reserve(bytes).ok();
                    self.charge.is_some()
                }
            };
        if !admitted {
            self.parsed.pop();
            return Err(Error::Limit("retained syntax bytes"));
        }
        self.bytes = bytes;
        Ok(())
    }

    fn remove(&mut self, owner: &Revision) {
        self.parsed.retain(|(weak, _)| !std::ptr::eq(weak.as_ptr(), owner));
        let bytes = self.measure();
        self.charge
            .as_mut()
            .expect("a parsed revision has a charge")
            .release(self.bytes - bytes);
        self.bytes = bytes;
    }
}

#[derive(Debug)]
struct Input {
    bytes: Vec<u8>,
    _charge: rt::Reservation,
    // Only a completed predecessor can supply an edit base. Pending edits never form a chain.
    previous: Option<Arc<Revision>>,
}

#[derive(Debug)]
pub(in crate::ops::editor) struct Revision {
    pub(super) source: Source,
    input: rt::Mutex<Option<Input>>,
    parsed: OnceLock<Result<OwnedRevision, Error>>,
    ledger: Arc<rt::Mutex<Ledger>>,
    writing: Arc<tokio::sync::Mutex<()>>,
    answers: [OnceLock<Answer>; ANSWERS],
}

impl Drop for Revision {
    fn drop(&mut self) {
        if matches!(self.parsed.take(), Some(Ok(_))) {
            self.ledger.lock().remove(self);
        }
    }
}

impl Session<'_> {
    pub(super) fn revision(
        &self,
        source: Source,
        bytes: &[u8],
        old: Option<Arc<Revision>>,
    ) -> Result<Arc<Revision>, Error> {
        let mut live = self.live.borrow_mut();
        live.retain(|weak| weak.strong_count() != 0);
        for revision in live.iter().filter_map(Weak::upgrade) {
            if revision.source == source && !matches!(revision.parsed.get(), Some(Err(_))) {
                return Ok(revision);
            }
        }
        if live.len() >= REVISIONS {
            return Err(Error::Limit("live revisions"));
        }
        let previous = old.filter(|r| {
            r.source.edition == source.edition && r.source.expression == source.expression && r.tree().is_some()
        });
        let charge = self
            .runtime
            .buffers()
            .reserve(bytes.len())
            .map_err(|_| Error::Limit("draft bytes"))?;
        let input = Input {
            bytes: bytes.to_vec(),
            _charge: charge,
            previous,
        };
        let revision = Arc::new(Revision {
            source,
            input: rt::Mutex::new(Some(input)),
            parsed: OnceLock::new(),
            ledger: Arc::clone(&self.ledger),
            writing: Arc::default(),
            answers: std::array::from_fn(|_| OnceLock::new()),
        });
        live.push(Arc::downgrade(&revision));
        Ok(revision)
    }
}

impl Revision {
    pub(super) fn tree(&self) -> Option<rsc_syntax::SyntaxTree<'_>> {
        Some(self.parsed()?.tree())
    }

    pub(in crate::ops::editor) fn parsed(&self) -> Option<&OwnedRevision> {
        self.parsed.get()?.as_ref().ok()
    }

    pub(super) fn answer(&self, index: usize) -> Option<&Answer> {
        self.answers.get(index)?.get()
    }

    fn found(&self, key: Key) -> Option<usize> {
        self.answers
            .iter()
            .position(|cell| cell.get().is_some_and(|answer| answer.key == key))
    }

    pub(super) async fn compute(
        self: &Arc<Self>,
        runtime: &rt::Context,
        key: Key,
        action: Action<'_>,
    ) -> Result<usize, Error> {
        if let Some(index) = self.found(key) {
            return Ok(index);
        }
        let writing = Arc::clone(&self.writing).lock_owned().await;
        if let Some(index) = self.found(key) {
            return Ok(index);
        }
        let index = self
            .answers
            .iter()
            .position(|cell| cell.get().is_none())
            .ok_or(Error::Limit("answers per revision"))?;
        let budget = runtime.buffers().clone();
        let job = Job::capture(action, &budget)?;
        let revision = Arc::clone(self);
        let ready = matches!(job, Job::Syntax) && self.parsed.get().is_some();
        let publish = move || {
            let _writing = writing;
            let parsed = revision
                .parsed
                .get_or_init(|| revision.parse(&budget))
                .as_ref()
                .map_err(|&error| error)?;
            if Arc::strong_count(&revision) == 1 {
                return Err(Error::Stale);
            }
            let answer = job.run(key, &parsed.tree(), &budget)?;
            revision.answers[index]
                .set(answer)
                .expect("only one worker publishes each answer");
            Ok(index)
        };
        if ready {
            publish()
        } else {
            runtime.compute(publish).await
        }
    }

    fn parse(self: &Arc<Self>, budget: &rt::Budget) -> Result<OwnedRevision, Error> {
        let Input {
            bytes,
            previous,
            _charge,
        } = self.input.lock().take().expect("the first parse takes its input");
        let base = previous.as_ref().and_then(|r| r.parsed.get()?.as_ref().ok());
        // Allow for tokens, nodes, restarts, recovery diagnostics, vector growth and sort space.
        // A splice can replace each table of the old revision even when the new text is shorter.
        let tables = OwnedRevision::buffer_bytes(base);
        let scratch = 1024 * 1024 + 768 * bytes.len() + tables;
        let _work = budget.reserve(scratch).map_err(|_| Error::Limit("parser workspace"))?;
        let edition = syntax(self.source.edition);
        let parsed = match base {
            Some(old) => old.update(bytes),
            None if self.source.expression => OwnedRevision::expression(bytes, edition),
            None => OwnedRevision::new(bytes, edition),
        };
        drop(previous);
        self.ledger.lock().insert(self, &parsed, budget)?;
        Ok(parsed)
    }
}
