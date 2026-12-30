//! Fixed-domain bit sets over dense IDs.

use std::{fmt, marker::PhantomData};

use super::Id;

/// A set of `Id<T>` below a fixed domain size, one bit for each ID.
pub struct BitSet<T> {
    words: Words,
    domain: usize,
    tag: PhantomData<fn() -> T>,
}

/// The words of a set: in the value for a domain of at most two words, else on the heap, so the many small sets of a
/// solver allocate nothing.
#[derive(Clone)]
enum Words {
    Inline([u64; 2]),
    Heap(Box<[u64]>),
}

impl<T> BitSet<T> {
    /// An empty set that can hold IDs `0..domain`.
    pub fn new(domain: usize) -> Self {
        Self::filled(domain, 0)
    }

    /// Every ID below the domain boundary.
    pub(crate) fn full(domain: usize) -> Self {
        let mut set = Self::filled(domain, u64::MAX);
        set.mask_tail();
        set
    }

    fn filled(domain: usize, word: u64) -> Self {
        let count = domain.div_ceil(64);
        let words = match count {
            0..=2 => Words::Inline([word; 2]),
            _ => Words::Heap(vec![word; count].into_boxed_slice()),
        };
        Self {
            words,
            domain,
            tag: PhantomData,
        }
    }

    fn words(&self) -> &[u64] {
        match &self.words {
            Words::Inline(words) => &words[..self.domain.div_ceil(64)],
            Words::Heap(words) => words,
        }
    }

    fn words_mut(&mut self) -> &mut [u64] {
        match &mut self.words {
            Words::Inline(words) => &mut words[..self.domain.div_ceil(64)],
            Words::Heap(words) => words,
        }
    }

    /// The domain size: every member is below it.
    pub fn domain(&self) -> usize {
        self.domain
    }

    /// Adds `id`. Returns whether it was absent.
    ///
    /// # Panics
    ///
    /// Panics if `id` is outside the domain.
    pub fn insert(&mut self, id: Id<T>) -> bool {
        let (word, mask) = self.locate(id);
        let words = self.words_mut();
        let absent = words[word] & mask == 0;
        words[word] |= mask;
        absent
    }

    /// Removes `id`. Returns whether it was present.
    ///
    /// # Panics
    ///
    /// Panics if `id` is outside the domain.
    pub fn remove(&mut self, id: Id<T>) -> bool {
        let (word, mask) = self.locate(id);
        let words = self.words_mut();
        let present = words[word] & mask != 0;
        words[word] &= !mask;
        present
    }

    /// Whether `id` is a member. IDs outside the domain never are.
    pub fn contains(&self, id: Id<T>) -> bool {
        id.index() < self.domain && self.words()[id.index() / 64] & (1 << (id.index() % 64)) != 0
    }

    /// The number of members.
    pub fn len(&self) -> usize {
        self.words().iter().map(|word| word.count_ones() as usize).sum()
    }

    /// Whether the set has no members.
    pub fn is_empty(&self) -> bool {
        self.words().iter().all(|&word| word == 0)
    }

    pub(crate) fn is_full(&self) -> bool {
        let Some((&last, rest)) = self.words().split_last() else {
            return true;
        };
        last == self.tail() && rest.iter().all(|&word| word == u64::MAX)
    }

    /// Removes every member.
    pub fn clear(&mut self) {
        self.words_mut().fill(0);
    }

    /// Adds each member of `other`. Returns whether anything was added.
    ///
    /// # Panics
    ///
    /// Panics if the domains differ.
    pub fn union_with(&mut self, other: &Self) -> bool {
        self.zip_with(other, |a, b| a | b)
    }

    /// Keeps only the members that are also in `other`. Returns whether
    /// anything was removed.
    ///
    /// # Panics
    ///
    /// Panics if the domains differ.
    pub fn intersect_with(&mut self, other: &Self) -> bool {
        self.zip_with(other, |a, b| a & b)
    }

    /// The IDs of the domain that are not members.
    #[must_use]
    pub fn complement(&self) -> Self {
        let mut set = Self::new(self.domain);
        let words = set.words_mut();
        for (word, &mine) in words.iter_mut().zip(self.words()) {
            *word = !mine;
        }
        set.mask_tail();
        set
    }

    fn tail(&self) -> u64 {
        u64::MAX >> (self.domain.wrapping_neg() % 64)
    }

    fn mask_tail(&mut self) {
        let mask = self.tail();
        if let Some(last) = self.words_mut().last_mut() {
            *last &= mask;
        }
    }

