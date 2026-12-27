//! Töölisprotsessid. Orkestraator käivitab sama binaari uuesti `--role X`
//! lipuga; iga töölis jookseb absoluutse (seinakella) akna jooksul ja
//! trükib stdout'i ÜHE rea `RESULT ...`.
//!
//! Rollid (iga roll on päris, eraldi OS-protsess):
//!   ui     60 Hz "kaadri" protsess: perioodiline ärkamine, 0.15–0.6 ms töö,
//!          5% kaadritest 2 ms. Mõõdab kaadri hilistumist (response).
//!   kbd    harv sündmus (Poissoni saabumised, keskmine 25 ms), ~30–120 µs
//!          töö. Järjekorrasemantika: hilinenud sündmus ootab.
//!   pipe   ping-pong paar (see protsess + `echo` laps) torude kaudu;
//!          mõõdab ahela (2 ärkamist + 2 dispatch'i) täisringi aega.
//!   phase  vaheldub: 400 ms CPU-töö (nagu batch) ↔ 600 ms interaktiivne
//!          (8 ms periood). Katsetab klassifitseerimise ja boonuse
//!          lagunemise dünaamikat.
//!   hog    puhas CPU-koorem (läbilaskevõime + õigluse mõõt).
//!   make   "kompilaatori" moodi: 8–24 ms CPU, siis 1–6 ms uni (~80%
//!          tööaeg). Just see on wakeup-bonuse kuritarvitamise kandidaat:
//!          uni on piisavalt pikk, et boonust teenida.
//!
//! Töö ühik = 100 µs CPU-d (kalibreeritud koormamata kiiruse järgi).

use crate::util::*;
use std::env;
use std::io::{self, Read, Write};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

pub struct WArgs {
    pub role: String,
    pub id: usize,
    pub start_ms: u64,
    pub warmup_ms: u64,
    pub measure_ms: u64,
    pub seed: u64,
    pub work_us: f64,
    pub ips: f64,
}

struct Win {
    t0: Instant,
    from: Instant,
    end: Instant,
}

fn make_win(a: &WArgs) -> Win {
    let base = Instant::now();
    let base_ms = unix_ms();
    let at = |ms: u64| base + Duration::from_millis(ms.saturating_sub(base_ms));
    Win {
        t0: at(a.start_ms),
        from: at(a.start_ms + a.warmup_ms),
        end: at(a.start_ms + a.warmup_ms + a.measure_ms),
    }
}

fn emit(role: &str, id: usize, ops: u64, wake: &Hist, resp: &Hist) {
    println!(
        "RESULT role={} id={} ops={} wake={} resp={}",
        role,
        id,
        ops,
        wake.encode(),
        resp.encode()
    );
    let _ = io::stdout().flush();
}

pub fn run(a: &WArgs) {
    let ips = if a.ips > 0.0 { a.ips } else { calibrate_ips() };
    let w = make_win(a);
    match a.role.as_str() {
        "ui" => role_ui(a, &w, ips),
        "kbd" => role_kbd(a, &w, ips),
        "pipe" => role_pipe(a, &w, ips),
        "phase" => role_phase(a, &w, ips),
        "hog" => role_hog(a, &w, ips),
        "make" => role_make(a, &w, ips),
        "echo" => role_echo(a, ips),
        other => {
            eprintln!("tundmatu roll: {other}");
            std::process::exit(2);
        }
    }
}

fn role_ui(a: &WArgs, w: &Win, ips: f64) {
    let mut rng = Rng::new(a.seed);
    let period = Duration::from_micros(16_667);
    let (mut wake, mut resp) = (Hist::new(), Hist::new());
    sleep_until(w.t0);
    let mut target = w.t0 + Duration::from_micros(rng.range(1.0, 16_667.0) as u64);
    while target < w.end {
        sleep_until(target);
        let woke = Instant::now();
        let burst_us = if rng.f64() < 0.05 { 2000.0 } else { rng.range(150.0, 600.0) };
        spin_us(burst_us, ips);
        let done = Instant::now();
        if woke >= w.from && woke < w.end {
            wake.add(dur_ns(woke, target));
            resp.add(dur_ns(done, target).saturating_sub((burst_us * 1000.0) as u64));
        }
        target += period;
        let now = Instant::now();
        while target <= now {
            target += period; // maha jäänud kaadrid visatakse ära (nagu päris UI)
        }
    }
    emit("ui", a.id, 0, &wake, &resp);
}

fn role_kbd(a: &WArgs, w: &Win, ips: f64) {
    let mut rng = Rng::new(a.seed);
    let (mut wake, mut resp) = (Hist::new(), Hist::new());
    sleep_until(w.t0);
    let mut arrival = w.t0 + micros(rng.range(0.0, 25_000.0));
    loop {
        let gap_ms = rng.exp(25.0).clamp(1.0, 300.0);
        arrival += micros(gap_ms * 1000.0);
        if arrival >= w.end {
            break;
        }
        sleep_until(arrival);
        let woke = Instant::now();
        let burst_us = if rng.f64() < 0.02 { 2000.0 } else { rng.range(30.0, 120.0) };
        spin_us(burst_us, ips);
        let done = Instant::now();
        if woke >= w.from && woke < w.end {
            wake.add(dur_ns(woke, arrival));
            resp.add(dur_ns(done, arrival).saturating_sub((burst_us * 1000.0) as u64));
        }
    }
    emit("kbd", a.id, 0, &wake, &resp);
}

