//! sched-bench — std-only kasutajaruumi mõõteriist ajastaja
//! "tajutava responsiivsuse" ja "õigluse" jaoks.
//!
//! v2 LISANDUS: wakeup-delay vs dispatch-delay lahutamine.
//!
//! Senine "ärkamislatents" (`actual - target` sleep ülejääk) segab kokku
//! kaks erinevat asja:
//!   (a) taimeri/hardclock/hüperviisori fire-latentsi ("wakeup delay") ja
//!   (b) aja, mis kulub pärast jooksuvalmis-muutumist runqueue's oma
//!       korra ootamiseks ("dispatch delay").
//!
//! See versioon lahutab need LIGIKAUDSELT:
//!   - `--reference N` lõime jooksevad kogu programmi kestel (üle kõigi
//!     trial'ide, mitte ühe trial'i kaupa), sama perioodiga mis
//!     interactive lõimed, aga mõeldud DEDIKEERITUD, konkurentsivabale
//!     tuumale pinnitult. Nende ülejääk ≈ puhas wakeup-delay, kuna
//!     midagi ei konkureeri nendega CPU pärast.
//!   - `--reference-cpu "c1,c2,..."` — kui antud, üritab tööriist ISE
//!     iga referentslõime vastavale host-tuumale pinnida, kutsudes välja
//!     PÄRIS `cpuset(1)` binaari (`cpuset -l <cpu> -t <tid>`). See
//!     väldib teadlikult FreeBSD `cpuset_t` binaarpaigutuse käsitsi
//!     FFI-sse kodeerimist (riskantne, kontrollimatu ilma reaalse
//!     FreeBSD masinata testimata) — kasutame selle asemel juba
//!     olemasolevat, läbi kogu selle projekti usaldatud tööriista.
//!     Kui lippu ei anta, trükitakse iga referentslõime TID (FreeBSD:
//!     `pthread_getthreadid_np()`) ja pinni need ise käsitsi.
//!   - Iga trial'i jaoks võrreldakse SAMAL ajaaknal mõõdetud contended
//!     (interactive) ja reference protsentiile; vahe on TULETATUD
//!     ("estimated") dispatch-delay hinnang, mitte otsene per-sündmuse
//!     mõõtmine. See on statistiline lähend, mitte kerneli trace.
//!
//! Lisaks: latentsi lävendite histogramm (`--hist-us`), mis aitab
//! eristada "pikk aga pidev saba" vs "harvad katastroofilised
//! outlier'id" ilma käsitsi trial'e läbi lugemata.
//!
//! MIDA SEE EI TEE: ei puuduta kernelit, ei vaja privileege iseenesest
//! (välja arvatud see, mida `cpuset -t` küsib — tavaliselt sama
//! kasutaja enda lõime pinnimine ei nõua roote); ei väida absoluutset
//! latentsust, ainult suhtelist A/B võrdlust.

use std::env;
use std::fs::OpenOptions;
use std::hint::black_box;
use std::io::Write;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

// ---------------------------------------------------------------------
// FreeBSD-spetsiifiline TID hankimine. Ainult skalaarne tagastusväärtus
// (int) — ilma pointer/struct-paigutuse eeldusteta, seega turvaline FFI
// isegi ilma reaalse FreeBSD masinata testituna. `cpuset_t` binaar-
// paigutuse käsitsi kodeerimist SEE fail teadlikult VÄLDIB.
// ---------------------------------------------------------------------
#[cfg(target_os = "freebsd")]
extern "C" {
    fn pthread_getthreadid_np() -> i32;
}

#[cfg(target_os = "freebsd")]
fn current_tid() -> Option<i32> {
    // Safety: võtab null argumenti, tagastab helistava lõime numbrilise
    // ID (lwpid_t), täpselt nagu `cpuset -t` ootab. Ei loe ega kirjuta
    // mälu läbi pointeri.
    Some(unsafe { pthread_getthreadid_np() })
}
#[cfg(not(target_os = "freebsd"))]
fn current_tid() -> Option<i32> {
    None
}