    /// Whether each member is also a member of `other`.
    ///
    /// # Panics
    ///
    /// Panics if the domains differ.
    pub fn is_subset(&self, other: &Self) -> bool {
        assert_eq!(self.domain, other.domain, "bit set domains differ");
        self.words().iter().zip(other.words()).all(|(a, b)| a & !b == 0)
    }

    /// Whether each member that is also a member of `with` is a member of `other`.
    ///
    /// # Panics
    ///
    /// Panics if the domains differ.
    pub fn is_subset_with(&self, with: &Self, other: &Self) -> bool {
        assert!(
            self.domain == with.domain && self.domain == other.domain,
            "bit set domains differ"
        );
        (self.words().iter().zip(with.words()).zip(other.words())).all(|((a, w), b)| a & w & !b == 0)
    }

    /// Whether no member is also a member of `other`.
    ///
    /// # Panics
    ///
    /// Panics if the domains differ.
    pub fn is_disjoint(&self, other: &Self) -> bool {
        assert_eq!(self.domain, other.domain, "bit set domains differ");
        self.words().iter().zip(other.words()).all(|(a, b)| a & b == 0)
    }

    /// The largest member.
    pub fn last(&self) -> Option<Id<T>> {
        let (index, word) = self.words().iter().enumerate().rev().find(|(_, word)| **word != 0)?;
        Id::from_index(index * 64 + 63 - word.leading_zeros() as usize)
    }

    /// Members in ascending order.
    pub fn iter(&self) -> Iter<'_, T> {
        let words = self.words();
        Iter {
            words,
            index: 0,
            current: words.first().copied().unwrap_or(0),
            tag: PhantomData,
        }
    }

    fn locate(&self, id: Id<T>) -> (usize, u64) {
        assert!(
            id.index() < self.domain,
            "{id:?} is outside a bit set of domain {}",
            self.domain
        );
        (id.index() / 64, 1 << (id.index() % 64))
    }

    fn zip_with(&mut self, other: &Self, op: impl Fn(u64, u64) -> u64) -> bool {
        assert_eq!(self.domain, other.domain, "bit set domains differ");
        let mut changed = false;
        for (word, &theirs) in self.words_mut().iter_mut().zip(other.words()) {
            let next = op(*word, theirs);
            changed |= next != *word;
            *word = next;
        }
        changed
    }
}

impl<T> Clone for BitSet<T> {
    fn clone(&self) -> Self {
        Self {
            words: self.words.clone(),
            domain: self.domain,
            tag: PhantomData,
        }
    }
}

impl<T> PartialEq for BitSet<T> {
    fn eq(&self, other: &Self) -> bool {
        self.domain == other.domain && self.words() == other.words()
    }
}

impl<T> Eq for BitSet<T> {}

impl<T> fmt::Debug for BitSet<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_set().entries(self.iter().map(Id::raw)).finish()
    }
}

impl<'a, T> IntoIterator for &'a BitSet<T> {
    type Item = Id<T>;
    type IntoIter = Iter<'a, T>;

    fn into_iter(self) -> Iter<'a, T> {
        self.iter()
    }
}

/// Members of a [`BitSet`] in ascending order.
pub struct Iter<'a, T> {
    words: &'a [u64],
    index: usize,
    current: u64,
    tag: PhantomData<fn() -> T>,
}

impl<T> fmt::Debug for Iter<'_, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Iter")
            .field("word", &self.index)
            .finish_non_exhaustive()
    }
}

