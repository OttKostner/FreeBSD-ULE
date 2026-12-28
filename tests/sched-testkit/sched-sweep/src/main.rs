//! sched-sweep — sünteetiline interaktiivne töökoormus + ULE wakeup-bonus
//! sysctl-ide automaatne läbivaatus.
//!
//! Käivitamine (FreeBSD, root):
//!   ./sched-sweep --quick                 # kiire ülevaade
//!   ./sched-sweep                         # täismaht
//!   ./sched-sweep --report-only DIR/runs.csv
//! Kontroll ilma sysctl'e puutumata: --dry-run.
//!
//! Turvalisus: muudetakse ainult params.rs tabelis olevaid
//! kern.sched.ule.* väärtusi; algväärtused kirjutatakse enne esimest
//! muudatust faili restore.sh ja taastatakse lõpus, vea ja Ctrl-C korral.

mod analysis;
mod params;
mod util;
mod worker;

use analysis::*;
use params::*;
use std::collections::BTreeMap;
use std::env;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};
use util::{unix_ms, Lat, Rng};
use worker::WArgs;

static STOP: AtomicBool = AtomicBool::new(false);

#[cfg(unix)]
extern "C" fn on_signal(_sig: i32) {
    STOP.store(true, Ordering::SeqCst);
}
#[cfg(unix)]
extern "C" {
    fn signal(signum: i32, handler: extern "C" fn(i32)) -> usize;
}
fn install_signals() {
    #[cfg(unix)]
    // Safety: handler teeb ainult ühe atomaarse salvestuse.
    unsafe {
        signal(1, on_signal); // SIGHUP
        signal(2, on_signal); // SIGINT
        signal(15, on_signal); // SIGTERM
    }
}
fn stopped() -> bool {
    STOP.load(Ordering::SeqCst)
}

// ------------------------------------------------------------- valikud

struct Opts {
    duration: u64,
    warmup: u64,
    repeats: usize,
    settle: u64,
    scale: f64,
    load_factor: f64,
    groups: Vec<String>,
    sweeps: Vec<(String, Vec<i64>)>,
    refs: Vec<(String, i64)>,
    quick: bool,
    dry: bool,
    out: String,
    no_combo: bool,
    weights: Weights,
    min_thr: f64,
    report_only: Option<String>,
    yes: bool,
    list_plan: bool,
    seed: u64,
}

fn die(msg: &str) -> ! {
    eprintln!("VIGA: {msg}");
    std::process::exit(2);
}

fn num<T: std::str::FromStr>(key: &str, v: &str) -> T {
    v.trim().parse().unwrap_or_else(|_| die(&format!("{key}: vigane väärtus '{v}'")))
}

const HELP: &str = "sched-sweep [valikud]
  --quick              vähem väärtusi parameetri kohta, lühemad jooksud
  --duration S         mõõtmisaken jooksu kohta (20; quick 10)
  --warmup S           soojendus (3; quick 2)
  --repeats N          voorude arv (3; quick 2); baseline jookseb igas voorus 2x
  --settle S           paus jooksude vahel (2)
  --scale F            interaktiivsete protsesside arvu kordaja (1.0)
  --load-factor F      batch-protsesside arvu kordaja (1.0)
  --groups LIST        bonus (vaikimisi) ja/või stock, nt bonus,stock
  --sweep nimi=v1,v2   asenda parameetri väärtuste loend (võib korrata)
  --ref nimi=v         muuda ref_on väärtust (võib korrata)
  --weights ui=..,kbd=..,pipe=..,phase=..,thr=..,fair=..
  --min-throughput F   lubatud läbilaskevõime alampiir (0.97)
  --no-combo           ära tee lõpus parimate väärtuste kombinatsiooni
  --out DIR            väljundkaust (sched-sweep-<aeg>)
  --seed N             juhusliku järjekorra seeme
  --list-plan          näita plaani ja välju
  --yes                ära küsi kinnitust
  --dry-run            ära loe ega kirjuta sysctl'e (tööriista kontroll)
  --report-only FILE   koosta aruanne olemasolevast runs.csv failist";