/// Pinni antud TID antud host-CPU-le, kutsudes välja PÄRIS `cpuset(1)`
/// binaari alamprotsessina. Vt mooduli algusdok — see on tahtlik valik
/// hand-rolled FFI struct'ide asemel.
fn try_pin_tid(cpu: i32, tid: i32) -> Result<(), String> {
    match Command::new("cpuset")
        .args(["-l", &cpu.to_string(), "-t", &tid.to_string()])
        .status()
    {
        Ok(status) if status.success() => Ok(()),
        Ok(status) => Err(format!("cpuset väljus staatusega {status}")),
        Err(e) => Err(format!("cpuset käivitamine ebaõnnestus: {e} (kas see on PATH-il?)")),
    }
}

struct Config {
    label: String,
    batch: usize,
    interactive: usize,
    reference: usize,
    reference_cpus: Vec<i32>,
    pin_process: Option<String>,
    duration: Duration,
    period: Duration,
    warmup: Duration,
    trials: u32,
    trial_gap: Duration,
    hist_thresholds_us: Vec<f64>,
    out_csv: Option<String>,
}

fn parse_args() -> Config {
    let mut label = "run".to_string();
    let mut batch = 4usize;
    let mut interactive = 4usize;
    let mut reference = 0usize;
    let mut reference_cpus: Vec<i32> = Vec::new();
    let mut pin_process: Option<String> = None;
    let mut duration_secs = 15u64;
    let mut period_ms = 10u64;
    let mut warmup_secs = 2u64;
    let mut trials = 1u32;
    let mut trial_gap_secs = 2u64;
    let mut hist_thresholds_us = vec![10.0, 25.0, 50.0, 100.0, 250.0, 1000.0, 5000.0, 10000.0, 25000.0];
    let mut out_csv: Option<String> = None;

    let args: Vec<String> = env::args().collect();
    let mut i = 1;
    while i < args.len() {
        let (key, inline_val) = match args[i].split_once('=') {
            Some((k, v)) => (k.to_string(), Some(v.to_string())),
            None => (args[i].clone(), None),
        };
        let mut next = || -> String {
            if let Some(v) = &inline_val {
                v.clone()
            } else {
                i += 1;
                args.get(i).cloned().unwrap_or_default()
            }
        };
        match key.as_str() {
            "--label" => label = next(),
            "--batch" => batch = next().parse().unwrap_or(batch),
            "--interactive" => interactive = next().parse().unwrap_or(interactive),
            "--reference" => reference = next().parse().unwrap_or(0),
            "--reference-cpu" => {
                reference_cpus = next().split(',').filter_map(|s| s.trim().parse().ok()).collect()
            }
            "--pin-process" => pin_process = Some(next()),
            "--duration-secs" => duration_secs = next().parse().unwrap_or(duration_secs),
            "--period-ms" => period_ms = next().parse().unwrap_or(period_ms),
            "--warmup-secs" => warmup_secs = next().parse().unwrap_or(warmup_secs),
            "--trials" => trials = next().parse().unwrap_or(trials).max(1),
            "--trial-gap-secs" => trial_gap_secs = next().parse().unwrap_or(trial_gap_secs),
            "--hist-us" => {
                if let Some(v) = {
                    let s = next();
                    let parsed: Vec<f64> = s.split(',').filter_map(|x| x.trim().parse().ok()).collect();
                    if parsed.is_empty() { None } else { Some(parsed) }
                } {
                    hist_thresholds_us = v;
                }
            }
            "--out-csv" => out_csv = Some(next()),
            "--help" | "-h" => {
                print_help();
                std::process::exit(0);
            }
            other => {
                eprintln!("Tundmatu argument: {other} (vaata --help)");
                std::process::exit(2);
            }
        }
        i += 1;
    }

    Config {
        label,
        batch,
        interactive,
        reference,
        reference_cpus,
        pin_process,
        duration: Duration::from_secs(duration_secs),
        period: Duration::from_millis(period_ms),
        warmup: Duration::from_secs(warmup_secs),
        trials,
        trial_gap: Duration::from_secs(trial_gap_secs),
        hist_thresholds_us,
        out_csv,
    }
}

