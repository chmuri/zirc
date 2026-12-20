//! Deterministic, zero-dependency PRNGs (`Xorshift64` and `SplitMix64`) for
//! reproducible fuzz-like mutation testing.

/// Deterministic 64-bit xorshift pseudo-random number generator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Xorshift64 {
    state: u64,
}

impl Xorshift64 {
    /// Creates a new generator from `seed`. If `seed` is `0`, a fixed non-zero
    /// fallback seed is used so the sequence does not degenerate to zeros.
    #[must_use]
    pub const fn new(seed: u64) -> Self {
        Self {
            state: if seed == 0 {
                0x9E37_79B9_7F4A_7C15
            } else {
                seed
            },
        }
    }

    /// Generates the next pseudo-random `u64`.
    pub fn next_u64(&mut self) -> u64 {
        let mut x = self.state;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.state = x;
        x
    }

    /// Generates a pseudo-random `usize` in `0..upper` (or `0` if `upper == 0`).
    pub fn next_usize(&mut self, upper: usize) -> usize {
        if upper == 0 {
            return 0;
        }
        let value = self.next_u64() % (upper as u64);
        value as usize
    }

    /// Fills `buf` with deterministic pseudo-random bytes.
    pub fn fill_bytes(&mut self, buf: &mut [u8]) {
        for chunk in buf.chunks_mut(8) {
            let bytes = self.next_u64().to_le_bytes();
            let n = chunk.len();
            chunk.copy_from_slice(&bytes[..n]);
        }
    }

    /// Mutates `input` in place with `mutations` small byte operations
    /// (bit flip, byte replace, or truncation).
    pub fn mutate_bytes(&mut self, input: &mut Vec<u8>, mutations: usize) {
        for _ in 0..mutations {
            if input.is_empty() {
                let b = (self.next_u64() & 0xFF) as u8;
                input.push(b);
                continue;
            }
            let op = self.next_u64() % 3;
            let idx = self.next_usize(input.len());
            match op {
                0 => {
                    let bit = 1u8 << (self.next_u64() % 8);
                    input[idx] ^= bit;
                }
                1 => {
                    input[idx] = (self.next_u64() & 0xFF) as u8;
                }
                _ => {
                    if input.len() > 1 {
                        input.remove(idx);
                    }
                }
            }
        }
    }
}

/// Deterministic 64-bit SplitMix64 generator, useful for deriving independent seeds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    /// Creates a new SplitMix64 generator from `seed`.
    #[must_use]
    pub const fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    /// Generates the next mixed `u64`.
    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
}