fn parse(args: &[String]) -> (Opts, Option<WArgs>) {
    let mut o = Opts {
        duration: 0,
        warmup: 0,
        repeats: 0,
        settle: 2,
        scale: 1.0,
        load_factor: 1.0,
        groups: vec!["bonus".into()],
        sweeps: Vec::new(),
        refs: Vec::new(),
        quick: false,
        dry: false,
        out: String::new(),
        no_combo: false,
        weights: Weights::default(),
        min_thr: 0.97,
        report_only: None,
        yes: false,
        list_plan: false,
        seed: 1,
    };
    let mut w = WArgs {
        role: String::new(),
        id: 0,
        start_ms: 0,
        warmup_ms: 0,
        measure_ms: 0,
        seed: 1,
        work_us: 20.0,
        ips: 0.0,
    };
    let mut i = 1;
    while i < args.len() {
        let (key, inline) = match args[i].split_once('=') {
            Some((k, v)) if k.starts_with("--") => (k.to_string(), Some(v.to_string())),
            _ => (args[i].clone(), None),
        };
        match key.as_str() {
            "--help" | "-h" => {
                println!("{HELP}");
                std::process::exit(0);
            }
            "--quick" => o.quick = true,
            "--dry-run" => o.dry = true,
            "--no-combo" => o.no_combo = true,
            "--yes" => o.yes = true,
            "--list-plan" => o.list_plan = true,
            _ => {
                let v = match inline {
                    Some(v) => v,
                    None => {
                        i += 1;
                        args.get(i).cloned().unwrap_or_else(|| die(&format!("{key}: väärtus puudub")))
                    }
                };
                match key.as_str() {
                    "--duration" => o.duration = num(&key, &v),
                    "--warmup" => o.warmup = num(&key, &v),
                    "--repeats" => o.repeats = num::<usize>(&key, &v).max(1),
                    "--settle" => o.settle = num(&key, &v),
                    "--scale" => o.scale = num(&key, &v),
                    "--load-factor" => o.load_factor = num(&key, &v),
                    "--groups" => o.groups = v.split(',').map(|s| s.trim().to_string()).collect(),
                    "--sweep" => {
                        let (n, l) = v.split_once('=').unwrap_or_else(|| die("--sweep nimi=v1,v2"));
                        o.sweeps.push((n.to_string(), l.split(',').map(|x| num(&key, x)).collect()));
                    }
                    "--ref" => {
                        let (n, x) = v.split_once('=').unwrap_or_else(|| die("--ref nimi=v"));
                        o.refs.push((n.to_string(), num(&key, x)));
                    }
                    "--weights" => {
                        for p in v.split(',') {
                            let (n, x) = p.split_once('=').unwrap_or_else(|| die("--weights nimi=v,..."));
                            let x: f64 = num(&key, x);
                            match n.trim() {
                                "ui" => o.weights.ui = x,
                                "kbd" => o.weights.kbd = x,
                                "pipe" => o.weights.pipe = x,
                                "phase" => o.weights.phase = x,
                                "thr" => o.weights.thr = x,
                                "fair" => o.weights.fair = x,
                                _ => die(&format!("tundmatu kaal: {n}")),
                            }
                        }
                    }
                    "--min-throughput" => o.min_thr = num(&key, &v),
                    "--out" => o.out = v,
                    "--seed" => {
                        o.seed = num(&key, &v);
                        w.seed = o.seed;
                    }
                    "--report-only" => o.report_only = Some(v),
                    // sisemised töölise lipud
                    "--role" => w.role = v,
                    "--id" => w.id = num(&key, &v),
                    "--start-ms" => w.start_ms = num(&key, &v),
                    "--warmup-ms" => w.warmup_ms = num(&key, &v),
                    "--measure-ms" => w.measure_ms = num(&key, &v),
                    "--work-us" => w.work_us = num(&key, &v),
                    "--ips" => w.ips = num(&key, &v),
                    other => die(&format!("tundmatu argument: {other} (vt --help)")),
                }
            }
        }
        i += 1;
    }
    if o.repeats == 0 {
        o.repeats = if o.quick { 2 } else { 3 };
    }
    if o.duration == 0 {
        o.duration = if o.quick { 10 } else { 20 };
    }
    if o.warmup == 0 {
        o.warmup = if o.quick { 2 } else { 3 };
    }
    let worker = if w.role.is_empty() { None } else { Some(w) };
    (o, worker)
}

// -------------------------------------------------------------- sysctl

fn command_out(cmd: &str, args: &[&str]) -> Option<String> {
    Command::new(cmd)
        .args(args)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
}

/// Suvaline (ainult loetav) sysctl; dry-run'is alati None.
fn sysctl_read(dry: bool, full: &str) -> Option<String> {
    if dry {
        None
    } else {
        command_out("sysctl", &["-n", full])
    }
}

