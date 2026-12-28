//! Koondskoor, müraPõrand, CSV ja Markdown-aruanne.
//!
//! SKOOR: kaalutud geomeetriline keskmine suhetest baseline'i vastu,
//! baseline = 100. Üle 100 on parem.
//!   latentsus (väiksem parem): baseline_p99 / praegune_p99
//!   läbilaskevõime (suurem parem): praegune / baseline
//!   õiglus (hog CV, väiksem parem): (base_cv+0.01) / (cv+0.01)
//!
//! MÜRA: baseline'i korduste endi skooride suurim hälve 100-st (×1.5,
//! vähemalt 1.5 punkti). Ainult sellest ribast väljuv tulemus märgitakse
//! paremaks/halvemaks.

use crate::params::{assign_str, parse_assign, Assign, ParamDef, PREFIX};
use std::collections::BTreeMap;

pub type Mm = BTreeMap<String, f64>;

pub const CLASSES: [&str; 4] = ["ui", "kbd", "pipe", "phase"];
const FIELDS: [&str; 11] = [
    "n", "stalls", "wstalls", "wake_p50", "wake_p99", "wake_p999", "wake_max", "resp_p50", "resp_p99", "resp_p999",
    "resp_max",
];
const GLOBALS: [&str; 7] =
    ["thr", "hog_cv", "mh_ratio", "ctx_s", "cpu_util", "workers_ok", "workers_total"];

pub fn metric_keys() -> Vec<String> {
    let mut v = Vec::new();
    for c in CLASSES {
        for f in FIELDS {
            v.push(format!("{c}.{f}"));
        }
    }
    v.extend(GLOBALS.iter().map(|s| s.to_string()));
    v
}

#[derive(Clone)]
pub struct RunRec {
    pub round: usize,
    pub seq: usize,
    pub id: String,
    pub assign: Assign,
    pub valid: bool,
    pub m: Mm,
}

pub fn csv_header() -> String {
    format!("round,seq,id,valid,params,{}", metric_keys().join(","))
}

pub fn csv_row(r: &RunRec) -> String {
    let vals: Vec<String> = metric_keys()
        .iter()
        .map(|k| format!("{}", r.m.get(k).copied().unwrap_or(f64::NAN)))
        .collect();
    format!(
        "{},{},{},{},{},{}",
        r.round,
        r.seq,
        r.id,
        r.valid as u8,
        assign_str(&r.assign),
        vals.join(",")
    )
}

pub fn parse_csv(text: &str) -> Vec<RunRec> {
    let mut lines = text.lines();
    let header: Vec<&str> = match lines.next() {
        Some(h) => h.split(',').collect(),
        None => return Vec::new(),
    };
    let mut out = Vec::new();
    for l in lines {
        let f: Vec<&str> = l.split(',').collect();
        if f.len() != header.len() || f.len() < 5 {
            continue;
        }
        let mut m = Mm::new();
        for i in 5..f.len() {
            m.insert(header[i].to_string(), f[i].parse().unwrap_or(f64::NAN));
        }
        out.push(RunRec {
            round: f[0].parse().unwrap_or(0),
            seq: f[1].parse().unwrap_or(0),
            id: f[2].to_string(),
            valid: f[3] == "1",
            assign: parse_assign(f[4]),
            m,
        });
    }
    out
}

#[derive(Clone, Copy)]
pub struct Weights {
    pub ui: f64,
    pub kbd: f64,
    pub pipe: f64,
    pub phase: f64,
    pub thr: f64,
    pub fair: f64,
}

impl Default for Weights {
    fn default() -> Self {
        Weights { ui: 0.25, kbd: 0.15, pipe: 0.15, phase: 0.15, thr: 0.20, fair: 0.10 }
    }
}

#[derive(Clone, Copy)]
pub struct Score {
    pub total: f64,
    pub lat: f64,
    pub thr: f64,
}

fn get(m: &Mm, k: &str) -> Option<f64> {
    m.get(k).copied().filter(|x| x.is_finite())
}

