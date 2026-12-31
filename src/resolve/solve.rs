//! Conflict-driven solving in the PubGrub family (N. Weizenbaum, "PubGrub: Next-Generation Version
//! Solving", 2018).
//!
//! A variable has a fixed list of candidates. A variable set contains some candidates and can also contain `absent`.
//! A variable takes `absent` when the solution omits it. A term is a variable and a set, and it holds when the value
//! of the variable is in the set. An incompatibility is a list of terms that cannot all hold.
//!
//! The solver keeps a partial solution: a list of assignments. A decision assigns one candidate. A derivation assigns a
//! set that an incompatibility forces. Each variable keeps the intersection of its assignments: the values left.
//! Against those values a term is satisfied (each value left is in its set), contradicted (none is), or open.
//!
//! Each turn propagates first. An incompatibility whose terms are each satisfied but one open term forces the
//! complement of that term. An incompatibility whose terms are each satisfied is a conflict. Conflict resolution
//! walks back from it. It finds the satisfier: the assignment after which the incompatibility holds. The solver
//! backjumps when the satisfier is a decision or the remaining incompatibility holds at an earlier decision level. It
//! learns the incompatibility at that earlier level, which forces a new assignment. Otherwise the satisfier is a
//! derivation, and the solver resolves the incompatibility with the cause of the satisfier into a new one, and
//! repeats.
//!
//! When propagation ends with no conflict, the solver decides the next variable. Before a
//! decision, the encoding gives the facts of the candidate: its dependencies, or why it is unavailable. The search ends
//! with a decision for each variable that must be present, or with an incompatibility that always holds. Its derivation
//! tree proves that no solution exists.

use std::{cell::Cell, cmp::Reverse, collections::BinaryHeap, time::Duration};

use super::narrow;
use crate::model::{BitSet, Id};

/// The order key of a variable: the smallest goes first.
pub(super) type Rank = (u8, u32, u32, u32);

/// A value of a variable: one of its candidates, by index in their sorted list, or absent, the index after the last.
#[derive(Debug)]
pub(super) enum Value {}

/// A set of the values of one variable.
pub(super) type Set = BitSet<Value>;

/// A variable and a set of its values. The term holds when the value of the variable is in the set.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Term {
    pub(super) var: u32,
    pub(super) set: Set,
}

/// Terms that cannot all hold, and the reason.
#[derive(Clone, Debug)]
pub(super) struct Incompatibility {
    pub(super) terms: Vec<Term>,
    pub(super) cause: Cause,
}

/// Why an incompatibility holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Cause {
    /// A fact of the encoding, by its index there: the root, a dependency, a filter, an unavailable candidate, or a
    /// lazy rule.
    Fact(u32),
    /// The resolution of two incompatibilities, by their indices in the list of the solve.
    Derived(u32, u32),
}

/// The encoding of a problem, which gives the solver its variables and facts. Variable 0
/// is the root, which has one candidate.
pub(super) trait Problem {
    /// Why a solve stops with no answer: metadata that is not available, or the end of the operation. It is never an
    /// incompatibility.
    type Stop;
    /// The number of variables so far.
    fn vars(&self) -> usize;
    /// The number of candidates of `var`. It never changes.
    fn size(&self, var: u32) -> usize;
    /// Adds to `out` the facts that hold when `var` takes `candidate`: its dependencies, or why it cannot be taken. A
    /// call can make new variables. `requested` counts the candidates whose facts were requested, including this one.
    ///
    /// # Errors
    ///
    /// [`Problem::Stop`] when the facts are not available.
    fn facts(
        &mut self,
        var: u32,
        candidate: usize,
        requested: usize,
        out: &mut Vec<Incompatibility>,
    ) -> Result<(), Self::Stop>;
    /// The order key of `var`, from the values left, the conflicts that name it, and the decision of each variable.
    /// The smallest key goes first.
    fn rank(&self, var: u32, domain: (&Set, u32), conflicts: u32, decided: &[Option<u32>]) -> Rank;
    /// The candidate to try from `left`, given the decision of each variable: the locked one, else the newest.
    fn pick(&self, var: u32, left: &Set, decided: &[Option<u32>]) -> usize;
    /// Checks, at each decision, whether the operation goes on.
    ///
    /// # Errors
    ///
    /// [`Problem::Stop`] when the operation stops.
    fn proceed(&self) -> Result<(), Self::Stop>;
}