fn sysctl_write(dry: bool, name: &str, v: i64) -> Result<(), String> {
    if dry {
        return Ok(());
    }
    let arg = format!("{PREFIX}{name}={v}");
    match Command::new("sysctl").arg(&arg).output() {
        Ok(o) if o.status.success() => Ok(()),
        Ok(o) => Err(format!("{arg}: {}", String::from_utf8_lossy(&o.stderr).trim())),
        Err(e) => Err(format!("sysctl käivitamine: {e}")),
    }
}

/// Algväärtused; Drop taastab need ka paanika korral.
struct Restore {
    orig: Assign,
    dry: bool,
    done: bool,
}

impl Restore {
    fn restore(&mut self) {
        if self.done {
            return;
        }
        self.done = true;
        let mut bad = Vec::new();
        for (k, v) in &self.orig {
            if let Err(e) = sysctl_write(self.dry, k, *v) {
                bad.push(e);
            }
        }
        if bad.is_empty() {
            println!("\nsysctl algväärtused taastatud.");
        } else {
            eprintln!("\nHOIATUS: taastamine ebaõnnestus: {bad:?} — käivita restore.sh");
        }
    }
}

impl Drop for Restore {
    fn drop(&mut self) {
        self.restore();
    }
}

// ---------------------------------------------------------- töökoormus

