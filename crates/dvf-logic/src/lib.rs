//! Similarity, duration window, star groups, auto-select, settings.
//!
//! The pure decision logic of the duplicate finder. Nothing here decodes video or touches the GUI.

pub mod autoselect;
pub mod group;
pub mod settings;
pub mod similarity;
pub mod window;

pub use autoselect::{KeepRule, KeeperKey, exact_copies, keeper_index};
pub use group::{NodeKey, best_edges, build_groups, rereference};
pub use similarity::{similarity, similarity_of};
pub use window::{duration_candidates, duration_candidates_brute, duration_tolerance};

/// A small seeded PRNG (SplitMix64) for the randomised tests.
#[cfg(test)]
pub(crate) mod test_rng {
    pub struct Rng(u64);

    impl Rng {
        pub fn new(seed: u64) -> Self {
            Rng(seed)
        }

        pub fn next_u64(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        }

        /// A value in 0..n (n > 0).
        pub fn below(&mut self, n: u64) -> u64 {
            self.next_u64() % n
        }

        /// A value in [0, 1).
        pub fn unit(&mut self) -> f64 {
            (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
        }

        pub fn shuffle<T>(&mut self, v: &mut [T]) {
            for i in (1..v.len()).rev() {
                let j = self.below(i as u64 + 1) as usize;
                v.swap(i, j);
            }
        }
    }
}