/// What a solve did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    /// Decisions.
    pub decisions: u32,
    /// Jumps back to an earlier decision level.
    pub backtracks: u32,
    /// Incompatibilities learned from conflicts.
    pub learned: u32,
    /// The most bytes that the sets of the partial solution held at once.
    pub peak: usize,
    /// The index files that the encoding read.
    pub requests: u32,
    /// The time that the resolve waited for metadata.
    pub fetch: Duration,
    /// The time of the encoding and the solver, without `fetch`.
    pub solve: Duration,
    /// The time of the validator, without `fetch`.
    pub validate: Duration,
    /// The index files that the metadata service read as guesses ahead of the solves of the operation.
    pub guesses: u32,
    /// The guesses that no solve read.
    pub wasted: u32,
}

/// The stats of two solves of one operation: each count and time added, the larger `peak`.
impl std::ops::AddAssign for Stats {
    fn add_assign(&mut self, other: Self) {
        self.decisions += other.decisions;
        self.backtracks += other.backtracks;
        self.learned += other.learned;
        self.peak = self.peak.max(other.peak);
        self.requests += other.requests;
        self.fetch += other.fetch;
        self.solve += other.solve;
        self.validate += other.validate;
        self.guesses += other.guesses;
        self.wasted += other.wasted;
    }
}

/// The end of a solve: each incompatibility that it holds, and its records.
#[derive(Debug)]
pub(super) struct Solve {
    /// A solution, with the candidate of each variable or `None` for an absent one, or the incompatibility that always
    /// holds, by its index.
    pub(super) outcome: Result<Vec<Option<u32>>, u32>,
    pub(super) incompatibilities: Vec<Incompatibility>,
    pub(super) stats: Stats,
}

struct Assignment {
    var: u32,
    /// The values left after this assignment.
    left: Set,
    count: std::cell::OnceCell<u32>,
    level: u32,
    /// The incompatibility and term that forced it, or `None` for a decision.
    cause: Option<(u32, u32)>,
    /// The assignment of the variable before it.
    previous: Option<u32>,
}

struct VarState {
    initial: Set,
    /// The last assignment of the variable. Each one names the one before it.
    last: Option<u32>,
    /// The newest use in [`Solver::uses`]. No use has index `u32::MAX`.
    uses: u32,
    /// The derived incompatibilities that name it.
    conflicts: u32,
    /// Its candidates whose facts the solver holds.
    asked: BitSet<Value>,
}

/// How the values left relate to an incompatibility.
enum Relation {
    /// Each term holds: a conflict.
    Satisfied,
    /// Each term holds but the one at this position, which can still hold or not.
    Almost(usize),
    /// A term cannot hold.
    Contradicted,
    /// Two or more terms can still hold or not.
    Open,
}

struct Solver<'p, P: Problem> {
    problem: &'p mut P,
    incompatibilities: Vec<Incompatibility>,
    /// A contradicted constraint stays so until the next backtrack.
    contradicted: Vec<Cell<bool>>,
    /// Each occurrence names its incompatibility, term position and previous occurrence of the variable.
    uses: Vec<(u32, u32, u32)>,
    assignments: Vec<Assignment>,
    vars: Vec<VarState>,
    decided: Vec<Option<u32>>,
    /// The variables that may be decided next, by order key, smallest first. An entry goes in each time that the key of
    /// its variable can change.
    queue: BinaryHeap<Reverse<(Rank, u32)>>,
    level: u32,
    stats: Stats,
    bytes: usize,
    /// Each pending variable, with its last assignment when it was queued. Each propagation reuses the list.
    changed: Vec<(u32, Option<u32>)>,
    /// The list of the facts of a candidate, which each ask uses again.
    facts: Vec<Incompatibility>,
}