pub fn score(m: &Mm, b: &Mm, w: &Weights) -> Option<Score> {
    let (mut ll, mut lw) = (0.0, 0.0);
    for (c, wt) in [("ui", w.ui), ("kbd", w.kbd), ("pipe", w.pipe), ("phase", w.phase)] {
        let k = format!("{c}.resp_p99");
        if let (Some(x), Some(y)) = (get(m, &k), get(b, &k)) {
            if x > 0.0 && y > 0.0 {
                ll += wt * (y / x).ln();
                lw += wt;
            }
        }
    }
    let thr = match (get(m, "thr"), get(b, "thr")) {
        (Some(x), Some(y)) if x > 0.0 && y > 0.0 => x / y,
        _ => return None,
    };
    let fair = match (get(m, "hog_cv"), get(b, "hog_cv")) {
        (Some(x), Some(y)) => (y + 0.01) / (x + 0.01),
        _ => 1.0,
    };
    let tl = ll + w.thr * thr.ln() + w.fair * fair.ln();
    let tw = lw + w.thr + w.fair;
    if tw <= 0.0 {
        return None;
    }
    Some(Score {
        total: 100.0 * (tl / tw).exp(),
        lat: if lw > 0.0 { 100.0 * (ll / lw).exp() } else { f64::NAN },
        thr: 100.0 * thr,
    })
}

pub fn median(mut v: Vec<f64>) -> f64 {
    v.retain(|x| x.is_finite());
    if v.is_empty() {
        return f64::NAN;
    }
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let n = v.len();
    if n % 2 == 1 {
        v[n / 2]
    } else {
        (v[n / 2 - 1] + v[n / 2]) / 2.0
    }
}

fn median_map(runs: &[&RunRec]) -> Mm {
    metric_keys()
        .into_iter()
        .map(|k| {
            let v = median(runs.iter().filter_map(|r| get(&r.m, &k)).collect());
            (k, v)
        })
        .collect()
}

#[derive(Clone, Copy, PartialEq)]
pub enum Verdict {
    Better,
    Worse,
    Noise,
}

impl Verdict {
    pub fn mark(self) -> &'static str {
        match self {
            Verdict::Better => "↑ parem",
            Verdict::Worse => "↓ halvem",
            Verdict::Noise => "≈ müras",
        }
    }
    fn sym(self) -> &'static str {
        match self {
            Verdict::Better => "↑",
            Verdict::Worse => "↓",
            Verdict::Noise => "≈",
        }
    }
}

pub struct CfgAgg {
    pub id: String,
    pub assign: Assign,
    pub n: usize,
    pub med: Mm,
    pub total: f64,
    pub lo: f64,
    pub hi: f64,
    pub lat: f64,
    pub thr: f64,
    pub verdict: Verdict,
    pub violations: Vec<String>,
    /// (kokku, neist ärkamisel) üle kõigi jooksude, klasside kaupa;
    /// None, kui andmefailis seisakuveerge pole (vana runs.csv).
    pub stalls: [Option<(u64, u64)>; 4],
}

pub struct Analysis {
    pub base: Mm,
    pub spread: Mm, // baseline'i suurim suhteline hälve mõõdiku kaupa
    pub band: f64,
    pub base_runs: usize,
    pub cfgs: Vec<CfgAgg>,
}