struct Plan {
    roles: [(&'static str, usize); 6],
}

impl Plan {
    fn new(ncpu: usize, scale: f64, load: f64) -> Plan {
        let n = ncpu.max(1) as f64;
        let s = |base: f64, f: f64, min: usize| ((base * f).round() as usize).max(min);
        Plan {
            roles: [
                ("ui", s(2.0 * n, scale, 4)),
                ("kbd", s(n, scale, 2)),
                ("pipe", s(n / 2.0, scale, 2)),
                ("phase", s(n / 2.0, scale, 2)),
                ("hog", s(n, load, 2)),
                ("make", s(n, load, 2)),
            ],
        }
    }
    fn workers(&self) -> usize {
        self.roles.iter().map(|r| r.1).sum()
    }
    /// Protsesse kokku (igal pipe-töölisel on lisaks echo-laps).
    fn processes(&self) -> usize {
        self.workers() + self.roles.iter().filter(|r| r.0 == "pipe").map(|r| r.1).sum::<usize>()
    }
    fn budget_ms(&self) -> u64 {
        1500 + 25 * self.processes() as u64
    }
    fn describe(&self) -> String {
        let l: Vec<String> = self.roles.iter().map(|(r, n)| format!("{r}={n}")).collect();
        format!("{} (protsesse kokku {})", l.join(" "), self.processes())
    }
}

fn sleep_until_ms(t: u64) {
    while !stopped() {
        let now = unix_ms();
        if now >= t {
            break;
        }
        thread::sleep(Duration::from_millis((t - now).min(100)));
    }
}

fn cp_time(dry: bool) -> Option<(u64, u64)> {
    let s = sysctl_read(dry, "kern.cp_time")?;
    let v: Vec<u64> = s.split_whitespace().filter_map(|x| x.parse().ok()).collect();
    if v.len() < 5 {
        return None;
    }
    Some((v.iter().sum(), v[4]))
}

fn ctx_count(dry: bool) -> Option<u64> {
    sysctl_read(dry, "vm.stats.sys.v_swtch")?.parse().ok()
}

fn run_workload(o: &Opts, plan: &Plan, ips: f64, seed: u64) -> Result<Mm, String> {
    let exe = env::current_exe().map_err(|e| e.to_string())?;
    let start_ms = unix_ms() + plan.budget_ms();
    let from_ms = start_ms + o.warmup * 1000;
    let end_ms = from_ms + o.duration * 1000;

    let mut kids: Vec<Child> = Vec::new();
    let mut spawn_fail = 0usize;
    let mut id = 0u64;
    for (role, count) in plan.roles {
        for _ in 0..count {
            id += 1;
            let child = Command::new(&exe)
                .args(["--role", role])
                .args(["--id", &id.to_string()])
                .args(["--start-ms", &start_ms.to_string()])
                .args(["--warmup-ms", &(o.warmup * 1000).to_string()])
                .args(["--measure-ms", &(o.duration * 1000).to_string()])
                .args(["--seed", &seed.wrapping_add(id * 7919).to_string()])
                .args(["--ips", &ips.to_string()])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn();
            match child {
                Ok(c) => kids.push(c),
                Err(_) => spawn_fail += 1,
            }
        }
    }

    sleep_until_ms(from_ms);
    let (cpu0, ctx0) = (cp_time(o.dry), ctx_count(o.dry));
    sleep_until_ms(end_ms);
    let (cpu1, ctx1) = (cp_time(o.dry), ctx_count(o.dry));

    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if kids.iter_mut().all(|k| matches!(k.try_wait(), Ok(Some(_)))) {
            break;
        }
        if stopped() || Instant::now() > deadline {
            for k in kids.iter_mut() {
                let _ = k.kill();
            }
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }

    let total_workers = kids.len() + spawn_fail;
    let mut classes: BTreeMap<String, Lat> = BTreeMap::new();
    let mut ops: BTreeMap<String, Vec<f64>> = BTreeMap::new();
    let mut ok = 0usize;
    for k in kids {
        let out = match k.wait_with_output() {
            Ok(o) => o,
            Err(_) => continue,
        };
        if let Some(r) = worker::parse_result(&String::from_utf8_lossy(&out.stdout)) {
            ok += 1;
            classes.entry(r.role.clone()).or_insert_with(Lat::new).merge(&r.lat);
            ops.entry(r.role).or_default().push(r.ops as f64);
        }
    }
    if stopped() {
        return Err("katkestatud".into());
    }

    let mut m = Mm::new();
    for c in CLASSES {
        let empty = Lat::new();
        let l = classes.get(c).unwrap_or(&empty);
        m.insert(format!("{c}.n"), l.resp.n as f64);
        m.insert(format!("{c}.stalls"), l.stalls as f64);
        m.insert(format!("{c}.wstalls"), l.wstalls as f64);
        for (pre, h) in [("wake", &l.wake), ("resp", &l.resp)] {
            for (suf, p) in [("p50", 0.50), ("p99", 0.99), ("p999", 0.999), ("max", 1.0)] {
                m.insert(format!("{c}.{pre}_{suf}"), h.pct_us(p));
            }
        }
    }
    let sum = |r: &str| ops.get(r).map(|v| v.iter().sum::<f64>()).unwrap_or(0.0);
    let avg = |r: &str| match ops.get(r) {
        Some(v) if !v.is_empty() => v.iter().sum::<f64>() / v.len() as f64,
        _ => f64::NAN,
    };
    // 1 ühik = 100 us CPU -> tehtud töö "tuumades".
    m.insert("thr".into(), (sum("hog") + sum("make")) * 100e-6 / o.duration as f64);
    let hog_cv = match ops.get("hog") {
        Some(v) if v.len() > 1 && avg("hog") > 0.0 => {
            let mu = avg("hog");
            (v.iter().map(|x| (x - mu).powi(2)).sum::<f64>() / (v.len() - 1) as f64).sqrt() / mu
        }
        _ => f64::NAN,
    };
    m.insert("hog_cv".into(), hog_cv);
    m.insert("mh_ratio".into(), avg("make") / avg("hog"));
    let ctx = match (ctx0, ctx1) {
        // v_swtch on u_int: wrapping_sub elab üle ületäitumise
        (Some(a), Some(b)) => (b as u32).wrapping_sub(a as u32) as f64 / o.duration as f64,
        _ => f64::NAN,
    };
    m.insert("ctx_s".into(), ctx);
    let util = match (cpu0, cpu1) {
        (Some((t0, i0)), Some((t1, i1))) if t1 > t0 => 1.0 - (i1 - i0) as f64 / (t1 - t0) as f64,
        _ => f64::NAN,
    };
    m.insert("cpu_util".into(), util);
    m.insert("workers_ok".into(), ok as f64);
    m.insert("workers_total".into(), total_workers as f64);
    Ok(m)
}

// -------------------------------------------------------- orkestraator

struct Session {
    plan: Plan,
    current: Assign,
    recs: Vec<RunRec>,
    csv: String,
    rng: Rng,
    seq: usize,
    ips: f64,
    rejected: Vec<String>,
}

impl Session {
    fn apply(&mut self, dry: bool, a: &Assign) -> Result<(), String> {
        for (k, v) in a {
            if self.current.get(k) != Some(v) {
                sysctl_write(dry, k, *v)?;
                self.current.insert(k.clone(), *v);
            }
        }
        Ok(())
    }

    /// Esimene jooks pärast jõudeolekut on süstemaatiliselt teistsugune
    /// (CPU sagedus, VM-i ajastaja, vahemälud): tehakse ja visatakse ära.
    fn burn_in(&mut self, o: &Opts, cfg: &Cfg) {
        if stopped() {
            return;
        }
        println!("[soojendus] {} (tulemust ei arvestata)", cfg.id);
        if let Err(e) = self.apply(o.dry, &cfg.assign) {
            println!(" kernel keeldus: {e}");
            return;
        }
        let _ = run_workload(o, &self.plan, self.ips, o.seed);
        sleep_until_ms(unix_ms() + o.settle * 1000);
    }

    fn run_cfg(&mut self, o: &Opts, round: usize, cfg: &Cfg, label: &str) {
        if stopped() {
            return;
        }
        self.seq += 1;
        print!("[{label}] {:<28}", cfg.id);
        let _ = io::stdout().flush();
        if let Err(e) = self.apply(o.dry, &cfg.assign) {
            println!(" kernel keeldus: {e}");
            if !self.rejected.contains(&cfg.id) {
                self.rejected.push(cfg.id.clone());
            }
            return;
        }
        // Sama seeme kogu vooru jooksul: kõik konfiguratsioonid saavad
        // sama sünteetilise sündmustejada.
        let m = match run_workload(o, &self.plan, self.ips, o.seed.wrapping_add(round as u64 * 104729)) {
            Ok(m) => m,
            Err(e) => {
                println!(" {e}");
                return;
            }
        };
        let g = |k: &str| m.get(k).copied().unwrap_or(f64::NAN);
        let valid = g("workers_ok") >= 0.9 * g("workers_total") && g("thr") > 0.0;
        println!(
            " ui p99={:>8}µs  pipe p99={:>8}µs  batch={:>6}  cv={:.3}{}",
            fmt(g("ui.resp_p99")),
            fmt(g("pipe.resp_p99")),
            fmt(g("thr")),
            g("hog_cv"),
            if valid { "" } else { "  VIGANE" }
        );
        let rec = RunRec { round, seq: self.seq, id: cfg.id.clone(), assign: cfg.assign.clone(), valid, m };
        // Iga jooks kohe kettale: krahhi korral andmed ei kao.
        match OpenOptions::new().append(true).open(&self.csv) {
            Ok(mut f) => {
                let _ = writeln!(f, "{}", csv_row(&rec));
                let _ = f.sync_data();
            }
            Err(e) => eprintln!("HOIATUS: CSV kirjutamine: {e}"),
        }
        self.recs.push(rec);
        sleep_until_ms(unix_ms() + o.settle * 1000);
    }

    fn rounds(&mut self, o: &Opts, cfgs: &[Cfg], first_round: usize, tag: &str) {
        for r in 0..o.repeats {
            let mut order: Vec<&Cfg> = cfgs.iter().collect();
            self.rng.shuffle(&mut order);
            let total = order.len();
            for (i, c) in order.into_iter().enumerate() {
                let label = format!("{tag} {}/{} {:>2}/{total}", r + 1, o.repeats, i + 1);
                self.run_cfg(o, first_round + r, c, &label);
            }
        }
    }
}

fn pick_combo(a: &Analysis, defs: &[ParamDef], ref_on: &Cfg) -> Option<Cfg> {
    let ref_score = a.cfgs.iter().find(|c| c.id == "ref_on")?.total;
    let mut combo = ref_on.assign.clone();
    for d in defs.iter().filter(|d| d.group == "bonus") {
        let best = param_points(a, d)
            .into_iter()
            .filter(|(_, c)| c.id != "ref_on" && c.verdict == Verdict::Better && c.violations.is_empty())
            .max_by(|x, y| x.1.total.partial_cmp(&y.1.total).unwrap_or(std::cmp::Ordering::Equal));
        if let Some((v, c)) = best {
            if c.total > ref_score {
                combo.insert(d.name.to_string(), v);
            }
        }
    }
    // Uus on kombinatsioon ainult siis, kui seda pole juba mõõdetud.
    if a.cfgs.iter().any(|c| c.assign == combo) {
        None
    } else {
        Some(Cfg { id: "combo".into(), assign: combo })
    }
}

fn environment(o: &Opts, orig: &Assign, plan: &Plan) -> String {
    let r = |n: &str| sysctl_read(o.dry, n).unwrap_or_else(|| "?".into());
    let mut s = String::new();
    s.push_str(&format!(
        "aeg (UTC): {}\n",
        command_out("date", &["-u", "+%Y-%m-%d %H:%M"]).unwrap_or_else(|| "?".into())
    ));
    if o.dry {
        s.push_str("DRY-RUN: sysctl'e ei loetud ega muudetud — numbrid EI kirjelda ühtegi konfiguratsiooni.\n");
    }
    s.push_str(&format!("OS: {} {}\n", r("kern.ostype"), r("kern.osrelease")));
    s.push_str(&format!("CPU: {} ({} loogilist)\n", r("hw.model"), r("hw.ncpu")));
    s.push_str(&format!("virtualiseerimine: {}\n", r("kern.vm_guest")));
    s.push_str(&format!("ajastaja: {} | {}\n", r("kern.sched.name"), r("kern.sched.ule.branch_version")));
    s.push_str(&format!("algväärtused: {}\n", assign_str(orig)));
    s.push_str(&format!("koormus: {}\n", plan.describe()));
    s.push_str(&format!(
        "jooks: warmup {} s, mõõtmine {} s, voore {}, seeme {}",
        o.warmup, o.duration, o.repeats, o.seed
    ));
    s
}

fn orchestrate(o: Opts) {
    let defs = defs();
    for (k, _) in o.sweeps.iter() {
        if find(&defs, k).is_none() {
            die(&format!("--sweep: tundmatu parameeter {k}"));
        }
    }
    for (k, _) in o.refs.iter() {
        if find(&defs, k).is_none() {
            die(&format!("--ref: tundmatu parameeter {k}"));
        }
    }

    let mut orig = Assign::new();
    for d in &defs {
        if !o.groups.iter().any(|g| g == d.group) {
            continue;
        }
        let v = if o.dry {
            Some(match d.short {
                "preempt_thresh" => 48,
                "interact" => 30,
                "slice" => 12,
                "steal_thresh" => 2,
                "pri" => 4,
                "slp_min" => 2,
                "earn_ratio" => 4,
                _ => 0,
            })
        } else {
            sysctl_read(false, &format!("{PREFIX}{}", d.name)).and_then(|s| s.parse().ok())
        };
        match v {
            Some(v) => {
                orig.insert(d.name.to_string(), v);
            }
            None => println!("märkus: {PREFIX}{} selles kernelis puudub — jätan vahele", d.name),
        }
    }
    if o.groups.iter().any(|g| g == "bonus") && !orig.contains_key("wakeup_bonus_ticks") {
        die("kern.sched.ule.wakeup_bonus_ticks puudub — kas see on patchitud kernel ja FreeBSD?");
    }

    let built = build(&defs, &orig, &o.groups, &o.sweeps, &o.refs, o.quick);
    let mut cfgs: Vec<Cfg> = vec![built.baseline.clone(), built.baseline.clone()];
    cfgs.extend(built.ref_on.clone());
    cfgs.extend(built.sweeps.iter().cloned());

    let ncpu = thread::available_parallelism().map(|n| n.get()).unwrap_or(1);
    let plan = Plan::new(ncpu, o.scale, o.load_factor);
    let per_run = plan.budget_ms() / 1000 + o.warmup + o.duration + o.settle + 1;
    let n_runs = 1 + cfgs.len() * o.repeats + if o.no_combo { 0 } else { 3 * o.repeats };

    println!("koormus: {}", plan.describe());
    println!("konfiguratsioone: {} (baseline 2x voorus), voore: {}", cfgs.len() - 1, o.repeats);
    println!("hinnanguline kestus: ~{} min", (n_runs as u64 * per_run + 59) / 60);
    if o.list_plan {
        for c in cfgs.iter().skip(1) {
            println!("  {:<28} {}", c.id, assign_str(&c.assign));
        }
        return;
    }
    if !o.yes && !o.dry {
        print!("Programm muudab {PREFIX}* väärtusi ja koormab masina täielikult. Alustan? [j/N] ");
        let _ = io::stdout().flush();
        let mut line = String::new();
        let _ = io::stdin().read_line(&mut line);
        if !matches!(line.trim(), "j" | "J" | "y" | "Y") {
            println!("katkestatud, midagi ei muudetud.");
            return;
        }
    }

    // Alles pärast küsimust: muidu ei katkestaks Ctrl-C read_line'i.
    install_signals();

    let out = if o.out.is_empty() { format!("sched-sweep-{}", unix_ms() / 1000) } else { o.out.clone() };
    fs::create_dir_all(&out).unwrap_or_else(|e| die(&format!("{out}: {e}")));
    let csv = format!("{out}/runs.csv");
    if fs::metadata(&csv).is_ok() {
        die(&format!("{csv} on juba olemas — vali teine --out"));
    }

    // restore.sh ENNE esimest muudatust (kui protsess tapetakse -9-ga).
    let restore_sh: String = orig.iter().map(|(k, v)| format!("sysctl {PREFIX}{k}={v}\n")).collect();
    fs::write(format!("{out}/restore.sh"), format!("#!/bin/sh\n{restore_sh}"))
        .unwrap_or_else(|e| die(&format!("restore.sh: {e}")));

    // Õiguste kontroll: kirjutame algväärtused iseendaks.
    for (k, v) in &orig {
        if let Err(e) = sysctl_write(o.dry, k, *v) {
            die(&format!("sysctl pole kirjutatav ({e}). Käivita root õigustes."));
        }
    }
    let mut guard = Restore { orig: orig.clone(), dry: o.dry, done: false };

    // Üks kalibreerimine kogu läbivaatuse jaoks (enne soojendus, et CPU
    // sagedus jõuaks üles): töö ühik on kõigis jooksudes täpselt sama.
    let t = Instant::now();
    while t.elapsed() < Duration::from_millis(400) {
        util::spin_iters(10_000);
    }
    let ips = util::calibrate_ips();
    let mut meta = environment(&o, &orig, &plan);
    meta.push_str(&format!("\ntöö ühik: {:.0} iteratsiooni = 100 µs", ips * 100.0));
    let _ = fs::write(format!("{out}/meta.txt"), &meta);
    fs::write(&csv, format!("{}\n", csv_header())).unwrap_or_else(|e| die(&format!("{csv}: {e}")));
    if let Some(vm) = sysctl_read(o.dry, "kern.vm_guest") {
        if vm != "none" {
            println!("HOIATUS: virtuaalmasin ({vm}) — usalda ainult müraribast selgelt väljuvaid erinevusi.");
        }
    }

    let mut s = Session {
        plan,
        current: orig.clone(),
        recs: Vec::new(),
        csv,
        rng: Rng::new(o.seed),
        seq: 0,
        ips,
        rejected: Vec::new(),
    };
    s.burn_in(&o, &built.baseline);
    s.rounds(&o, &cfgs, 0, "voor");

    if !o.no_combo && !stopped() {
        if let (Some(a), Some(ref_on)) = (analyze(&s.recs, &o.weights, o.min_thr), &built.ref_on) {
            match pick_combo(&a, &defs, ref_on) {
                Some(c) => {
                    println!("\ncombo kontrollvoor: {}", assign_str(&c.assign));
                    let set = vec![built.baseline.clone(), ref_on.clone(), c];
                    s.rounds(&o, &set, o.repeats, "combo");
                }
                None => println!("\ncombo'd ei tehta (pole mitut mürast eristuvalt paremat väärtust)."),
            }
        }
    }
    guard.restore();
    if stopped() {
        println!("katkestatud — koostan aruande seni kogutud andmetest.");
    }
    if !s.rejected.is_empty() {
        meta.push_str(&format!("\nkernel keeldus väärtustest: {}", s.rejected.join(", ")));
        let _ = fs::write(format!("{out}/meta.txt"), &meta);
    }
    write_report(&o, &defs, &meta, &s.recs, &out);
}

fn write_report(o: &Opts, defs: &[ParamDef], meta: &str, recs: &[RunRec], out: &str) {
    match analyze(recs, &o.weights, o.min_thr) {
        Some(a) => {
            let text = report(&a, defs, meta, recs, &o.weights);
            let path = format!("{out}/report.md");
            println!("\n{text}");
            match fs::write(&path, &text) {
                Ok(()) => println!("aruanne: {path}\ntoorandmed: {out}/runs.csv"),
                Err(e) => eprintln!("aruande kirjutamine: {e}"),
            }
        }
        None => println!("aruannet ei saa koostada: ühtegi kehtivat baseline'i jooksu pole."),
    }
}

fn main() {
    let args: Vec<String> = env::args().collect();
    let (o, w) = parse(&args);
    if let Some(w) = w {
        worker::run(&w);
        return;
    }
    if let Some(path) = o.report_only.clone() {
        let text = fs::read_to_string(&path).unwrap_or_else(|e| die(&format!("{path}: {e}")));
        let recs = parse_csv(&text);
        let dir = std::path::Path::new(&path)
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| ".".into());
        let meta = fs::read_to_string(format!("{dir}/meta.txt")).unwrap_or_default();
        write_report(&o, &defs(), &meta, &recs, &dir);
        return;
    }
    orchestrate(o);
}

#[cfg(test)]
mod tests {
    use super::*;
    use util::Hist;

