//! A deterministic generator for seeded model tests (xorshift64*, as in
//! `xtask/src/fixtures.rs`), so a failing case reproduces from its seed.

pub(super) struct Rng(u64);

impl Rng {
    pub(super) fn new(seed: u64) -> Self {
        // xorshift never leaves a zero state. Mixing and setting the low bit
        // keep each seed distinct and nonzero.
        Self(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1)
    }

    /// A value in `0..bound`, or 0 when `bound` is 0.
    pub(super) fn below(&mut self, bound: usize) -> usize {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        let value = self.0.wrapping_mul(0x2545_f491_4f6c_dd1d);
        let bound = u64::try_from(bound.max(1)).expect("a usize fits in u64");
        usize::try_from(value % bound).expect("below a usize bound")
    }
}