impl<T> Iterator for Iter<'_, T> {
    type Item = Id<T>;

    fn next(&mut self) -> Option<Id<T>> {
        while self.current == 0 {
            self.index += 1;
            self.current = *self.words.get(self.index)?;
        }
        let bit = self.current.trailing_zeros() as usize;
        self.current &= self.current - 1;
        Id::from_index(self.index * 64 + bit)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::{super::seeded::Rng, *};

    struct Node;

    fn set(domain: usize, members: &[u32]) -> BitSet<Node> {
        let mut set = BitSet::new(domain);
        for &member in members {
            set.insert(Id::from_raw(member));
        }
        set
    }

    fn members(set: &BitSet<Node>) -> Vec<u32> {
        set.iter().map(Id::raw).collect()
    }

    /// Contract: inserting an id outside the domain panics, because it is a bug
    /// in the caller. Catches a set that writes past its words or grows without
    /// a sign.
    #[test]
    #[should_panic(expected = "outside a bit set")]
    fn insert_outside_the_domain_panics() {
        set(10, &[10]);
    }

    /// A random subset of `0..domain` and the same subset as a model.
    fn random_set(rng: &mut Rng, domain: usize) -> (BitSet<Node>, BTreeSet<u32>) {
        let model: BTreeSet<u32> = (0..rng.below(domain + 1))
            .map(|_| u32::try_from(rng.below(domain)).unwrap())
            .collect();
        let raw: Vec<u32> = model.iter().copied().collect();
        (set(domain, &raw), model)
    }

    /// Contract: each `BitSet` operation behaves as on a set of integers, and `insert`, `remove`, `union_with`, and
    /// `intersect_with` return whether the set changed. Catches skipped final word bits, wrong change flags, a
    /// `contains` that reads past the domain, and a subset check with wrong operands. Oracle: a `BTreeSet<u32>` model,
    /// on 2,000 seeded sequences of 1 to 40 operations, over domains at and near word boundaries.
    #[test]
    fn operations_match_a_set_model() {
        const DOMAINS: [usize; 9] = [0, 1, 63, 64, 65, 127, 128, 129, 200];
        for domain in DOMAINS {
            let all = BitSet::<Node>::full(domain);
            assert_eq!(members(&all), (0..u32::try_from(domain).unwrap()).collect::<Vec<_>>());
            assert!(all.is_full());
        }
        for seed in 0..2_000 {
            let mut rng = Rng::new(seed);
            let domain = DOMAINS[rng.below(DOMAINS.len())];
            let (mut bits, mut model) = random_set(&mut rng, domain);
            for step in 0..1 + rng.below(40) {
                assert_eq!(bits.is_full(), model.len() == domain);
                let at = format!("seed {seed}, step {step}, domain {domain}");
                let member = u32::try_from(rng.below(domain)).unwrap();
                match rng.below(6) {
                    0 if domain > 0 => {
                        assert_eq!(
                            bits.insert(Id::from_raw(member)),
                            model.insert(member),
                            "{at}: insert {member}"
                        );
                    }
                    1 if domain > 0 => {
                        assert_eq!(
                            bits.remove(Id::from_raw(member)),
                            model.remove(&member),
                            "{at}: remove {member}"
                        );
                    }
                    2 => {
                        // At, just past, and far past the domain, which
                        // must not be read as a word index.
                        let probe = match rng.below(4) {
                            0 => u32::MAX,
                            1 => u32::try_from(domain + 128).unwrap(),
                            _ => u32::try_from(rng.below(domain + 2)).unwrap(),
                        };
                        assert_eq!(
                            bits.contains(Id::from_raw(probe)),
                            model.contains(&probe),
                            "{at}: contains {probe}"
                        );
                    }
                    3 => {
                        bits.clear();
                        model.clear();
                    }
                    operation => {
                        let (other, theirs) = random_set(&mut rng, domain);
                        let (changed, next): (bool, BTreeSet<u32>) = match operation {
                            4 => (bits.union_with(&other), model.union(&theirs).copied().collect()),
                            _ => (
                                bits.intersect_with(&other),
                                model.intersection(&theirs).copied().collect(),
                            ),
                        };
                        assert_eq!(changed, next != model, "{at}: operation {operation} with {theirs:?}");
                        model = next;
                    }
                }
                let raw: Vec<u32> = model.iter().copied().collect();
                assert_eq!(members(&bits), raw, "{at}: iter");
                assert_eq!(
                    (bits.len(), bits.is_empty()),
                    (model.len(), model.is_empty()),
                    "{at}: len"
                );
                assert_eq!(bits, set(domain, &raw), "{at}: ==");
            }
            let (other, theirs) = random_set(&mut rng, domain);
            let (with, selected) = random_set(&mut rng, domain);
            assert_eq!(
                (
                    bits.is_subset(&other),
                    bits.is_subset_with(&with, &other),
                    bits.is_disjoint(&other),
                    bits.last().map(Id::raw),
                    bits == other,
                ),
                (
                    model.is_subset(&theirs),
                    model.intersection(&selected).all(|member| theirs.contains(member)),
                    model.is_disjoint(&theirs),
                    model.last().copied(),
                    model == theirs,
                ),
                "seed {seed}, domain {domain}: predicates"
            );
            let complement: Vec<u32> = (0..u32::try_from(domain).unwrap())
                .filter(|member| !model.contains(member))
                .collect();
            assert_eq!(
                members(&bits.complement()),
                complement,
                "seed {seed}, domain {domain}: complement"
            );
        }
    }
}