    fn rec(id: &str, assign: &Assign, p99: f64, thr: f64) -> RunRec {
        let mut m = Mm::new();
        for c in CLASSES {
            m.insert(format!("{c}.resp_p99"), p99);
        }
        m.insert("thr".into(), thr);
        m.insert("hog_cv".into(), 0.01);
        RunRec { round: 0, seq: 0, id: id.into(), assign: assign.clone(), valid: true, m }
    }

    #[test]
    fn hist_percentiles_within_bucket_error() {
        let mut h = Hist::new();
        for us in 1..=10_000u64 {
            h.add(us * 1000);
        }
        for (p, want) in [(0.5, 5000.0), (0.99, 9900.0)] {
            let got = h.pct_us(p);
            assert!((got / want - 1.0).abs() < 0.07, "p{p}: {got} vs {want}");
        }
        assert_eq!(h.pct_us(1.0), 10_000.0);
        let d = Hist::decode(&h.encode());
        assert_eq!((d.n, d.max, d.pct_us(0.99)), (h.n, h.max, h.pct_us(0.99)));
    }

    #[test]
    fn score_direction_and_csv_roundtrip() {
        let a = Assign::new();
        let base = rec("baseline", &a, 1000.0, 10.0);
        let w = Weights::default();
        let same = score(&base.m, &base.m, &w).unwrap();
        assert!((same.total - 100.0).abs() < 1e-9);
        assert!(score(&rec("x", &a, 500.0, 10.0).m, &base.m, &w).unwrap().total > 110.0);
        assert!(score(&rec("x", &a, 1000.0, 8.0).m, &base.m, &w).unwrap().total < 100.0);
        let text = format!("{}\n{}\n", csv_header(), csv_row(&base));
        let back = parse_csv(&text);
        assert_eq!(back.len(), 1);
        assert_eq!(back[0].m["thr"], 10.0);
    }