/// Solves `problem` from its root, variable 0.
///
/// # Errors
///
/// The stop of `problem`, when its metadata is not available or its operation stops.
pub(super) fn solve<P: Problem>(problem: &mut P) -> Result<Solve, P::Stop> {
    let mut solver = Solver {
        problem,
        incompatibilities: Vec::new(),
        contradicted: Vec::new(),
        uses: Vec::new(),
        assignments: Vec::new(),
        vars: Vec::new(),
        decided: Vec::new(),
        queue: BinaryHeap::new(),
        level: 0,
        stats: Stats::default(),
        bytes: 0,
        changed: Vec::new(),
        facts: Vec::new(),
    };
    let outcome = solver.run()?;
    Ok(Solve {
        outcome,
        incompatibilities: solver.incompatibilities,
        stats: solver.stats,
    })
}

/// The member of a set that stands for candidate `index`, or for absent at the size of the variable.
pub(super) fn value(index: usize) -> Id<Value> {
    Id::from_index(index).expect("a candidate index fits in u32")
}

/// Whether `set` holds absent: the variable may be absent.
fn absent(set: &Set) -> bool {
    set.contains(value(set.domain() - 1))
}

/// The bytes that the words of `set` take.
fn bytes(set: &Set) -> usize {
    set.domain().div_ceil(64) * 8
}

