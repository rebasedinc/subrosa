//! One command selects a fresh case from its ready test binaries. A machine wait holds no local CPU place.

use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, VecDeque},
    io,
    mem::DropGuard,
    rc::Rc,
    sync::Arc,
};

use tokio::sync::{Mutex, Notify, Semaphore, oneshot};

use super::TestAdmission;
use crate::{
    digest::B3,
    format::admission::{CHOICES, Choice, Unit},
    sys::rt::{self, Token},
};

pub(super) type Queue = Rc<RefCell<VecDeque<(usize, B3)>>>;
pub(super) type Place = (Token, Token);

/// Each ready binary registers one choice. Only the elected selector asks the machine for memory.
#[derive(Default)]
pub(in crate::exec) struct Dispatch {
    turn: Mutex<()>,
    changed: Notify,
    next: Cell<u64>,
    pending: RefCell<BTreeMap<u64, Candidate>>,
}

struct Candidate {
    cases: Queue,
    send: oneshot::Sender<(B3, Place)>,
}

impl Dispatch {
    pub(super) async fn select(
        &self,
        runtime: &rt::Context,
        admission: TestAdmission<'_>,
        cap: Option<&Arc<Semaphore>>,
        cases: &Queue,
    ) -> io::Result<(B3, Place)> {
        let id = self.next.get();
        self.next
            .set(id.checked_add(1).expect("each choice belongs to one planned case"));
        let _registration = DropGuard::new(id, |id| {
            self.pending.borrow_mut().remove(&id);
        });
        let (send, receive) = oneshot::channel();
        self.pending.borrow_mut().insert(
            id,
            Candidate {
                cases: Rc::clone(cases),
                send,
            },
        );
        self.changed.notify_one();
        let preferred = cases.borrow()[0].1;
        let select = async {
            loop {
                let _turn = self.turn.lock().await;
                let mut cursor = (0, 0);
                let offers = |offset| {
                    if offset == 0 {
                        cursor = (0, 0);
                    }
                    self.offers(preferred, admission.priority, &mut cursor)
                };
                let unit = Unit {
                    key: preferred,
                    ..admission.unit
                };
                let wait = |reason| admission.waits.borrow_mut().push((admission.index, Some(reason)));
                let (key, cpu, child) = runtime
                    .tokens()
                    .case_slot((unit, admission.priority), cap, offers, &self.changed, wait)
                    .await?;
                admission.waits.borrow_mut().push((admission.index, None));
                let place = (cpu, child);
                if key == preferred || cases.borrow().iter().any(|&(_, case)| case == key) {
                    return Ok((key, place));
                }
                let mut pending = self.pending.borrow_mut();
                let owner = pending.iter().find_map(|(&id, candidate)| {
                    candidate
                        .cases
                        .borrow()
                        .iter()
                        .any(|&(_, case)| case == key)
                        .then_some(id)
                });
                if let Some(candidate) = owner.and_then(|id| pending.remove(&id)) {
                    // A cancelled receiver gives back its grant through the returned value.
                    drop(candidate.send.send((key, place)));
                }
                // An offered binary can stop before the grant arrives. Its unused grant returns here.
            }
        };
        match rt::until(receive, select).await {
            Ok(result) => result,
            Err(result) => result.map_err(io::Error::other),
        }
    }

    /// A frame names at most CHOICES keys. The cursor also visits binaries that register during this wait.
    fn offers(&self, preferred: B3, priority: u64, cursor: &mut (u64, usize)) -> Vec<Choice> {
        let pending = self.pending.borrow();
        let mut offered = Vec::new();
        for (&id, candidate) in pending.range(cursor.0..) {
            let skip = if id == cursor.0 { cursor.1 } else { 0 };
            let cases = candidate.cases.borrow();
            for (at, &(_, key)) in cases.iter().enumerate().skip(skip) {
                if key != preferred {
                    offered.push(Choice {
                        unit: Unit {
                            key,
                            work: crate::format::admission::Work::Test,
                        },
                        memory: 0,
                        priority,
                    });
                    if offered.len() == CHOICES {
                        *cursor = (id, at + 1);
                        return offered;
                    }
                }
            }
            *cursor = (id + 1, 0);
        }
        offered
    }
}