    #[test]
    fn baseline_is_exactly_100_and_stalls_are_counted_once() {
        let a = Assign::new();
        let recs: Vec<RunRec> = [700.0, 900.0, 1100.0, 2000.0]
            .iter()
            .map(|&p| rec("baseline", &a, p, 10.0))
            .collect();
        let an = analyze(&recs, &Weights::default(), 0.97).unwrap();
        assert!((an.cfgs[0].total - 100.0).abs() < 1e-9, "{}", an.cfgs[0].total);
        assert!(an.cfgs[0].stalls[0].is_none()); // vanad andmed ilma veergudeta

        let mut l = util::Lat::new();
        l.add(1_000, 2_000);
        l.add(1_000, 300_000_000);
        l.add(250_000_000, 260_000_000);
        assert_eq!((l.stalls, l.wstalls, l.resp.n), (2, 1, 3));
    }

    #[test]
    fn combo_takes_only_better_values_without_violations() {
        let defs = defs();
        let mut orig = Assign::new();
        for d in defs.iter().filter(|d| d.group == "bonus") {
            orig.insert(d.name.into(), d.baseline.or(d.reference).unwrap());
        }
        let b = build(&defs, &orig, &["bonus".to_string()], &[], &[], false);
        let ref_on = b.ref_on.clone().unwrap();
        let mut recs = vec![rec("baseline", &b.baseline.assign, 1000.0, 10.0); 4];
        recs.push(rec("ref_on", &ref_on.assign, 900.0, 10.0));
        for c in &b.sweeps {
            let (p99, thr) = match c.id.as_str() {
                "pri=8" => (500.0, 10.0),      // parem
                "ticks=32" => (600.0, 10.0),   // parem
                "ticks=64" => (300.0, 8.0),    // kiirem, aga rikub läbilaskevõimet
                _ => (900.0, 10.0),
            };
            recs.push(rec(&c.id, &c.assign, p99, thr));
        }
        let a = analyze(&recs, &Weights::default(), 0.97).unwrap();
        let combo = pick_combo(&a, &defs, &ref_on).expect("combo");
        assert_eq!(combo.assign["wakeup_bonus_pri"], 8);
        assert_eq!(combo.assign["wakeup_bonus_ticks"], 32);
        assert_eq!(combo.assign["wakeup_bonus_slice_cap"], 0);
    }
}
