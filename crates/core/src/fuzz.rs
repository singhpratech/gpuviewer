/// xorshift64* — deterministic per seed.
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(seed | 1)
    }
    pub fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    pub fn below(&mut self, n: u64) -> u64 {
        if n == 0 {
            0
        } else {
            self.next() % n
        }
    }
    pub fn chance(&mut self, one_in: u64) -> bool {
        self.below(one_in) == 0
    }
    pub fn pick<'a, T>(&mut self, xs: &'a [T]) -> &'a T {
        &xs[self.below(xs.len() as u64) as usize]
    }
    /// An "interesting" u64: edges, small values, or anything.
    pub fn u64_edge(&mut self) -> u64 {
        match self.below(6) {
            0 => *self.pick(&[
                0,
                1,
                u64::MAX,
                u64::MAX - 1,
                u32::MAX as u64,
                i64::MAX as u64,
            ]),
            1 => self.below(1000),
            2 => self.below(1 << 40),
            _ => self.next(),
        }
    }
    /// An f32 drawn from raw bits half the time: NaN, ±inf, subnormals all appear.
    pub fn f32_any(&mut self) -> f32 {
        if self.chance(2) {
            f32::from_bits(self.next() as u32)
        } else {
            *self.pick(&[0.0, -0.0, 100.0, 100.1, -1.0, f32::NAN, f32::INFINITY, 1e30])
        }
    }
    pub fn f64_any(&mut self) -> f64 {
        if self.chance(2) {
            f64::from_bits(self.next())
        } else {
            *self.pick(&[
                0.0,
                -0.0,
                100.0,
                100.1,
                -1.0,
                f64::NAN,
                f64::INFINITY,
                1e30,
                1.8e19,
            ])
        }
    }
    pub fn bytes(&mut self, max_len: usize) -> Vec<u8> {
        let n = self.below(max_len as u64 + 1) as usize;
        (0..n).map(|_| self.next() as u8).collect()
    }
    /// Text biased toward the separators parsers split on, plus unicode and controls.
    pub fn text(&mut self, max_len: usize) -> String {
        const ALPHABET: &[&str] = &[
            "a",
            "Z",
            "0",
            "9",
            "1",
            " ",
            "\t",
            "\n",
            "\r",
            ":",
            ";",
            ",",
            ".",
            "|",
            "(",
            ")",
            "/",
            "-",
            "_",
            "=",
            "\0",
            "*",
            "#",
            "é",
            "日",
            "🙂",
            "\u{202e}",
            "ns",
            "KiB",
            "MiB",
            "0x",
            "ffff",
            "-1",
            "18446744073709551615",
            "99999999999999999999",
            "nan",
            "inf",
            "drm-",
            "engine-",
            "cpu",
            "btime",
            "NVRM: Xid (PCI:",
        ];
        let n = self.below(max_len as u64 + 1) as usize;
        let mut s = String::new();
        for _ in 0..n {
            s.push_str(self.pick::<&str>(ALPHABET));
        }
        s
    }
    /// Mutate a valid input: delete, duplicate, swap in random tokens, truncate.
    pub fn mutate(&mut self, base: &str) -> String {
        let mut s: Vec<char> = base.chars().collect();
        for _ in 0..=self.below(6) {
            if s.is_empty() {
                break;
            }
            let i = self.below(s.len() as u64) as usize;
            match self.below(5) {
                0 => {
                    s.remove(i);
                }
                1 => {
                    let c = s[i];
                    s.insert(i, c);
                }
                2 => s[i] = *self.pick(&['0', '9', ' ', ':', '\n', '(', ')', '-', 'x', '\u{0}']),
                3 => s.truncate(i),
                _ => {
                    let t: Vec<char> = self.text(4).chars().collect();
                    for (k, c) in t.into_iter().enumerate() {
                        s.insert(i + k, c);
                    }
                }
            }
        }
        s.into_iter().collect()
    }
}

/// A utilization-like reading must be absent or a finite 0..=100.
pub fn assert_pct(v: Option<f32>, ctx: &dyn std::fmt::Debug) {
    if let Some(p) = v {
        assert!(
            p.is_finite() && (0.0..=100.0).contains(&p),
            "percentage out of range: {p} for {ctx:?}"
        );
    }
}
