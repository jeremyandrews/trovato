//! Python's `random.Random(seed).sample(population, k)`, so a printed base
//! seed draws the same sample of a large selection it drew when the gate was
//! Python: the Mersenne Twister (MT19937) seeded as CPython seeds it from an
//! integer, and `sample`'s two algorithms.

const N: usize = 624;
const M: usize = 397;

/// The generator `random.Random(seed)` is.
pub struct PyRandom {
    mt: [u32; N],
    index: usize,
}

impl PyRandom {
    /// `random.Random(seed)` for a non-negative integer seed.
    pub fn new(seed: u64) -> Self {
        // CPython's random_seed: the integer's 32 bit words, least first,
        // at least one.
        let mut key = vec![(seed & 0xffff_ffff) as u32];
        if seed >> 32 != 0 {
            key.push((seed >> 32) as u32);
        }
        let mut r = PyRandom {
            mt: [0; N],
            index: N,
        };
        r.init_by_array(&key);
        r
    }

    fn init_genrand(&mut self, s: u32) {
        self.mt[0] = s;
        for i in 1..N {
            let prev = self.mt[i - 1];
            self.mt[i] = 1_812_433_253u32
                .wrapping_mul(prev ^ (prev >> 30))
                .wrapping_add(i as u32);
        }
        self.index = N;
    }

    fn init_by_array(&mut self, key: &[u32]) {
        self.init_genrand(19_650_218);
        let (mut i, mut j) = (1usize, 0usize);
        for _ in 0..N.max(key.len()) {
            let prev = self.mt[i - 1];
            self.mt[i] = (self.mt[i] ^ (prev ^ (prev >> 30)).wrapping_mul(1_664_525))
                .wrapping_add(key[j])
                .wrapping_add(j as u32);
            i += 1;
            j += 1;
            if i >= N {
                self.mt[0] = self.mt[N - 1];
                i = 1;
            }
            if j >= key.len() {
                j = 0;
            }
        }
        for _ in 0..N - 1 {
            let prev = self.mt[i - 1];
            self.mt[i] = (self.mt[i] ^ (prev ^ (prev >> 30)).wrapping_mul(1_566_083_941))
                .wrapping_sub(i as u32);
            i += 1;
            if i >= N {
                self.mt[0] = self.mt[N - 1];
                i = 1;
            }
        }
        self.mt[0] = 0x8000_0000;
    }

    fn genrand_u32(&mut self) -> u32 {
        const UPPER: u32 = 0x8000_0000;
        const LOWER: u32 = 0x7fff_ffff;
        const MATRIX_A: u32 = 0x9908_b0df;
        if self.index >= N {
            for kk in 0..N {
                let y = (self.mt[kk] & UPPER) | (self.mt[(kk + 1) % N] & LOWER);
                let mag = if y & 1 == 1 { MATRIX_A } else { 0 };
                self.mt[kk] = self.mt[(kk + M) % N] ^ (y >> 1) ^ mag;
            }
            self.index = 0;
        }
        let mut y = self.mt[self.index];
        self.index += 1;
        y ^= y >> 11;
        y ^= (y << 7) & 0x9d2c_5680;
        y ^= (y << 15) & 0xefc6_0000;
        y ^= y >> 18;
        y
    }

    /// `getrandbits(k)` for `k` up to 32.
    fn getrandbits(&mut self, k: u32) -> u32 {
        if k == 0 {
            return 0;
        }
        self.genrand_u32() >> (32 - k)
    }

    /// `_randbelow(n)` for `0 < n < 2**32`.
    fn randbelow(&mut self, n: usize) -> usize {
        let k = usize::BITS - n.leading_zeros();
        loop {
            let r = self.getrandbits(k) as usize;
            if r < n {
                return r;
            }
        }
    }

    /// `sample(population, k)`: `k` distinct elements, in the order drawn.
    /// `k` greater than the population takes all of it, where Python raises.
    pub fn sample<T: Clone>(&mut self, population: &[T], k: usize) -> Vec<T> {
        let n = population.len();
        let k = k.min(n);
        let mut setsize = 21usize;
        if k > 5 {
            // 4 ** ceil(log(k * 3, 4))
            let e = ((k * 3) as f64).ln() / 4f64.ln();
            setsize += 4usize.pow(e.ceil() as u32);
        }
        let mut out = Vec::with_capacity(k);
        if n <= setsize {
            let mut pool: Vec<T> = population.to_vec();
            for i in 0..k {
                let j = self.randbelow(n - i);
                out.push(pool[j].clone());
                pool[j] = pool[n - i - 1].clone();
            }
        } else {
            let mut selected = std::collections::HashSet::new();
            for _ in 0..k {
                let mut j = self.randbelow(n);
                while selected.contains(&j) {
                    j = self.randbelow(n);
                }
                selected.insert(j);
                out.push(population[j].clone());
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Python 3's `random.Random(seed).sample(range(n), 40)`, recorded.
    #[test]
    fn samples_match_python() {
        let cases: [(u64, usize, [usize; 40]); 5] = [
            (
                1000,
                45,
                [
                    27, 42, 6, 25, 22, 4, 29, 10, 34, 44, 8, 14, 15, 23, 21, 32, 43, 30, 35, 11, 7,
                    33, 5, 1, 38, 39, 31, 13, 28, 0, 12, 17, 36, 24, 3, 18, 2, 26, 9, 41,
                ],
            ),
            (
                7,
                300,
                [
                    165, 77, 202, 24, 37, 274, 48, 187, 298, 29, 259, 109, 19, 44, 222, 214, 35,
                    123, 46, 282, 217, 30, 289, 63, 114, 31, 295, 299, 203, 25, 113, 23, 285, 68,
                    148, 73, 276, 60, 292, 157,
                ],
            ),
            (
                2_147_483_647,
                41,
                [
                    20, 7, 12, 18, 21, 0, 34, 38, 9, 13, 16, 14, 10, 40, 36, 19, 25, 27, 11, 17,
                    35, 30, 4, 1, 15, 33, 23, 22, 24, 3, 26, 31, 29, 8, 39, 32, 6, 28, 37, 5,
                ],
            ),
            (
                5,
                1000,
                [
                    637, 261, 759, 367, 814, 707, 965, 861, 757, 667, 944, 542, 29, 860, 476, 794,
                    255, 664, 53, 922, 160, 115, 380, 480, 889, 252, 389, 556, 104, 587, 13, 748,
                    221, 417, 286, 186, 938, 888, 784, 398,
                ],
            ),
            (
                123_456_789_012,
                50,
                [
                    24, 41, 1, 16, 8, 26, 12, 9, 28, 14, 25, 39, 33, 43, 11, 23, 3, 17, 42, 10, 46,
                    37, 2, 4, 34, 0, 21, 31, 29, 22, 36, 27, 15, 32, 48, 7, 20, 47, 40, 49,
                ],
            ),
        ];
        for (seed, n, want) in cases {
            let pop: Vec<usize> = (0..n).collect();
            assert_eq!(
                PyRandom::new(seed).sample(&pop, 40),
                want,
                "seed {seed}, n {n}"
            );
        }
    }
}