fn role_pipe(a: &WArgs, w: &Win, ips: f64) {
    let mut rng = Rng::new(a.seed);
    let (mut wake, mut resp) = (Hist::new(), Hist::new());
    let exe = match env::current_exe() {
        Ok(e) => e,
        Err(_) => return,
    };
    let child = Command::new(exe)
        .args(["--role", "echo", "--work-us", "20", "--ips", &ips.to_string()])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn();
    let mut child = match child {
        Ok(c) => c,
        Err(_) => return,
    };
    let mut cin = child.stdin.take().unwrap();
    let mut cout = child.stdout.take().unwrap();
    let mut buf = [0u8; 1];
    sleep_until(w.t0);
    let mut arrival = w.t0 + micros(rng.range(0.0, 3_000.0));
    loop {
        let gap_ms = rng.exp(3.0).clamp(0.5, 15.0);
        arrival += micros(gap_ms * 1000.0);
        if arrival >= w.end {
            break;
        }
        sleep_until(arrival);
        let woke = Instant::now();
        if cin.write_all(&[0x41]).is_err() || cin.flush().is_err() {
            break;
        }
        if cout.read_exact(&mut buf).is_err() {
            break;
        }
        let done = Instant::now();
        if woke >= w.from && woke < w.end {
            wake.add(dur_ns(woke, arrival));
            resp.add(dur_ns(done, arrival));
        }
    }
    drop(cin);
    let _ = child.kill();
    let _ = child.wait();
    emit("pipe", a.id, 0, &wake, &resp);
}

fn role_echo(a: &WArgs, ips: f64) {
    let stdin = io::stdin();
    let mut lock = stdin.lock();
    let mut out = io::stdout();
    let mut buf = [0u8; 1];
    loop {
        if lock.read_exact(&mut buf).is_err() {
            break;
        }
        spin_us(a.work_us, ips);
        if out.write_all(&buf).is_err() || out.flush().is_err() {
            break;
        }
    }
}

fn role_phase(a: &WArgs, w: &Win, ips: f64) {
    let (mut wake, mut resp) = (Hist::new(), Hist::new());
    let unit = (100.0 * ips) as u64;
    let mut ops = 0u64;
    let step = Duration::from_millis(8);
    let mut rng = Rng::new(a.seed);
    // juhuslik esimene CPU-faas, et kõik ei vahetaks faasi korraga
    let mut cpu_ms = rng.range(20.0, 400.0);
    sleep_until(w.t0);
    'outer: loop {
        // CPU-faas
        let pend = Instant::now() + micros(cpu_ms * 1000.0);
        cpu_ms = 400.0;
        while Instant::now() < pend {
            spin_iters(unit);
            let t = Instant::now();
            if t >= w.end {
                break 'outer;
            }
            if t >= w.from {
                ops += 1;
            }
        }
        // interaktiivne faas
        let iend = Instant::now() + Duration::from_millis(600);
        let mut target = Instant::now() + step;
        while target < iend {
            sleep_until(target);
            let woke = Instant::now();
            spin_us(150.0, ips);
            let done = Instant::now();
            if woke >= w.from && woke < w.end {
                wake.add(dur_ns(woke, target));
                resp.add(dur_ns(done, target).saturating_sub(150_000));
            }
            if done >= w.end {
                break 'outer;
            }
            target += step;
            let now = Instant::now();
            while target <= now {
                target += step;
            }
        }
    }
    emit("phase", a.id, ops, &wake, &resp);
}

fn role_hog(a: &WArgs, w: &Win, ips: f64) {
    let unit = (100.0 * ips) as u64;
    let mut ops = 0u64;
    sleep_until(w.t0);
    loop {
        spin_iters(unit);
        let t = Instant::now();
        if t >= w.end {
            break;
        }
        if t >= w.from {
            ops += 1;
        }
    }
    emit("hog", a.id, ops, &Hist::new(), &Hist::new());
}

fn role_make(a: &WArgs, w: &Win, ips: f64) {
    let mut rng = Rng::new(a.seed);
    let unit = (100.0 * ips) as u64;
    let mut ops = 0u64;
    sleep_until(w.t0);
    'outer: loop {
        let units = (rng.range(8.0, 24.0) * 10.0) as u64;
        for _ in 0..units {
            spin_iters(unit);
            let t = Instant::now();
            if t >= w.end {
                break 'outer;
            }
            if t >= w.from {
                ops += 1;
            }
        }
        thread::sleep(micros(rng.range(1000.0, 6000.0)));
    }
    emit("make", a.id, ops, &Hist::new(), &Hist::new());
}

/// Töölise tulemusrea parsimine (orkestraatori pool).
pub struct WRes {
    pub role: String,
    pub ops: u64,
    pub wake: Hist,
    pub resp: Hist,
}

pub fn parse_result(text: &str) -> Option<WRes> {
    let line = text.lines().find(|l| l.starts_with("RESULT "))?;
    let mut role = String::new();
    let (mut ops, mut wake, mut resp) = (0u64, Hist::new(), Hist::new());
    for tok in line.split_whitespace().skip(1) {
        let (k, v) = tok.split_once('=')?;
        match k {
            "role" => role = v.to_string(),
            "ops" => ops = v.parse().ok()?,
            "wake" => wake = Hist::decode(v),
            "resp" => resp = Hist::decode(v),
            _ => {}
        }
    }
    Some(WRes { role, ops, wake, resp })
}