fn print_help() {
    println!(
        "sched-bench --label NAME --batch N --interactive M \\\n  --duration-secs D --period-ms P --warmup-secs W \\\n  [--trials T] [--trial-gap-secs G] \\\n  [--reference R] [--reference-cpu \"c1,c2,...\"] \\\n  [--hist-us \"10,25,50,100,250,1000,5000,10000,25000\"] \\\n  [--out-csv path.csv]\n\n\
         --batch N          CPU-mahukate (batch) lõimede arv (vaikimisi 4)\n\
         --interactive M    Perioodiliselt ärkavate lõimede arv (vaikimisi 4)\n\
         --reference R      Dedikeeritud, kogu jooksu vältel elavate\n\
                             'puhta wakeup-delay' lõimede arv (vaikimisi 0 = väljas).\n\
                             Neid tuleks pinnida MUUST koormusest eraldi tuumale.\n\
         --reference-cpu    Komaeraldatud host-CPU ID'd (üks referentslõime kohta),\n\
                             mille tööriist ISE cpuset(1) kaudu pinnib.\n\
                             Kui puudub, trükitakse TID'id käsitsi pinnimiseks.\n\
         --pin-process      Komaeraldatud CPU-loend, millele PIIRATAKSE kogu\n\
                             protsess (batch+interactive) - EI SISALDA reference\n\
                             CPU-sid ega nende SMT-õdesid. Ilma selleta ei ole\n\
                             referents tegelikult isoleeritud (miski muu võib\n\
                             sinna sattuda). Rakendub PÄRAST referentsi pinnimist.\n\
         --duration-secs    Mõõtmise kestus trial kohta, k.a. soojendus (vaikimisi 15)\n\
         --period-ms        Ärkamisperiood ms, nii interactive kui reference (vaikimisi 10)\n\
         --warmup-secs      Algusest väljajäetav soojendusaeg (vaikimisi 2)\n\
         --trials T         Mitu korda sama konfiguratsiooni korrata (vaikimisi 1)\n\
         --trial-gap-secs   Paus trial'ide vahel sekundites (vaikimisi 2)\n\
         --hist-us          Latentsi lävendid mikrosekundites histogrammi jaoks\n\
         --out-csv          Kui antud, lisatakse (append) iga trial'i kokkuvõtte rida\n"
    );
}