impl<P: Problem> Solver<'_, P> {
    fn run(&mut self) -> Result<Result<Vec<Option<u32>>, u32>, P::Stop> {
        // The root must be present: it cannot be absent.
        self.grow();
        let absent = self.absent(0);
        self.add(Incompatibility {
            terms: vec![Term { var: 0, set: absent }],
            cause: Cause::Fact(0),
        });
        let mut next = 0;
        loop {
            if let Err(failure) = self.propagate(next) {
                return Ok(Err(failure));
            }
            self.problem.proceed()?;
            let Some(var) = self.choose() else {
                return Ok(Ok(std::mem::take(&mut self.decided)));
            };
            let candidate = self.problem.pick(var, self.left(var), &self.decided);
            self.ask(var, candidate)?;
            next = match self.refuted(var, candidate) {
                Some((incompatibility, position)) => self.derive(incompatibility, position).0,
                None => {
                    self.decide(var, candidate);
                    var
                }
            };
        }
    }

    /// An incompatibility that the decision of `candidate` of `var` would satisfy, and the position of its open term,
    /// which names `var`. Such a candidate is no decision (PubGrub, decision making): the incompatibility removes it at
    /// this level. As a decision, its conflict would jump back over each later decision, and the search would make
    /// each of them again.
    fn refuted(&self, var: u32, candidate: usize) -> Option<(u32, usize)> {
        let candidate = value(candidate);
        // The oldest such incompatibility: the last one that the walk from the newest finds.
        let mut found = None;
        let mut next = self.vars[var as usize].uses;
        while let Some(&(at, position, previous)) = self.uses.get(next as usize) {
            next = previous;
            if self.contradicted[at as usize].get() {
                continue;
            }
            let terms = &self.incompatibilities[at as usize].terms;
            if !terms[position as usize].set.contains(candidate) {
                continue;
            }
            if let Relation::Almost(position) = self.relation(at, None)
                && terms[position].var == var
            {
                found = Some((at, position));
            }
        }
        found
    }

    /// Makes the state of each new variable of the problem: each of its values is left.
    fn grow(&mut self) {
        while self.vars.len() < self.problem.vars() {
            let size = self.problem.size(narrow(self.vars.len()));
            self.decided.push(None);
            self.vars.push(VarState {
                initial: Set::full(size + 1),
                last: None,
                uses: u32::MAX,
                conflicts: 0,
                asked: BitSet::new(size),
            });
        }
    }

    /// Each assignment owns its remaining domain. Backtracking only changes the last assignment.
    fn left(&self, var: u32) -> &Set {
        let state = &self.vars[var as usize];
        state
            .last
            .map_or(&state.initial, |at| &self.assignments[at as usize].left)
    }

    /// The set of `var` that holds absent alone.
    fn absent(&self, var: u32) -> Set {
        let domain = self.vars[var as usize].initial.domain();
        let mut set = Set::new(domain);
        set.insert(value(domain - 1));
        set
    }

    /// Adds `incompatibility` to the list of each variable that it names, and returns its index.
    fn add(&mut self, incompatibility: Incompatibility) -> u32 {
        let at = self.store(incompatibility);
        self.list(at);
        at
    }

    /// Keeps `incompatibility` for derivation trees only, and returns its index. A step of conflict resolution is no
    /// fact that propagation needs. Only the incompatibility that it learns is.
    fn store(&mut self, incompatibility: Incompatibility) -> u32 {
        self.grow();
        self.incompatibilities.push(incompatibility);
        self.contradicted.push(Cell::new(false));
        narrow(self.incompatibilities.len() - 1)
    }

    /// Adds incompatibility `at` to the list of each variable that it names. A learned one counts as a conflict of
    /// each.
    fn list(&mut self, at: u32) {
        let derived = matches!(self.incompatibilities[at as usize].cause, Cause::Derived(..));
        for position in 0..self.incompatibilities[at as usize].terms.len() {
            let var = self.incompatibilities[at as usize].terms[position].var;
            let state = &mut self.vars[var as usize];
            self.uses.push((at, narrow(position), state.uses));
            state.uses = narrow(self.uses.len() - 1);
            state.conflicts += u32::from(derived);
            if derived {
                self.enqueue(var);
            }
        }
    }

    /// Adds the facts of `candidate` of `var`, once.
    fn ask(&mut self, var: u32, candidate: usize) -> Result<(), P::Stop> {
        if self.vars[var as usize].asked.insert(value(candidate)) {
            let requested = self.vars[var as usize].asked.len();
            let mut facts = std::mem::take(&mut self.facts);
            self.problem.facts(var, candidate, requested, &mut facts)?;
            for fact in facts.drain(..) {
                self.add(fact);
            }
            self.facts = facts;
        }
        Ok(())
    }

    /// The variable to decide next: the first by its order key among each variable that must be present and has no
    /// decision. `None` when there is none, so the partial solution is a solution.
    fn choose(&mut self) -> Option<u32> {
        // Each change of the values or of the conflicts of a variable queues its new key, so an entry with another
        // key than now has a newer one. A decision of another variable can raise a key and queues nothing, so an
        // entry with a smaller key than now goes back with the key of now.
        while let Some(Reverse((key, var))) = self.queue.pop() {
            match self.rank(var) {
                Some(now) if now == key => return Some(var),
                Some(now) if now > key => self.queue.push(Reverse((now, var))),
                _ => {}
            }
        }
        None
    }

    /// The order key of `var` now, or `None` when it has a decision or may be absent.
    fn rank(&self, var: u32) -> Option<Rank> {
        let state = &self.vars[var as usize];
        let last = &self.assignments[state.last? as usize];
        let left = &last.left;
        (self.decided[var as usize].is_none() && !absent(left)).then(|| {
            let count = *last.count.get_or_init(|| narrow(left.len()));
            self.problem.rank(var, (left, count), state.conflicts, &self.decided)
        })
    }

    /// Queues `var` with its order key now, when it may be decided next.
    fn enqueue(&mut self, var: u32) {
        if let Some(key) = self.rank(var) {
            self.queue.push(Reverse((key, var)));
        }
    }

    fn decide(&mut self, var: u32, candidate: usize) {
        self.level += 1;
        self.stats.decisions += 1;
        let mut set = Set::new(self.vars[var as usize].initial.domain());
        set.insert(value(candidate));
        self.decided[var as usize] = Some(narrow(candidate));
        self.assign(var, set, None);
    }

    /// Records the assignment of `set` to `var` at the current level. Returns its index.
    fn assign(&mut self, var: u32, mut set: Set, cause: Option<(u32, u32)>) -> u32 {
        let at = narrow(self.assignments.len());
        let previous = self.vars[var as usize].last.replace(at);
        if let Some(index) = previous {
            set.intersect_with(&self.assignments[index as usize].left);
        }
        self.bytes += bytes(&set);
        self.stats.peak = self.stats.peak.max(self.bytes);
        self.assignments.push(Assignment {
            var,
            left: set,
            count: std::cell::OnceCell::new(),
            level: self.level,
            cause,
            previous,
        });
        self.enqueue(var);
        at
    }

    /// Removes each assignment above `level`.
    fn backtrack(&mut self, level: u32) {
        self.stats.backtracks += 1;
        self.contradicted.fill(Cell::new(false));
        while let Some(last) = self.assignments.pop_if(|last| last.level > level) {
            self.bytes -= bytes(&last.left);
            if last.cause.is_none() {
                self.decided[last.var as usize] = None;
            }
            let state = &mut self.vars[last.var as usize];
            state.last = last.previous;
            // Only the final remaining assignment can enter the queue.
            if last
                .previous
                .is_some_and(|at| self.assignments[at as usize].level > level)
            {
                continue;
            }
            self.enqueue(last.var);
        }
        self.level = level;
    }

    /// Skip the term at `satisfied` when propagation already checked its current domain.
    fn relation(&self, incompatibility: u32, satisfied: Option<usize>) -> Relation {
        let mut open = None;
        for (position, term) in self.incompatibilities[incompatibility as usize]
            .terms
            .iter()
            .enumerate()
        {
            if satisfied == Some(position) {
                continue;
            }
            let left = self.left(term.var);
            if left.is_subset(&term.set) {
                continue;
            }
            if left.is_disjoint(&term.set) {
                self.contradicted[incompatibility as usize].set(true);
                return Relation::Contradicted;
            }
            if open.is_some() {
                return Relation::Open;
            }
            open = Some(position);
        }
        open.map_or(Relation::Satisfied, Relation::Almost)
    }

    /// Assigns the complement of the term at `position` of `incompatibility`, which it forces.
    /// Returns the variable and its assignment index for propagation.
    fn derive(&mut self, incompatibility: u32, position: usize) -> (u32, Option<u32>) {
        let term = &self.incompatibilities[incompatibility as usize].terms[position];
        let (var, set) = (term.var, term.set.complement());
        let at = self.assign(var, set, Some((incompatibility, narrow(position))));
        (var, Some(at))
    }

    /// Unit propagation from `var`, whose values changed. `Err` holds an incompatibility that always holds: it ends the
    /// solve, which then needs no list of changed variables.
    fn propagate(&mut self, var: u32) -> Result<(), u32> {
        let mut changed = std::mem::take(&mut self.changed);
        changed.push((var, self.vars[var as usize].last));
        while let Some((var, at)) = changed.pop() {
            // The newest assignment queues its own notification. A backtrack clears the pending list.
            if self.vars[var as usize].last != at {
                continue;
            }
            // The newest incompatibilities first: a learned one cuts the most.
            let mut next = self.vars[var as usize].uses;
            while let Some(&(incompatibility, position, previous)) = self.uses.get(next as usize) {
                next = previous;
                if self.contradicted[incompatibility as usize].get() {
                    continue;
                }
                // A smaller set moves a term from open to satisfied or to contradicted, never back. So an
                // incompatibility whose term of `var` is not satisfied has no new relation, unless that term is its
                // only one.
                let terms = &self.incompatibilities[incompatibility as usize].terms;
                let left = self.left(var);
                if terms.len() > 1 && !left.is_subset(&terms[position as usize].set) {
                    continue;
                }
                match self.relation(incompatibility, (terms.len() > 1).then_some(position as usize)) {
                    Relation::Satisfied => {
                        let learned = self.resolve(incompatibility)?;
                        let open = match self.relation(learned, None) {
                            Relation::Almost(open) => Some(open),
                            _ => None,
                        };
                        let open = open.expect("a learned incompatibility forces an assignment after the jump back");
                        changed.clear();
                        changed.push(self.derive(learned, open));
                        break;
                    }
                    Relation::Almost(open) => changed.push(self.derive(incompatibility, open)),
                    Relation::Contradicted | Relation::Open => {}
                }
            }
        }
        self.changed = changed;
        Ok(())
    }

    /// Whether `incompatibility` always holds: it has no term, or the root term alone.
    fn fails(&self, incompatibility: u32) -> bool {
        match &self.incompatibilities[incompatibility as usize].terms[..] {
            [] => true,
            [term] => term.var == 0 && !absent(&term.set),
            _ => false,
        }
    }

    /// The earliest assignment of `var` after which `set` holds.
    fn satisfier(&self, var: u32, set: &Set) -> Option<u32> {
        self.earliest(self.vars[var as usize].last, |left| left.is_subset(set))
    }

    /// The earliest assignment from `last` back whose values left `holds` of. The values left only shrink, so `holds`
    /// holds of each assignment after the earliest one too.
    fn earliest(&self, last: Option<u32>, holds: impl Fn(&Set) -> bool) -> Option<u32> {
        let mut found = None;
        let mut next = last;
        while let Some(at) = next
            && holds(&self.assignments[at as usize].left)
        {
            found = Some(at);
            next = self.assignments[at as usize].previous;
        }
        found
    }

    /// Conflict resolution from the satisfied `incompatibility`. Returns the incompatibility that it learns, after the
    /// jump back. `Err` holds an incompatibility that always holds.
    fn resolve(&mut self, mut incompatibility: u32) -> Result<u32, u32> {
        loop {
            if self.fails(incompatibility) {
                return Err(incompatibility);
            }
            let terms = &self.incompatibilities[incompatibility as usize].terms;
            // The levels of the current assignments never decrease. The second latest one gives the highest
            // level of the other terms. Keep the last term on a tie.
            let mut other = None;
            let (satisfier, position) = terms
                .iter()
                .enumerate()
                .map(|(position, term)| {
                    let at = self
                        .satisfier(term.var, &term.set)
                        .expect("each term of a conflict holds");
                    (at, position)
                })
                .reduce(|a, b| {
                    other = other.max(Some(a.0.min(b.0)));
                    a.max(b)
                })
                .expect("a conflict has a term");
            let term = &terms[position];
            let found = &self.assignments[satisfier as usize];
            // Only a later derivation can have a restriction wider than the remaining domain.
            // Recover that restriction from its immutable cause only during conflict resolution.
            let forced = found
                .cause
                .filter(|_| found.previous.is_some())
                .map(|(cause, position)| {
                    self.incompatibilities[cause as usize].terms[position as usize]
                        .set
                        .complement()
                });
            let assigned = forced.as_ref().unwrap_or(&found.left);
            // The level where the remaining incompatibility holds with the satisfier. Considers other terms'
            // satisfiers and the earliest assignment that completes the satisfier's term.
            let earlier = self.earliest(found.previous, |left| left.is_subset_with(assigned, &term.set));
            let previous = other.max(earlier).map_or(0, |at| self.assignments[at as usize].level);
            let Some((cause, _)) = found.cause.filter(|_| previous == found.level) else {
                if matches!(
                    self.incompatibilities[incompatibility as usize].cause,
                    Cause::Derived(..)
                ) {
                    self.stats.learned += 1;
                    self.list(incompatibility);
                }
                self.backtrack(previous);
                return Ok(incompatibility);
            };
            // The satisfier is a derivation at the level of the rest: resolve with its cause.
            let partial = !assigned.is_subset(&term.set);
            let cause_terms = &self.incompatibilities[cause as usize].terms;
            let width = terms.len() + cause_terms.len() - 2 + usize::from(partial);
            let mut merged: Vec<Term> = Vec::with_capacity(width);
            for other in terms.iter().chain(cause_terms).filter(|other| other.var != term.var) {
                match merged.iter_mut().find(|merged| merged.var == other.var) {
                    Some(merged) => {
                        merged.set.intersect_with(&other.set);
                    }
                    None => merged.push(other.clone()),
                }
            }
            if partial {
                // Not (satisfier \ term): the values outside the satisfier, and the term.
                let mut set = assigned.complement();
                set.union_with(&term.set);
                merged.push(Term { var: term.var, set });
            }
            merged.retain(|term| !term.set.is_full());
            incompatibility = self.store(Incompatibility {
                terms: merged,
                cause: Cause::Derived(incompatibility, cause),
            });
        }
    }
}