pub fn analyze(recs: &[RunRec], w: &Weights, min_thr: f64) -> Option<Analysis> {
    let base_runs: Vec<&RunRec> = recs.iter().filter(|r| r.valid && r.id == "baseline").collect();
    if base_runs.is_empty() {
        return None;
    }
    let base = median_map(&base_runs);
    let mut spread = Mm::new();
    for k in metric_keys() {
        let med = base.get(&k).copied().unwrap_or(f64::NAN);
        let s = base_runs
            .iter()
            .filter_map(|r| get(&r.m, &k))
            .map(|x| if med.abs() > 0.0 { (x / med - 1.0).abs() } else { 0.0 })
            .fold(0.0, f64::max);
        spread.insert(k, s);
    }
    // Normeerimine: jooksude skooride mediaan baseline'is ei võrdu
    // automaatselt 100-ga (skoor on arvutatud mõõdikute mediaanide vastu),
    // seega jagame kõik baseline'i mediaanskooriga läbi.
    let raw: Vec<Score> = base_runs.iter().filter_map(|r| score(&r.m, &base, w)).collect();
    let unit = |v: f64| if v.is_finite() && v > 0.0 { v / 100.0 } else { 1.0 };
    let n_total = unit(median(raw.iter().map(|s| s.total).collect()));
    let n_lat = unit(median(raw.iter().map(|s| s.lat).collect()));
    let n_thr = unit(median(raw.iter().map(|s| s.thr).collect()));
    let norm = |s: Score| Score { total: s.total / n_total, lat: s.lat / n_lat, thr: s.thr / n_thr };
    let dev = raw.iter().map(|&s| (norm(s).total - 100.0).abs()).fold(0.0, f64::max);
    let band = (1.5 * dev).max(1.5);

    let mut order: Vec<String> = Vec::new();
    for r in recs.iter().filter(|r| r.valid) {
        if !order.contains(&r.id) {
            order.push(r.id.clone());
        }
    }
    let mut cfgs = Vec::new();
    for id in order {
        let runs: Vec<&RunRec> = recs.iter().filter(|r| r.valid && r.id == id).collect();
        let scores: Vec<Score> =
            runs.iter().filter_map(|r| score(&r.m, &base, w)).map(norm).collect();
        if scores.is_empty() {
            continue;
        }
        let med = median_map(&runs);
        let total = median(scores.iter().map(|s| s.total).collect());
        let lo = scores.iter().map(|s| s.total).fold(f64::INFINITY, f64::min);
        let hi = scores.iter().map(|s| s.total).fold(f64::NEG_INFINITY, f64::max);
        let verdict = if total > 100.0 + band {
            Verdict::Better
        } else if total < 100.0 - band {
            Verdict::Worse
        } else {
            Verdict::Noise
        };
        let violations = violations(&med, &base, &spread, min_thr);
        cfgs.push(CfgAgg {
            assign: runs[0].assign.clone(),
            n: runs.len(),
            total,
            lo,
            hi,
            lat: median(scores.iter().map(|s| s.lat).collect()),
            thr: median(scores.iter().map(|s| s.thr).collect()),
            verdict: if id == "baseline" { Verdict::Noise } else { verdict },
            violations: if id == "baseline" { Vec::new() } else { violations },
            stalls: stall_sums(&runs),
            med,
            id,
        });
    }
    Some(Analysis { base, spread, band, base_runs: base_runs.len(), cfgs })
}

fn stall_sums(runs: &[&RunRec]) -> [Option<(u64, u64)>; 4] {
    let mut out = [None; 4];
    for (i, c) in CLASSES.iter().enumerate() {
        let sum = |f: &str| -> Option<u64> {
            let k = format!("{c}.{f}");
            runs.iter().map(|r| get(&r.m, &k).map(|x| x as u64)).sum()
        };
        out[i] = sum("stalls").zip(sum("wstalls"));
    }
    out
}

fn violations(m: &Mm, b: &Mm, spread: &Mm, min_thr: f64) -> Vec<String> {
    let mut v = Vec::new();
    if let (Some(x), Some(y)) = (get(m, "thr"), get(b, "thr")) {
        let allowed = (1.0 - min_thr).max(spread.get("thr").copied().unwrap_or(0.0));
        if x < y * (1.0 - allowed) {
            v.push(format!("läbilaskevõime {:+.1}%", (x / y - 1.0) * 100.0));
        }
    }
    if let (Some(x), Some(y)) = (get(m, "hog_cv"), get(b, "hog_cv")) {
        if x > (2.0 * y).max(0.03) {
            v.push(format!("õiglus: hog CV {x:.3} (baseline {y:.3})"));
        }
    }
    for c in CLASSES {
        let k = format!("{c}.resp_p99");
        if let (Some(x), Some(y)) = (get(m, &k), get(b, &k)) {
            let limit = (1.5 * spread.get(&k).copied().unwrap_or(0.0)).max(0.15);
            if y > 0.0 && x / y - 1.0 > limit {
                v.push(format!("{c} p99 {:+.0}%", (x / y - 1.0) * 100.0));
            }
        }
    }
    v
}

