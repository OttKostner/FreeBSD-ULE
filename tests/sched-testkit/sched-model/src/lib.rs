//! Kerneli-vaba matemaatiline "digitaalne kaksik" FreeBSD ULE ajastaja
//! (`sys/kern/sched_ule.c`) interaktiivsuse-skoori, prioriteedi ja
//! ajaviilu (slice) arvutustest.
//!
//! Eesmärk: enne kerneli C-koodi puutumist saab siin valideerida
//! algoritmilisi muudatusettepanekuid (nt hüsterees, EMA-lagunemine,
//! skoori-järgi skaleeritud kvant) puhaste, deterministlike unit- ja
//! property-testidega. Miski siin ei puuduta ega simuleeri päris
//! ajastajat ega vaja privileege — see on ainult aritmeetika port.
//!
//! Konstandid ja valemid on võetud otse lähtekoodist (rea numbrid
//! viitavad analüüsitud `sched_ule.c` koopiale):
//!   - `SCHED_TICK_SHIFT`        rida 102
//!   - `SCHED_INTERACT_MAX/HALF` read 114-115
//!   - `SCHED_SLP_RUN_MAX/FORK`  read 112-113
//!   - `sched_interact_score()`  rida 1246
//!   - `sched_priority()`        rida 1275 (interaktiivne haru)
//!   - `sched_interact_update()` rida 1321
//!   - `tdq_slice()`             rida 436

pub const SCHED_TICK_SHIFT: u32 = 10;
pub const SCHED_INTERACT_MAX: u32 = 100;
pub const SCHED_INTERACT_HALF: u32 = 50;
/// Vaikimisi `kern.sched.ule.interact` sysctl väärtus.
pub const SCHED_INTERACT_THRESH_DEFAULT: u32 = 30;
/// Vaikimisi `SCHED_SLICE_MIN_DIVISOR`.
pub const SCHED_SLICE_MIN_DIVISOR: u32 = 6;

/// `SCHED_SLP_RUN_MAX = (hz * 5) << SCHED_TICK_SHIFT`
pub fn sched_slp_run_max(hz: u32) -> u32 {
    (hz * 5) << SCHED_TICK_SHIFT
}

/// `SCHED_SLP_RUN_FORK = (hz / 2) << SCHED_TICK_SHIFT`
pub fn sched_slp_run_fork(hz: u32) -> u32 {
    (hz / 2) << SCHED_TICK_SHIFT
}

/// Lõime akumuleeritud olek: `ts_runtime` ja `ts_slptime`, mõlemad
/// `hz`-tikkides, nihutatud `SCHED_TICK_SHIFT` võrra (nagu `td_sched`-is).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThreadStats {
    pub runtime: u32,
    pub slptime: u32,
}

// ---------------------------------------------------------------------
// BASELINE: täpne port `sched_interact_score()`-ist (rida 1246-1272)
// ---------------------------------------------------------------------
pub fn sched_interact_score(ts: ThreadStats, sched_interact: u32) -> u32 {
    if sched_interact <= SCHED_INTERACT_HALF && ts.runtime >= ts.slptime {
        return SCHED_INTERACT_HALF;
    }
    if ts.runtime > ts.slptime {
        let div = (ts.runtime / SCHED_INTERACT_HALF).max(1);
        return SCHED_INTERACT_HALF + (SCHED_INTERACT_HALF - (ts.slptime / div));
    }
    if ts.slptime > ts.runtime {
        let div = (ts.slptime / SCHED_INTERACT_HALF).max(1);
        return ts.runtime / div;
    }
    if ts.runtime != 0 {
        return SCHED_INTERACT_HALF;
    }
    0
}

/// Prioriteedinihe interaktiivses vahemikus (`sched_priority()`, rida
/// 1285-1289 haru). Tagastab `0..=interact_range` (mitte absoluutseid
/// `PRI_MIN_INTERACT` väärtusi, kuna need sõltuvad headeritest, mida
/// selles failis pole — vahemiku laius on siin parameeter).
pub fn interact_priority_offset(score: u32, sched_interact: u32, interact_range: u32) -> u32 {
    if sched_interact == 0 {
        return 0;
    }
    interact_range.saturating_mul(score) / sched_interact
}

/// Kas lõim loetakse hetkel interaktiivseks (`score < sched_interact`,
/// vt `sched_priority()` rida 1286).
pub fn is_interactive(ts: ThreadStats, sched_interact: u32) -> bool {
    sched_interact_score(ts, sched_interact) < sched_interact
}

