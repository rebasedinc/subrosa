//! Core data structures: dense IDs, interned symbols, bit sets, and graphs.

mod bitset;
mod csr;
pub mod hash;
mod id;
mod intern;
#[cfg(test)]
mod seeded;

pub use bitset::{BitSet, Iter as BitSetIter};
pub use csr::Csr;
pub use id::Id;
pub use intern::{Interner, Joining, Names, Sym};