pub fn fmt(v: f64) -> String {
    if !v.is_finite() {
        "–".into()
    } else if v.abs() >= 100.0 {
        format!("{v:.0}")
    } else if v.abs() >= 10.0 {
        format!("{v:.1}")
    } else {
        format!("{v:.2}")
    }
}

/// Väärtus + muutus baseline'ist; `*` = muutus ületab baseline'i enda müra.
fn cell(a: &Analysis, m: &Mm, k: &str) -> String {
    let x = match get(m, k) {
        Some(x) => x,
        None => return "–".into(),
    };
    if k == "hog_cv" {
        return format!("{x:.3}"); // nullilähedase arvu suhteline muutus ei ütle midagi
    }
    match get(&a.base, k) {
        Some(y) if y.abs() > 0.0 => {
            let d = x / y - 1.0;
            let limit = (1.5 * a.spread.get(k).copied().unwrap_or(0.0)).max(0.03);
            let star = if d.abs() > limit { "*" } else { "" };
            format!("{} ({:+.0}%{})", fmt(x), d * 100.0, star)
        }
        _ => fmt(x),
    }
}

fn table(out: &mut String, head: &[&str], rows: &[Vec<String>]) {
    out.push_str(&format!("| {} |\n", head.join(" | ")));
    out.push_str(&format!("|{}\n", "---|".repeat(head.len())));
    for r in rows {
        out.push_str(&format!("| {} |\n", r.join(" | ")));
    }
    out.push('\n');
}