// ---------------------------------------------------------------------
// BASELINE: täpne port `sched_interact_update()`-ist (rida 1321-1349)
// ---------------------------------------------------------------------
pub fn sched_interact_update(ts: ThreadStats, hz: u32) -> ThreadStats {
    let max = sched_slp_run_max(hz);
    let sum = ts.runtime.saturating_add(ts.slptime);
    if sum < max {
        return ts;
    }
    if sum > max * 2 {
        return if ts.runtime > ts.slptime {
            ThreadStats { runtime: max, slptime: 1 }
        } else {
            ThreadStats { runtime: 1, slptime: max }
        };
    }
    if sum > (max / 5) * 6 {
        return ThreadStats { runtime: ts.runtime / 2, slptime: ts.slptime / 2 };
    }
    ThreadStats {
        runtime: (ts.runtime / 5) * 4,
        slptime: (ts.slptime / 5) * 4,
    }
}

// ---------------------------------------------------------------------
// BASELINE: täpne port `tdq_slice()`-ist (rida 436-446)
// ---------------------------------------------------------------------
pub fn tdq_slice(sysload: u32, sched_slice: u32, sched_slice_min: u32) -> u32 {
    let load = sysload.saturating_sub(1);
    if load >= SCHED_SLICE_MIN_DIVISOR {
        return sched_slice_min;
    }
    if load <= 1 {
        return sched_slice;
    }
    sched_slice / load
}

/// Tegelik kvandi kestus tikkides -> millisekundites, antud `realstathz`.
pub fn ticks_to_ms(ticks: u32, realstathz: u32) -> f64 {
    (ticks as f64) * 1000.0 / (realstathz as f64)
}

// =======================================================================
// PAKUTUD VARIANDID (mitte kernelis olemas — siin testimiseks/võrdluseks)
// =======================================================================

/// Doc2 Variant B: hüsterees + lühike aken. Siin ainult hüstereesi osa
/// (lühikese akna EWMA on `ewma_score` funktsioonis allpool) —
/// promote alla `promote_below`, demote üle `demote_above`, muidu jää
/// eelmisesse klassi (vältimaks võnkumist läve 30 ümber, mida
/// baseline-kaljul pole üldse hüstereesi).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InteractClass {
    Interactive,
    Batch,
}

pub fn classify_hysteresis(
    score: u32,
    prev: InteractClass,
    promote_below: u32,
    demote_above: u32,
) -> InteractClass {
    match prev {
        InteractClass::Batch if score < promote_below => InteractClass::Interactive,
        InteractClass::Interactive if score > demote_above => InteractClass::Batch,
        other => other,
    }
}

/// Doc2 Variant B: EWMA-põhine "lühikese akna" skoor baasil koos
/// `alpha`-ga (fixed-point, Q16). Kasutamiseks paralleelselt
/// baseline `sched_interact_score`-iga, klass = min(lühike, pikk).
pub fn ewma_update_q16(prev_q16: u32, sample: u32, alpha_q16: u32) -> u32 {
    // new = alpha*sample + (1-alpha)*prev, Q16 fixed point.
    const ONE_Q16: u64 = 1 << 16;
    let a = alpha_q16 as u64;
    let p = prev_q16 as u64;
    let s = sample as u64;
    (((a * s) + (ONE_Q16 - a) * p) >> 16) as u32
}

/// Doc1 §5-6 / kriitika: lõimipõhine kvant, tsoonid seotud
/// `sched_interact`-iga (mitte hardkoodinud 20/40), nii et
/// sysctl-tuunimine liigub automaatselt kaasa.
pub fn tdq_slice_thread(
    score: u32,
    sched_interact: u32,
    sysload: u32,
    sched_slice: u32,
    sched_slice_min: u32,
) -> u32 {
    let base = tdq_slice(sysload, sched_slice, sched_slice_min);
    let zone1 = sched_interact / 2;
    let slice = if score < zone1 {
        base / 4
    } else if score < sched_interact {
        base / 2
    } else {
        base
    };
    slice.max(sched_slice_min)
}

/// Minimaalne, sõltuvusteta, seemnestatud PRNG (xorshift64star) — ainult
/// selleks, et testides saaks juhuslikke sisendeid genereerida
/// deterministlikult ja korratavalt, ilma välise crate'ita. See ei
/// pretendeeri krüptograafilisele kvaliteedile, ainult testikatvusele.
#[cfg(test)]
struct XorShift64(u64);