struct TimedSample {
    t: f64,
    us: f64,
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return f64::NAN;
    }
    let idx = ((sorted.len() as f64 - 1.0) * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

fn mean(v: &[f64]) -> f64 {
    if v.is_empty() { return f64::NAN; }
    v.iter().sum::<f64>() / v.len() as f64
}

fn stdev(v: &[f64], m: f64) -> f64 {
    if v.len() < 2 { return 0.0; }
    let var = v.iter().map(|x| (x - m).powi(2)).sum::<f64>() / (v.len() as f64 - 1.0);
    var.sqrt()
}

fn tail_count(n: usize, p: f64) -> f64 {
    n as f64 * (1.0 - p)
}

/// Iga läve kohta: mitu näidist ületab seda (sorteeritud sisend).
fn hist_counts(sorted: &[f64], thresholds: &[f64]) -> Vec<(f64, usize)> {
    thresholds
        .iter()
        .map(|&t| {
            let idx = sorted.partition_point(|&x| x <= t);
            (t, sorted.len() - idx)
        })
        .collect()
}

fn fmt_hist(sorted: &[f64], thresholds: &[f64]) -> String {
    let n = sorted.len().max(1);
    hist_counts(sorted, thresholds)
        .iter()
        .map(|(t, c)| format!(">{:.0}us:{} ({:.2}%)", t, c, *c as f64 * 100.0 / n as f64))
        .collect::<Vec<_>>()
        .join("  ")
}

struct RunResult {
    ncpu: usize,
    p50: f64, p90: f64, p99: f64, p999: f64, max: f64,
    lat_n: usize,
    lat_sorted: Vec<f64>,
    b_mean: f64, b_stdev: f64, b_cv: f64, b_min: f64, b_max: f64,
}

fn run_once(cfg: &Config, ncpu: usize) -> RunResult {
    let stop = Arc::new(AtomicBool::new(false));
    let start = Instant::now();
    let warmup_until = start + cfg.warmup;

    let batch_counters: Vec<Arc<AtomicU64>> =
        (0..cfg.batch).map(|_| Arc::new(AtomicU64::new(0))).collect();
    let mut handles = Vec::new();
    for c in &batch_counters {
        let c = Arc::clone(c);
        let stop = Arc::clone(&stop);
        handles.push(thread::spawn(move || {
            let mut acc: u64 = 0;
            while !stop.load(Ordering::Relaxed) {
                for _ in 0..10_000 {
                    acc = black_box(acc.wrapping_add(1).wrapping_mul(2654435761));
                }
                c.fetch_add(1, Ordering::Relaxed);
            }
            black_box(acc);
        }));
    }

    let samples: Arc<Mutex<Vec<f64>>> = Arc::new(Mutex::new(Vec::new()));
    for _tid in 0..cfg.interactive {
        let stop = Arc::clone(&stop);
        let samples = Arc::clone(&samples);
        let period = cfg.period;
        handles.push(thread::spawn(move || {
            let mut target = Instant::now() + period;
            while !stop.load(Ordering::Relaxed) {
                let now = Instant::now();
                if target > now {
                    thread::sleep(target - now);
                }
                let actual = Instant::now();
                let overshoot = actual.saturating_duration_since(target).as_secs_f64() * 1e6;
                if actual >= warmup_until {
                    samples.lock().unwrap().push(overshoot);
                }
                let mut x: u64 = 1;
                for _ in 0..500 {
                    x = black_box(x.wrapping_mul(1103515245).wrapping_add(12345));
                }
                black_box(x);
                target += period;
            }
        }));
    }

    thread::sleep(cfg.duration);
    stop.store(true, Ordering::Relaxed);
    for h in handles {
        let _ = h.join();
    }

    let mut lat: Vec<f64> = samples.lock().unwrap().clone();
    lat.sort_by(|a, b| a.partial_cmp(b).unwrap());

    let iters: Vec<f64> = batch_counters.iter().map(|c| c.load(Ordering::Relaxed) as f64).collect();
    let b_mean = mean(&iters);
    let b_stdev = stdev(&iters, b_mean);

    RunResult {
        ncpu,
        p50: percentile(&lat, 0.50), p90: percentile(&lat, 0.90),
        p99: percentile(&lat, 0.99), p999: percentile(&lat, 0.999),
        max: lat.last().copied().unwrap_or(f64::NAN),
        lat_n: lat.len(),
        lat_sorted: lat,
        b_mean, b_stdev,
        b_cv: if b_mean > 0.0 { b_stdev / b_mean } else { f64::NAN },
        b_min: iters.iter().cloned().fold(f64::INFINITY, f64::min),
        b_max: iters.iter().cloned().fold(f64::NEG_INFINITY, f64::max),
    }
}

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    percentile(&v, 0.5)
}

fn spread(v: &[f64]) -> (f64, f64, f64) {
    let lo = v.iter().cloned().fold(f64::INFINITY, f64::min);
    let hi = v.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
    (median(v.to_vec()), lo, hi)
}