/// KÕIK hallatavad väärtused: baseline erineb süsteemi algseisust (nt
/// slice_cap=0), seega ainult erinevuste trükkimine annaks vale seisu.
fn all_cmds(cfg: &Assign) -> String {
    cfg.iter()
        .map(|(k, v)| format!("sysctl {PREFIX}{k}={v}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Parameetri (väärtus, konfiguratsioon) punktid tundlikkuse tabeliks.
pub fn param_points<'a>(a: &'a Analysis, d: &ParamDef) -> Vec<(i64, &'a CfgAgg)> {
    let mut pts = Vec::new();
    let prefix = if d.group == "stock" {
        format!("stock:{}=", d.short)
    } else {
        format!("{}=", d.short)
    };
    for c in &a.cfgs {
        if let Some(v) = c.id.strip_prefix(&prefix) {
            if let Ok(v) = v.parse() {
                pts.push((v, c));
            }
        }
    }
    if !pts.is_empty() {
        let refid = if d.group == "stock" { "baseline" } else { "ref_on" };
        if let Some(c) = a.cfgs.iter().find(|c| c.id == refid) {
            if let Some(v) = c.assign.get(d.name) {
                pts.push((*v, c));
            }
        }
    }
    pts.sort_by_key(|p| p.0);
    pts
}

pub fn report(a: &Analysis, defs: &[ParamDef], meta: &str, recs: &[RunRec], w: &Weights) -> String {
    let mut o = String::new();
    o.push_str("# sched-sweep aruanne\n\n## Keskkond ja koormus\n\n```\n");
    o.push_str(meta.trim_end());
    o.push_str("\n```\n\n");

    let invalid = recs.iter().filter(|r| !r.valid).count();
    let base_cfg = a.cfgs.iter().find(|c| c.id == "baseline");

    o.push_str("## Kokkuvõte\n\n");
    o.push_str(&format!(
        "- Müra: {} baseline'i jooksu, skoori usaldusriba **100 ± {:.1}**. Sellest sisse jääv erinevus ei ole tõend.\n",
        a.base_runs, a.band
    ));
    if a.base_runs < 4 {
        o.push_str("- **HOIATUS:** alla 4 baseline'i jooksu — müra hinnang on nõrk, suurenda `--repeats`.\n");
    }
    if a.band > 10.0 {
        o.push_str("- **HOIATUS:** müra on üle ±10 punkti — see keskkond ei erista väikseid mõjusid.\n");
    }
    if invalid > 0 {
        o.push_str(&format!("- {invalid} jooksu olid vigased ja jäeti välja.\n"));
    }
    if let Some(u) = a.base.get("cpu_util").copied().filter(|x| x.is_finite()) {
        if u < 0.9 {
            o.push_str(&format!(
                "- **HOIATUS:** CPU kasutus baseline'is ainult {:.0}% — koormus ei küllasta masinat, suurenda `--load-factor`.\n",
                u * 100.0
            ));
        }
    }

    let mut ranked: Vec<&CfgAgg> = a.cfgs.iter().filter(|c| c.id != "baseline").collect();
    ranked.sort_by(|x, y| y.total.partial_cmp(&x.total).unwrap_or(std::cmp::Ordering::Equal));
    let best = ranked
        .iter()
        .find(|c| c.verdict == Verdict::Better && c.violations.is_empty());
    match (best, base_cfg) {
        (Some(b), Some(_)) => {
            o.push_str(&format!(
                "- Parim piiranguid rikkumata konfiguratsioon: **{}**, skoor {:.1} (latentsus {:.0}, läbilaskevõime {:.0}).\n\n",
                b.id, b.total, b.lat, b.thr
            ));
            o.push_str("```sh\n");
            o.push_str(&all_cmds(&b.assign));
            o.push_str("\n```\n\n");
        }
        _ => o.push_str(
            "- **Ükski konfiguratsioon ei olnud mürast eristuvalt parem ilma piiranguid rikkumata.**\n\n",
        ),
    }

    o.push_str("## Koondskoor (baseline = 100)\n\n");
    let rows: Vec<Vec<String>> = base_cfg
        .into_iter()
        .chain(ranked.iter().copied())
        .map(|c| {
            vec![
                c.id.clone(),
                format!("{:.1}", c.total),
                format!("{:.1}–{:.1}", c.lo, c.hi),
                fmt(c.lat),
                fmt(c.thr),
                if c.id == "baseline" { "referents".into() } else { c.verdict.mark().into() },
                if c.violations.is_empty() { "".into() } else { c.violations.join("; ") },
                c.n.to_string(),
            ]
        })
        .collect();
    table(
        &mut o,
        &["konfiguratsioon", "skoor", "vahemik", "latentsus", "läbilaskev.", "hinnang", "piirangud", "n"],
        &rows,
    );

    o.push_str("## Parameetrite tundlikkus\n\n");
    let mut rows = Vec::new();
    for d in defs {
        let pts = param_points(a, d);
        if pts.len() < 2 {
            continue;
        }
        let lo = pts.iter().map(|p| p.1.total).fold(f64::INFINITY, f64::min);
        let hi = pts.iter().map(|p| p.1.total).fold(f64::NEG_INFINITY, f64::max);
        let line = pts
            .iter()
            .map(|(v, c)| {
                let tag = if c.id == "ref_on" || c.id == "baseline" { " (ref)" } else { "" };
                format!("{v}{tag}: {:.1}{}", c.total, c.verdict.sym())
            })
            .collect::<Vec<_>>()
            .join(", ");
        rows.push((hi - lo, vec![d.short.to_string(), format!("{:.1}", hi - lo), line]));
    }
    rows.sort_by(|x, y| y.0.partial_cmp(&x.0).unwrap_or(std::cmp::Ordering::Equal));
    let rows: Vec<Vec<String>> = rows
        .into_iter()
        .map(|(span, mut r)| {
            if span <= a.band {
                r[1].push_str(" (müras)");
            }
            r
        })
        .collect();
    table(&mut o, &["parameeter", "mõju ulatus", "väärtus: skoor"], &rows);

    o.push_str("## Reaktsiooniaja p99, µs (mediaan üle korduste; `*` = ületab müra)\n\n");
    let all: Vec<&CfgAgg> = base_cfg.into_iter().chain(ranked.iter().copied()).collect();
    let rows: Vec<Vec<String>> = all
        .iter()
        .map(|c| {
            let mut r = vec![c.id.clone()];
            for cl in CLASSES {
                r.push(cell(a, &c.med, &format!("{cl}.resp_p99")));
            }
            r
        })
        .collect();
    table(&mut o, &["konfiguratsioon", "ui", "kbd", "pipe", "phase"], &rows);

    o.push_str("## Saba ja ärkamine (infoks, skooris ei kasutata — liiga müratundlik)\n\n");
    let rows: Vec<Vec<String>> = all
        .iter()
        .map(|c| {
            vec![
                c.id.clone(),
                cell(a, &c.med, "ui.wake_p99"),
                cell(a, &c.med, "ui.resp_p999"),
                cell(a, &c.med, "ui.resp_max"),
                cell(a, &c.med, "pipe.resp_p999"),
            ]
        })
        .collect();
    table(&mut o, &["konfiguratsioon", "ui wake p99", "ui p99.9", "ui max", "pipe p99.9"], &rows);

    o.push_str("## Seisakud üle 100 ms (summa üle jooksude; sulgudes neist juba ärkamisel)\n\n");
    let rows: Vec<Vec<String>> = all
        .iter()
        .map(|c| {
            let mut r = vec![c.id.clone(), c.n.to_string()];
            for s in c.stalls {
                r.push(match s {
                    Some((t, wk)) if t > 0 => format!("{t} ({wk})"),
                    Some(_) => "0".into(),
                    None => "–".into(),
                });
            }
            r
        })
        .collect();
    table(&mut o, &["konfiguratsioon", "jookse", "ui", "kbd", "pipe", "phase"], &rows);
    o.push_str("Skoor seisakuid eraldi ei arvesta. Sulgudes olev arv = hilines juba protsessi enda ärkamine; ülejäänu tekkis pärast ärkamist (pipe'il: vastuse ootamisel).\n\n");

    o.push_str("## Ajajaotuse kvaliteet\n\n");
    let rows: Vec<Vec<String>> = all
        .iter()
        .map(|c| {
            vec![
                c.id.clone(),
                cell(a, &c.med, "thr"),
                cell(a, &c.med, "hog_cv"),
                cell(a, &c.med, "mh_ratio"),
                cell(a, &c.med, "ctx_s"),
                cell(a, &c.med, "cpu_util"),
            ]
        })
        .collect();
    table(
        &mut o,
        &["konfiguratsioon", "batch (tuuma)", "hog CV", "make/hog", "ctx vahetusi/s", "CPU kasutus"],
        &rows,
    );

    o.push_str("## Kuidas lugeda\n\n");
    o.push_str(&format!(
        "- Skoor = kaalutud geom. keskmine baseline'i suhtes; kaalud: ui {} kbd {} pipe {} phase {} läbilaskevõime {} õiglus {}.\n",
        w.ui, w.kbd, w.pipe, w.phase, w.thr, w.fair
    ));
    o.push_str("- `batch (tuuma)` = hog+make protsesside tehtud CPU-töö, väljendatud tuumades.\n");
    o.push_str("- `make/hog` = 80% tööajaga protsessi osa võrreldes puhta hog'iga; järsk tõus boonusega viitab, et poolbatch-protsessid teenivad boonust hog'ide arvelt.\n");
    o.push_str("- Läbivaatus muudab ühte parameetrit korraga; parameetrite koosmõju näitab ainult `combo` rida (kui see tekkis).\n");
    o
}