#[cfg(test)]
impl XorShift64 {
    fn new(seed: u64) -> Self {
        Self(seed | 1)
    }
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x.wrapping_mul(0x2545F4914F6CDD1D)
    }
    fn range_u32(&mut self, lo: u32, hi_inclusive: u32) -> u32 {
        let span = (hi_inclusive - lo) as u64 + 1;
        lo + (self.next_u64() % span) as u32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HZ: u32 = 1000; // FreeBSD vaikimisi hardclock
    const REALSTATHZ: u32 = 127; // vaikimisi statclock, vt sched_ule_initticks()
    const CASES: u32 = 20_000; // juhuslike testjuhtude arv iga omaduse kohta

    // -------------------------------------------------------------
    // 1) Baaskorrektsuse / vahemiku invariandid (peavad KUNAGI kehtima)
    // -------------------------------------------------------------
    #[test]
    fn score_always_in_range() {
        let mut rng = XorShift64::new(1);
        for _ in 0..CASES {
            let runtime = rng.range_u32(0, 10_000_000);
            let slptime = rng.range_u32(0, 10_000_000);
            let interact = rng.range_u32(1, SCHED_INTERACT_MAX);
            let s = sched_interact_score(ThreadStats { runtime, slptime }, interact);
            assert!(s <= 150, "skoor {s} väljus mõistlikust vahemikust (r={runtime} s={slptime} i={interact})");
        }
    }

    #[test]
    fn decay_never_increases_sum() {
        let mut rng = XorShift64::new(2);
        for _ in 0..CASES {
            let runtime = rng.range_u32(0, u32::MAX / 4);
            let slptime = rng.range_u32(0, u32::MAX / 4);
            let before = ThreadStats { runtime, slptime };
            let after = sched_interact_update(before, HZ);
            assert!(
                after.runtime.saturating_add(after.slptime)
                    <= before.runtime.saturating_add(before.slptime),
                "decay kasvatas summat: {before:?} -> {after:?}"
            );
        }
    }

    #[test]
    fn slice_within_bounds() {
        // NB: see property JÄI ESIALGU LÄBI KUKKUMA testimisel — vt
        // `tdq_slice_can_hit_zero_at_moderate_load` allpool. Baseline
        // `tdq_slice()` EI garanteeri s >= 1: kui `load` on vahemikus
        // 2..SCHED_SLICE_MIN_DIVISOR (vaikimisi 2..6) JA `sched_slice
        // < load`, jagub `sched_slice / load` täisarvuliselt nulliks.
        // See on päris koodi omadus, mitte porditud vea — invariant
        // allpool on seega tahtlikult nõrgem kui algselt eeldasin.
        let mut rng = XorShift64::new(3);
        for _ in 0..CASES {
            let sysload = rng.range_u32(0, 64);
            let sched_slice = rng.range_u32(1, 127);
            let slice_min = rng.range_u32(1, 127);
            let s = tdq_slice(sysload, sched_slice, slice_min);
            assert!(
                s <= sched_slice.max(slice_min),
                "kvant {s} ületab nii sched_slice ({sched_slice}) kui slice_min ({slice_min})"
            );
        }
    }

    /// LEID: `tdq_slice()` (rida 436-446 lähtekoodis) saab tagastada
    /// **0 tikki**, kui süsteemikoormus (load = sysload-1) jääb
    /// vahemikku `2..SCHED_SLICE_MIN_DIVISOR` JA `sched_slice < load`.
    /// Vaikeväärtustega (`sched_slice ≈ 12-13`) see praktikas ei
    /// juhtu, AGA kui keegi katsetab doc1/doc2 soovitust "vähenda
    /// sched_slice sysctl väärtust interaktiivsuse jaoks" (nt
    /// `kern.sched.ule.slice = 3`), võib `ts_slice >= td_slice()`
    /// (sched_ule_clock, rida 2015) minna kohe tõeseks juba esimesel
    /// clock-tikil (0 >= 0), mis tähendab lõimele preemption-märgistust
    /// PEAAEGU IGA statclock-tiki kohta — mitte kernelipaanika, aga
    /// tõsine kontekstivahetuse-thrashing. Väärt hoiatust enne, kui
    /// keegi seda sysctl-i käsitsi väga madalale keerab.
    #[test]
    fn tdq_slice_can_hit_zero_at_moderate_load() {
        let s = tdq_slice(/* sysload = */ 6, /* sched_slice = */ 3, /* slice_min = */ 1);
        assert_eq!(s, 0, "see NÄITAB, et baseline tdq_slice() võib anda 0 - see on hoiatus, mitte ootus");
    }

    #[test]
    fn thread_slice_never_below_min() {
        let mut rng = XorShift64::new(4);
        for _ in 0..CASES {
            let score = rng.range_u32(0, 100);
            let interact = rng.range_u32(1, 100);
            let sysload = rng.range_u32(0, 64);
            let sched_slice = rng.range_u32(1, 127);
            let slice_min = rng.range_u32(1, 127);
            let s = tdq_slice_thread(score, interact, sysload, sched_slice, slice_min);
            assert!(s >= slice_min, "kvant {s} < slice_min {slice_min}");
        }
    }

    // -------------------------------------------------------------
    // 2) Monotoonsus: rohkem und (fikseeritud runtime juures) EI TOHI
    //    kunagi tõsta skoori (halvendada interaktiivsust). See on
    //    otseselt kontrollitav "terve mõistuse" nõue mudeli kohta.
    // -------------------------------------------------------------
    #[test]
    fn more_sleep_never_worsens_score() {
        let mut rng = XorShift64::new(5);
        for _ in 0..CASES {
            let runtime = rng.range_u32(0, 1_000_000);
            let slptime = rng.range_u32(0, 1_000_000);
            let extra_sleep = rng.range_u32(0, 1_000_000);
            let interact = rng.range_u32(1, 100);
            let a = ThreadStats { runtime, slptime };
            let b = ThreadStats { runtime, slptime: slptime.saturating_add(extra_sleep) };
            let sa = sched_interact_score(a, interact);
            let sb = sched_interact_score(b, interact);
            assert!(
                sb <= sa,
                "rohkem und tõstis skoori: {a:?}->{sa} vs {b:?}->{sb}"
            );
        }
    }

    // -------------------------------------------------------------
    // 3) Doc2 tähelepanek "kalju, mitte gradient" — TESTIST TÄPSUSTATUD.
    //
    //    Minu esimene katse testida seda kui "1-tikilise sisendimuutuse
    //    peale toimuv järsk hüpe täpselt piiril" EI PIDANUD PAIKA: piiril
    //    (runtime≈slptime) on valem tegelikult ISE JÄRJEPIDEV (mõlemad
    //    pooled annavad ~50 piiri lähedal). Täpsem ja kontrollitav
    //    väide on hoopis PLATOO: kui `sched_interact <= 50` (vaikimisi
    //    30 on), siis IGA lõim, mille runtime>=slptime, saab TÄPSELT
    //    skoori 50 — sõltumata sellest, KUI PALJU runtime slptime'i
    //    ületab. 20ms töö vs 1ms uni annab sama skoori mis 20000ms töö
    //    vs 1ms uni. See on doc2 väite täpsem versioon: probleem pole
    //    hüpe piiril, vaid GRADIENDI TÄIELIK PUUDUMINE pärast piiri.
    // -------------------------------------------------------------
    #[test]
    fn score_plateaus_at_half_once_runtime_dominates() {
        let interact = SCHED_INTERACT_THRESH_DEFAULT; // 30, <= 50 => varajane tagastus aktiivne

        let barely_batch = ThreadStats { runtime: 20 << SCHED_TICK_SHIFT, slptime: 15 << SCHED_TICK_SHIFT };
        let very_batch = ThreadStats { runtime: 20_000 << SCHED_TICK_SHIFT, slptime: 1 << SCHED_TICK_SHIFT };
        let extremely_batch = ThreadStats { runtime: u32::MAX >> 2, slptime: 1 };

        let s1 = sched_interact_score(barely_batch, interact);
        let s2 = sched_interact_score(very_batch, interact);
        let s3 = sched_interact_score(extremely_batch, interact);

        assert_eq!(s1, SCHED_INTERACT_HALF);
        assert_eq!(s2, SCHED_INTERACT_HALF, "1000x rohkem CPU-d aga SAMA skoor kui napilt batch lõim");
        assert_eq!(s3, SCHED_INTERACT_HALF, "isegi äärmuslik CPU-söömine ei erine skooris napilt-batch'ist");

        // Piiri LÄHEDAL (mõlemal pool) on valem seevastu järjepidev —
        // seda EI TOHI segi ajada plato-nähtusega ülal.
        let just_below = ThreadStats { runtime: 20 << SCHED_TICK_SHIFT, slptime: (20 << SCHED_TICK_SHIFT) + 1 };
        let s_below = sched_interact_score(just_below, interact);
        assert!(
            s_below.abs_diff(SCHED_INTERACT_HALF) <= 1,
            "piiri vahetus läheduses peab valem olema järjepidev, sai {s_below}"
        );
    }

    // -------------------------------------------------------------
    // 4) Hüstereesi variant PEAB selle konkreetse kalju-stsenaariumi
    //    parandama: väike sisendimuutus ei tohi klassi muuta, kui
    //    hüsterees on lai. See on doc2 Variant B lubaduse test.
    // -------------------------------------------------------------
    #[test]
    fn hysteresis_avoids_flapping_near_threshold() {
        let prev = InteractClass::Interactive;
        // Skoor 32 (napilt üle 30) — baseline demote'iks kohe.
        let c1 = classify_hysteresis(32, prev, 25, 45);
        assert_eq!(c1, InteractClass::Interactive, "32 jääb hüstereesi vahemikku, ei tohi kohe demote'uda");

        // Alles skoor 46 demote'ib.
        let c2 = classify_hysteresis(46, prev, 25, 45);
        assert_eq!(c2, InteractClass::Batch);
    }

    // -------------------------------------------------------------
    // 5) Doc1 §6-7 väide "1-2 ms kvant" vs. tick-granulaarsuse
    //    põrand — minu enda kriitika sellest vestlusest, nüüd
    //    testina. See PEAB läbi kukkuma / tõestama, et 1-2ms pole
    //    saavutatav pelgalt jagamisega ilma statclock sagedust
    //    muutmata.
    // -------------------------------------------------------------
    #[test]
    fn doc1_1to2ms_claim_is_unrealistic_at_default_statclock() {
        let sched_slice = REALSTATHZ / 10; // sched_ule_initticks(), rida 1225
        let slice_min = sched_slice / SCHED_SLICE_MIN_DIVISOR;
        let very_interactive_score = 5;
        let s = tdq_slice_thread(very_interactive_score, SCHED_INTERACT_THRESH_DEFAULT,
                                   1, sched_slice, slice_min);
        let ms = ticks_to_ms(s, REALSTATHZ);
        // Üks statclock-tick @ 127 Hz on ligikaudu 7.9ms - seega isegi
        // "kõige interaktiivsem" tsoon ei saa alla selle põranda minna.
        let one_tick_ms = ticks_to_ms(1, REALSTATHZ);
        assert!(one_tick_ms > 7.0 && one_tick_ms < 8.0);
        assert!(ms >= one_tick_ms,
            "kvant {:.2}ms ei saa olla alla 1 tick'i ({:.2}ms) ilma clock'i muutmata", ms, one_tick_ms);
        assert!(ms > 2.0,
            "tulemus {:.2}ms tõestab, et doc1 lubadus '1-2ms' pole vaikeväärtustega saavutatav \
             ilma sched_ule_clock() väliselt käivitatava preemption-mehhanismita (doc1 §7/§9 'sub-tick')", ms);
    }

    // -------------------------------------------------------------
    // 6) fork-i pärimine (doc2 §3 / ATC'18 sysbench-stsenaarium):
    //    kui laps pärib vanema seisu otse, säilib klassifikatsioon.
    // -------------------------------------------------------------
    #[test]
    fn fork_inherits_classification_matches_atc18_scenario() {
        let interact = SCHED_INTERACT_THRESH_DEFAULT;
        // "bash" vanem: peaaegu ainult magab.
        let parent_before = ThreadStats { runtime: 1 << SCHED_TICK_SHIFT, slptime: 500 << SCHED_TICK_SHIFT };
        assert!(is_interactive(parent_before, interact));

        // Vanem loob palju lapsi JÄRJEST, ilma vahepeal magamata —
        // vanema enda runtime kasvab iga fork'i vahel (nagu ATC'18
        // sysbench master thread).
        let mut parent = parent_before;
        let mut child_classes = vec![];
        for _ in 0..20 {
            // Laps pärib PRAEGUSE vanema seisu otse (sched_ule_fork_thread rida 1883-1884).
            child_classes.push(is_interactive(parent, interact));
            // Vanem töötab natuke rohkem lapse loomise vahel (init töö).
            parent.runtime += 50 << SCHED_TICK_SHIFT;
        }
        // Esimesed lapsed peaksid olema interaktiivsed, hilisemad mitte —
        // täpselt ATC'18 joonis 4 kirjeldatud muster.
        assert!(child_classes[0], "esimene laps peaks pärima interaktiivse staatuse");
        assert!(!child_classes[child_classes.len() - 1],
            "viimane laps peaks pärima batch staatuse, kuna vanem lakkas olemast interaktiivne");
    }
}