/// Spawnib `cfg.reference` pika-elueaga lõime, mis jooksevad ÜLE kõigi
/// trial'ide (mitte ühe kaupa nagu batch/interactive). Igaüks üritab
/// end pinnida vastavale `cfg.reference_cpus[i]`-le (kui antud) enne
/// mõõtmise algust. Tagastab (handles, stop_flag, samples).
fn spawn_reference(
    cfg: &Config,
    global_start: Instant,
) -> (Vec<thread::JoinHandle<()>>, Arc<AtomicBool>, Arc<Mutex<Vec<TimedSample>>>) {
    let ref_stop = Arc::new(AtomicBool::new(false));
    let ref_go = Arc::new(AtomicBool::new(false));
    let ref_samples: Arc<Mutex<Vec<TimedSample>>> = Arc::new(Mutex::new(Vec::new()));
    let tids: Arc<Mutex<Vec<i32>>> = Arc::new(Mutex::new(vec![-1; cfg.reference]));

    let mut handles = Vec::new();
    for i in 0..cfg.reference {
        let ref_stop = Arc::clone(&ref_stop);
        let ref_go = Arc::clone(&ref_go);
        let ref_samples = Arc::clone(&ref_samples);
        let tids = Arc::clone(&tids);
        let period = cfg.period;
        handles.push(thread::spawn(move || {
            if let Some(tid) = current_tid() {
                tids.lock().unwrap()[i] = tid;
            }
            // Oota, kuni peavoog on jõudnud (võimalusel) cpuset -t
            // rakendada. Piiratud ooteaeg - ei blokeeri lõputult, kui
            // midagi valesti läheb.
            let wait_start = Instant::now();
            while !ref_go.load(Ordering::Relaxed) && wait_start.elapsed() < Duration::from_secs(3) {
                thread::sleep(Duration::from_millis(10));
            }

            let mut target = Instant::now() + period;
            while !ref_stop.load(Ordering::Relaxed) {
                let now = Instant::now();
                if target > now {
                    thread::sleep(target - now);
                }
                let actual = Instant::now();
                let overshoot = actual.saturating_duration_since(target).as_secs_f64() * 1e6;
                ref_samples.lock().unwrap().push(TimedSample {
                    t: actual.saturating_duration_since(global_start).as_secs_f64(),
                    us: overshoot,
                });
                target += period;
            }
        }));
    }

    if cfg.reference > 0 {
        // Oota lühidalt, kuni kõik lõimed on oma TID kirjutanud.
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let done = tids.lock().unwrap().iter().all(|&t| t != -1);
            if done || Instant::now() > deadline {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        let tids_snapshot = tids.lock().unwrap().clone();
        for (i, &tid) in tids_snapshot.iter().enumerate() {
            if tid == -1 {
                println!("reference[{i}]: TID tuvastamine ebaõnnestus (mitte-FreeBSD platvorm?)");
                continue;
            }
            match cfg.reference_cpus.get(i) {
                Some(&cpu) => match try_pin_tid(cpu, tid) {
                    Ok(()) => println!("reference[{i}]: TID={tid} pinnitud CPU {cpu}-le"),
                    Err(e) => println!("reference[{i}]: TID={tid} PINNIMINE EBAÕNNESTUS ({e}) - tulemus ei pruugi olla isoleeritud"),
                },
                None => println!("reference[{i}]: TID={tid} - pinni käsitsi: cpuset -l <cpu> -t {tid}"),
            }
        }
        ref_go.store(true, Ordering::Relaxed);
        thread::sleep(Duration::from_millis(500)); // lase pinnimisel settida
    }

    (handles, ref_stop, ref_samples)
}

fn main() {
    let cfg = parse_args();
    let ncpu = thread::available_parallelism().map(|n| n.get()).unwrap_or(0);
    println!(
        "sched-bench: label={} batch={} interactive={} reference={} duration={:?} period={:?} warmup={:?} trials={} ncpu={}",
        cfg.label, cfg.batch, cfg.interactive, cfg.reference, cfg.duration, cfg.period, cfg.warmup, cfg.trials, ncpu
    );
    if ncpu > 0 && cfg.batch + cfg.interactive <= ncpu {
        println!(
            "HOIATUS: batch+interactive ({}) <= tuvastatud tuumade arv ({}). Kaaluge --batch väärtust vähemalt tuumade arvuni.",
            cfg.batch + cfg.interactive, ncpu
        );
    }
    if cfg.reference > 0 && cfg.reference_cpus.is_empty() {
        println!(
            "HOIATUS: --reference {} antud ilma --reference-cpu'ta - referentslõimed EI OLE automaatselt pinnitud. \
             Pinni need käsitsi allpool trükitud TID'idele, muidu pole wakeup/dispatch lahutus usaldusväärne.",
            cfg.reference
        );
    }

    let global_start = Instant::now();
    let (ref_handles, ref_stop, ref_samples) = spawn_reference(&cfg, global_start);

    // --pin-process rakendub PÄRAST referentsi pinnimist (spawn_reference
    // lõpus juba pinnitud oma TID-idele) ja ENNE batch/interactive
    // lõimede tekitamist (need alles trial-tsüklis) - nii pärivad
    // batch/interactive selle piirangu vaikimisi, aga referentsi juba
    // tehtud thread-taseme override jääb puutumata.
    if let Some(list) = &cfg.pin_process {
        if cfg.reference > 0 && cfg.reference_cpus.iter().any(|c| list.split(',').any(|x| x.trim() == c.to_string())) {
            println!("HOIATUS: --pin-process list sisaldab CPU-d, mis kattub --reference-cpu'ga - isolatsioon ei kehti.");
        }
        let pid = std::process::id();
        match Command::new("cpuset").args(["-l", list, "-p", &pid.to_string()]).status() {
            Ok(s) if s.success() => println!("protsess (PID {pid}) piiratud CPU-dele: {list} (batch+interactive pärivad selle)"),
            Ok(s) => println!("HOIATUS: --pin-process ebaõnnestus (staatus {s}) - batch/interactive võivad reference tuuma sattuda"),
            Err(e) => println!("HOIATUS: cpuset käivitamine ebaõnnestus: {e} - batch/interactive võivad reference tuuma sattuda"),
        }
        // Kontrolli tulemust tegelikkuses, ära usalda ainult exit code'i.
        if current_tid().is_some() {
            let _ = Command::new("cpuset").args(["-g", "-p", &pid.to_string()]).status();
        }
    }

    let mut results: Vec<(RunResult, f64, f64, f64, f64, usize)> = Vec::new(); // (result, ref_p50, ref_p99, ref_p999, ref_max, ref_n)

    for t in 1..=cfg.trials {
        if cfg.trials > 1 {
            println!("\n=== Trial {t}/{} ===", cfg.trials);
        }
        let trial_start = global_start.elapsed().as_secs_f64();
        let r = run_once(&cfg, ncpu);
        let trial_end = global_start.elapsed().as_secs_f64();

        // Filtreeri referentsi näidised SAMA ajaakna kohta, sh sama
        // warmup-nihe, mida contended lõimed juba oma sees rakendavad
        // (muidu võrdleksime kergelt nihkes aknaid).
        let warmup_s = cfg.warmup.as_secs_f64();
        let mut ref_slice: Vec<f64> = ref_samples
            .lock()
            .unwrap()
            .iter()
            .filter(|s| s.t >= trial_start + warmup_s && s.t <= trial_end)
            .map(|s| s.us)
            .collect();
        ref_slice.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let (ref_p50, ref_p99, ref_p999, ref_max, ref_n) = if !ref_slice.is_empty() {
            (percentile(&ref_slice, 0.50), percentile(&ref_slice, 0.99),
             percentile(&ref_slice, 0.999), *ref_slice.last().unwrap(), ref_slice.len())
        } else {
            (f64::NAN, f64::NAN, f64::NAN, f64::NAN, 0)
        };

        if r.lat_n > 0 {
            let tp999 = tail_count(r.lat_n, 0.999);
            if tp999 < 20.0 {
                println!("HOIATUS: p99.9 põhineb ainult ~{tp999:.0} näidisel (n={}) - ebastabiilne.", r.lat_n);
            }
        }

        println!("--- Interaktiivne (contended) latents, µs, n={} ---", r.lat_n);
        println!("p50={:.1}  p90={:.1}  p99={:.1}  p99.9={:.1}  max={:.1}", r.p50, r.p90, r.p99, r.p999, r.max);
        println!("hist: {}", fmt_hist(&r.lat_sorted, &cfg.hist_thresholds_us));

        if cfg.reference > 0 {
            if ref_n > 0 {
                println!("--- Referents (isoleeritud) latents, µs, n={} ---", ref_n);
                println!("p50={:.1}  p99={:.1}  p99.9={:.1}  max={:.1}", ref_p50, ref_p99, ref_p999, ref_max);
                println!("hist: {}", fmt_hist(&ref_slice, &cfg.hist_thresholds_us));
                println!(
                    "--- TULETATUD dispatch-delay hinnang (contended - referents, µs) ---\n\
                     p50={:.1}  p99={:.1}  p99.9={:.1}  \
                     (lähend: sama ajaakna protsentiilide vahe, mitte per-sündmuse mõõtmine; negatiivne = referents oli sel trial'il müralisem kui tavaliselt)",
                    r.p50 - ref_p50, r.p99 - ref_p99, r.p999 - ref_p999
                );
            } else {
                println!("(referentsi näidiseid selle trial'i aknas ei kogunenud - liiga lühike duration või pinnimine ebaõnnestus)");
            }
        }

        println!("--- Batch õiglus (iteratsioone lõime kohta, n={}) ---", cfg.batch);
        println!("mean={:.0}  stdev={:.0}  CV={:.3}  min={:.0}  max={:.0}", r.b_mean, r.b_stdev, r.b_cv, r.b_min, r.b_max);

        let csv_summary = format!(
            "{label},{trial},{ncpu},{batch},{interactive},{reference},{dur},{period},{warmup},\
             {p50:.1},{p90:.1},{p99:.1},{p999:.1},{max:.1},{n},\
             {refp50:.1},{refp99:.1},{refp999:.1},{refmax:.1},{refn},\
             {dp50:.1},{dp99:.1},{dp999:.1},\
             {b_mean:.1},{b_stdev:.1},{b_cv:.4},{b_min:.0},{b_max:.0}",
            label = cfg.label, trial = t, ncpu = r.ncpu,
            batch = cfg.batch, interactive = cfg.interactive, reference = cfg.reference,
            dur = cfg.duration.as_secs(), period = cfg.period.as_millis(), warmup = cfg.warmup.as_secs(),
            p50 = r.p50, p90 = r.p90, p99 = r.p99, p999 = r.p999, max = r.max, n = r.lat_n,
            refp50 = ref_p50, refp99 = ref_p99, refp999 = ref_p999, refmax = ref_max, refn = ref_n,
            dp50 = r.p50 - ref_p50, dp99 = r.p99 - ref_p99, dp999 = r.p999 - ref_p999,
            b_mean = r.b_mean, b_stdev = r.b_stdev, b_cv = r.b_cv, b_min = r.b_min, b_max = r.b_max,
        );
        println!("CSV: {csv_summary}");

        if let Some(path) = &cfg.out_csv {
            let is_new = !std::path::Path::new(path).exists();
            let mut f = OpenOptions::new().create(true).append(true).open(path)
                .expect("ei suutnud avada --out-csv faili");
            if is_new {
                writeln!(f,
                    "label,trial,ncpu,batch,interactive,reference,duration_s,period_ms,warmup_s,\
                     lat_p50_us,lat_p90_us,lat_p99_us,lat_p999_us,lat_max_us,lat_n,\
                     ref_p50_us,ref_p99_us,ref_p999_us,ref_max_us,ref_n,\
                     disp_p50_us,disp_p99_us,disp_p999_us,\
                     batch_iter_mean,batch_iter_stdev,batch_iter_cv,batch_iter_min,batch_iter_max"
                ).unwrap();
            }
            writeln!(f, "{csv_summary}").unwrap();
        }

        results.push((r, ref_p50, ref_p99, ref_p999, ref_max, ref_n));
        if t < cfg.trials {
            thread::sleep(cfg.trial_gap);
        }
    }

    ref_stop.store(true, Ordering::Relaxed);
    for h in ref_handles {
        let _ = h.join();
    }

    if let Some(path) = &cfg.out_csv {
        println!("\n(kõik trial'id lisatud faili {path})");
    }

    if cfg.trials > 1 {
        let p50s: Vec<f64> = results.iter().map(|(r,..)| r.p50).collect();
        let p99s: Vec<f64> = results.iter().map(|(r,..)| r.p99).collect();
        let p999s: Vec<f64> = results.iter().map(|(r,..)| r.p999).collect();
        let maxs: Vec<f64> = results.iter().map(|(r,..)| r.max).collect();
        let cvs: Vec<f64> = results.iter().map(|(r,..)| r.b_cv).collect();

        let (p50_med, p50_lo, p50_hi) = spread(&p50s);
        let (p99_med, p99_lo, p99_hi) = spread(&p99s);
        let (p999_med, p999_lo, p999_hi) = spread(&p999s);
        let (max_med, max_lo, max_hi) = spread(&maxs);
        let (cv_med, cv_lo, cv_hi) = spread(&cvs);

        println!("\n=== MüraPõrand üle {} trial'i (SAMA konfiguratsioon, muutmata) ===", cfg.trials);
        println!("p50   mediaan={p50_med:.1}  vahemik=[{p50_lo:.1}, {p50_hi:.1}]");
        println!("p99   mediaan={p99_med:.1}  vahemik=[{p99_lo:.1}, {p99_hi:.1}]");
        println!("p99.9 mediaan={p999_med:.1}  vahemik=[{p999_lo:.1}, {p999_hi:.1}]");
        println!("max   mediaan={max_med:.1}  vahemik=[{max_lo:.1}, {max_hi:.1}]");
        println!("batch_CV mediaan={cv_med:.4}  vahemik=[{cv_lo:.4}, {cv_hi:.4}]");

        if cfg.reference > 0 {
            let dp50s: Vec<f64> = results.iter().map(|(r,rp50,..)| r.p50 - rp50).filter(|x| x.is_finite()).collect();
            let dp99s: Vec<f64> = results.iter().map(|(r,_,rp99,..)| r.p99 - rp99).filter(|x| x.is_finite()).collect();
            let dp999s: Vec<f64> = results.iter().map(|(r,_,_,rp999,_,_)| r.p999 - rp999).filter(|x| x.is_finite()).collect();
            if !dp50s.is_empty() {
                let (d50m,d50lo,d50hi) = spread(&dp50s);
                let (d99m,d99lo,d99hi) = spread(&dp99s);
                let (d999m,d999lo,d999hi) = spread(&dp999s);
                println!("\n--- Tuletatud dispatch-delay mediaan+vahemik üle trial'ide (µs) ---");
                println!("p50   mediaan={d50m:.1}  vahemik=[{d50lo:.1}, {d50hi:.1}]");
                println!("p99   mediaan={d99m:.1}  vahemik=[{d99lo:.1}, {d99hi:.1}]");
                println!("p99.9 mediaan={d999m:.1}  vahemik=[{d999lo:.1}, {d999hi:.1}]");
            }
        }

        println!(
            "\nSee vahemik ON su müraPõrand. Kui tulevase sysctl/patchi muudatuse mõju \
             jääb sellesse vahemikku, ei saa sa selle kohta midagi kindlat väita."
        );
    }
}
