//! Väikesed std-only abivahendid: PRNG, histogramm, ajad, CPU-töö.

use std::hint::black_box;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

// ---------------------------------------------------------------- PRNG

pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        let mut r = Rng(seed ^ 0x9E37_79B9_7F4A_7C15);
        if r.0 == 0 {
            r.0 = 1;
        }
        for _ in 0..4 {
            r.next();
        }
        r
    }
    pub fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    pub fn f64(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }
    pub fn range(&mut self, lo: f64, hi: f64) -> f64 {
        lo + (hi - lo) * self.f64()
    }
    pub fn exp(&mut self, mean: f64) -> f64 {
        -mean * (1.0 - self.f64()).ln()
    }
    pub fn shuffle<T>(&mut self, v: &mut [T]) {
        for i in (1..v.len()).rev() {
            let j = (self.next() % (i as u64 + 1)) as usize;
            v.swap(i, j);
        }
    }
}

// ----------------------------------------------------------- histogramm
//
// Log-lineaarne (8 alamämbrit oktavi kohta, ~±6% täpsus), nanosekundites.
// Töölised saadavad hõreda kodeeringu, orkestraator liidab need kokku —
// nii saab protsentiile arvutada KÕIGI protsesside näidiste peal, mitte
// protsentiilide keskmisena.

pub const HSZ: usize = 512;

#[derive(Clone)]
pub struct Hist {
    pub c: Vec<u64>,
    pub n: u64,
    pub max: u64,
}

impl Hist {
    pub fn new() -> Self {
        Hist { c: vec![0; HSZ], n: 0, max: 0 }
    }
    fn idx(v: u64) -> usize {
        if v < 8 {
            return v as usize;
        }
        let p = 63 - v.leading_zeros() as usize;
        let sub = ((v >> (p - 3)) & 7) as usize;
        ((p - 2) * 8 + sub).min(HSZ - 1)
    }
    fn lower(i: usize) -> u64 {
        if i < 8 {
            i as u64
        } else {
            let p = i / 8 + 2;
            (8 + (i % 8) as u64) << (p - 3)
        }
    }
    fn width(i: usize) -> u64 {
        if i < 8 {
            1
        } else {
            1u64 << (i / 8 - 1)
        }
    }
    pub fn add(&mut self, v: u64) {
        self.c[Self::idx(v)] += 1;
        self.n += 1;
        if v > self.max {
            self.max = v;
        }
    }
    pub fn merge(&mut self, o: &Hist) {
        for i in 0..HSZ {
            self.c[i] += o.c[i];
        }
        self.n += o.n;
        if o.max > self.max {
            self.max = o.max;
        }
    }
    /// Protsentiil mikrosekundites (NaN, kui näidiseid pole).
    pub fn pct_us(&self, p: f64) -> f64 {
        if self.n == 0 {
            return f64::NAN;
        }
        if p >= 1.0 {
            return self.max as f64 / 1000.0;
        }
        let rank = ((self.n as f64) * p).ceil().max(1.0) as u64;
        let mut acc = 0u64;
        for i in 0..HSZ {
            acc += self.c[i];
            if acc >= rank {
                let mid = Self::lower(i) as f64 + Self::width(i) as f64 / 2.0;
                return mid.min(self.max as f64) / 1000.0;
            }
        }
        self.max as f64 / 1000.0
    }
    pub fn encode(&self) -> String {
        let body: Vec<String> = (0..HSZ)
            .filter(|&i| self.c[i] > 0)
            .map(|i| format!("{}:{}", i, self.c[i]))
            .collect();
        format!("{}|{}", self.max, body.join(","))
    }
    pub fn decode(s: &str) -> Hist {
        let mut h = Hist::new();
        let (m, body) = s.split_once('|').unwrap_or(("0", ""));
        h.max = m.parse().unwrap_or(0);
        for part in body.split(',') {
            if let Some((i, c)) = part.split_once(':') {
                if let (Ok(i), Ok(c)) = (i.parse::<usize>(), c.parse::<u64>()) {
                    if i < HSZ {
                        h.c[i] += c;
                        h.n += c;
                    }
                }
            }
        }
        h
    }
}

/// Seisaku lävi: üle selle loetakse iga juhtum eraldi (täpne arv, mitte
/// histogrammi ämber).
pub const STALL_NS: u64 = 100_000_000;

/// Ühe klassi latentsid: ärkamine, reaktsioon ja seisakute arv.
#[derive(Clone)]
pub struct Lat {
    pub wake: Hist,
    pub resp: Hist,
    pub stalls: u64,  // reaktsioon > 100 ms
    pub wstalls: u64, // neist juba ärkamine > 100 ms
}

impl Lat {
    pub fn new() -> Self {
        Lat { wake: Hist::new(), resp: Hist::new(), stalls: 0, wstalls: 0 }
    }
    pub fn add(&mut self, wake_ns: u64, resp_ns: u64) {
        self.wake.add(wake_ns);
        self.resp.add(resp_ns);
        if resp_ns > STALL_NS {
            self.stalls += 1;
        }
        if wake_ns > STALL_NS {
            self.wstalls += 1;
        }
    }
    pub fn merge(&mut self, o: &Lat) {
        self.wake.merge(&o.wake);
        self.resp.merge(&o.resp);
        self.stalls += o.stalls;
        self.wstalls += o.wstalls;
    }
}

// --------------------------------------------------------------- ajad

pub fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn dur_ns(later: Instant, earlier: Instant) -> u64 {
    later.saturating_duration_since(earlier).as_nanos() as u64
}

pub fn sleep_until(t: Instant) {
    let now = Instant::now();
    if t > now {
        std::thread::sleep(t - now);
    }
}

pub fn micros(us: f64) -> Duration {
    Duration::from_nanos((us.max(0.0) * 1000.0) as u64)
}

// ------------------------------------------------------------ CPU-töö

pub fn spin_iters(n: u64) {
    let mut x = 0x9E37_79B9_7F4A_7C15u64;
    for _ in 0..n {
        x = black_box(x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407));
    }
    black_box(x);
}

/// Iteratsioone mikrosekundis (kiireim 7 mõõtmisest = koormamata kiirus).
pub fn calibrate_ips() -> f64 {
    let n = 100_000u64;
    let mut best = f64::MAX;
    for _ in 0..7 {
        let t = Instant::now();
        spin_iters(n);
        let us = t.elapsed().as_secs_f64() * 1e6;
        if us < best {
            best = us;
        }
    }
    n as f64 / best.max(1.0)
}

pub fn spin_us(us: f64, ips: f64) {
    spin_iters((us * ips) as u64);
}
