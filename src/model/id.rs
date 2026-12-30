//! Dense typed IDs.

use std::{
    cmp::Ordering,
    fmt,
    hash::{Hash, Hasher},
    marker::PhantomData,
};

/// A dense index into a table of `T`s, which `T` only tags. IDs are `u32`, so a table holds at most 2³² − 1
/// entries.
pub struct Id<T> {
    raw: u32,
    tag: PhantomData<fn() -> T>,
}

impl<T> Id<T> {
    /// Wraps a raw index.
    pub const fn from_raw(raw: u32) -> Self {
        Self { raw, tag: PhantomData }
    }

    /// The raw index.
    pub const fn raw(self) -> u32 {
        self.raw
    }

    /// The index as a `usize`, for slice access.
    pub const fn index(self) -> usize {
        self.raw as usize
    }

    /// The ID for position `index`, or `None` beyond `u32::MAX`.
    pub fn from_index(index: usize) -> Option<Self> {
        u32::try_from(index).ok().map(Self::from_raw)
    }

    /// Every ID of a table with `count` entries, in order.
    ///
    /// # Panics
    ///
    /// Panics if `count` exceeds `u32::MAX`.
    pub fn range(count: usize) -> impl ExactSizeIterator<Item = Self> + Clone + use<T> {
        let count = u32::try_from(count).expect("IDs are u32");
        (0..count).map(Self::from_raw)
    }
}

// Manual impls: derives would wrongly require `T: Clone`, `T: Eq`, and so on.
impl<T> Clone for Id<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> Copy for Id<T> {}

impl<T> PartialEq for Id<T> {
    fn eq(&self, other: &Self) -> bool {
        self.raw == other.raw
    }
}

impl<T> Eq for Id<T> {}

impl<T> PartialOrd for Id<T> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl<T> Ord for Id<T> {
    fn cmp(&self, other: &Self) -> Ordering {
        self.raw.cmp(&other.raw)
    }
}

impl<T> Hash for Id<T> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.raw.hash(state);
    }
}

impl<T> fmt::Debug for Id<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Id({})", self.raw)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Node;

    /// Contract: ids are hash keys by raw value, which `FastSet` and `FastMap` rely on. Catches a `Hash` that disagrees
    /// with `Eq`, which gives duplicates and missed lookups. Oracle: the distinct raw values, by hand.
    #[test]
    fn ids_are_hash_keys_by_raw_value() {
        use crate::model::hash::{FastMap, FastSet};
        let id = Id::<Node>::from_raw;

        let set: FastSet<Id<Node>> = [id(7), id(9), id(7)].into_iter().collect();
        let mut keys: Vec<u32> = set.iter().map(|id| id.raw()).collect();
        keys.sort_unstable();
        assert_eq!(keys, [7, 9]);

        let mut map: FastMap<Id<Node>, &str> = FastMap::default();
        map.insert(id(7), "first");
        map.insert(id(9), "other");
        map.insert(id(7), "second");
        assert_eq!(
            (map.len(), map.get(&id(7)), map.get(&id(9))),
            (2, Some(&"second"), Some(&"other"))
        );
    }
}
