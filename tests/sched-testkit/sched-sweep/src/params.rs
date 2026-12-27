//! Hallatavate sysctl-ide tabel ja konfiguratsioonide genereerimine.
//!
//! Põhimõte ("üks muutuja korraga"):
//!   baseline  = algseis, wakeup-bonus VÄLJAS (ticks=0, slice_cap=0), kõik
//!               muu algväärtustel;
//!   ref_on    = baseline + bonus sisse lülitatud referentsväärtustega
//!               (slice_cap=0, st puhas prioriteediboonus);
//!   sweepid   = ref_on, millest ÜKS bonus-parameeter on muudetud;
//!   stock     = (valikuline) baseline, millest ÜKS tavaline ULE tunable on
//!               muudetud.

use std::collections::BTreeMap;

pub const PREFIX: &str = "kern.sched.ule.";

pub type Assign = BTreeMap<String, i64>;

pub struct ParamDef {
    pub name: &'static str,
    pub short: &'static str,
    pub group: &'static str, // "bonus" | "stock"
    pub sweep: &'static [i64],
    pub reference: Option<i64>, // bonus-grupis ref_on väärtus
    pub baseline: Option<i64>,  // baseline'i ülekirjutus (None = algväärtus)
}

pub fn defs() -> Vec<ParamDef> {
    vec![
        ParamDef { name: "wakeup_bonus_ticks", short: "ticks", group: "bonus",
            sweep: &[4, 8, 16, 32, 64], reference: Some(16), baseline: Some(0) },
        ParamDef { name: "wakeup_bonus_pri", short: "pri", group: "bonus",
            sweep: &[1, 2, 4, 8, 16], reference: Some(4), baseline: None },
        ParamDef { name: "wakeup_bonus_slp_min", short: "slp_min", group: "bonus",
            sweep: &[1, 2, 4, 8], reference: Some(2), baseline: None },
        ParamDef { name: "wakeup_bonus_earn_ratio", short: "earn_ratio", group: "bonus",
            sweep: &[0, 1, 2, 4, 8, 16], reference: Some(4), baseline: None },
        ParamDef { name: "wakeup_bonus_slice_cap", short: "slice_cap", group: "bonus",
            sweep: &[0, 1, 2, 3, 6], reference: Some(0), baseline: Some(0) },
        ParamDef { name: "preempt_thresh", short: "preempt_thresh", group: "stock",
            sweep: &[24, 48, 80, 120, 224], reference: None, baseline: None },
        ParamDef { name: "interact", short: "interact", group: "stock",
            sweep: &[10, 20, 40, 50], reference: None, baseline: None },
        ParamDef { name: "slice", short: "slice", group: "stock",
            sweep: &[6, 8, 18, 24], reference: None, baseline: None },
        ParamDef { name: "steal_thresh", short: "steal_thresh", group: "stock",
            sweep: &[1, 3], reference: None, baseline: None },
    ]
}

pub fn find<'a>(defs: &'a [ParamDef], key: &str) -> Option<&'a ParamDef> {
    let k = key.trim().trim_start_matches(PREFIX);
    defs.iter().find(|d| d.name == k || d.short == k)
}

#[derive(Clone)]
pub struct Cfg {
    pub id: String,
    pub assign: Assign,
}

pub struct Built {
    pub baseline: Cfg,
    pub ref_on: Option<Cfg>,
    pub sweeps: Vec<Cfg>,
}

fn trim_quick(v: &[i64]) -> Vec<i64> {
    if v.len() <= 3 {
        return v.to_vec();
    }
    let mut out = vec![v[0], v[v.len() / 2], v[v.len() - 1]];
    out.dedup();
    out
}

/// `orig` sisaldab AINULT neid parameetreid, mis selles kernelis olemas on.
pub fn build(
    defs: &[ParamDef],
    orig: &Assign,
    groups: &[String],
    sweep_ov: &[(String, Vec<i64>)],
    ref_ov: &[(String, i64)],
    quick: bool,
) -> Built {
    let mut baseline = orig.clone();
    for d in defs {
        if let (Some(b), true) = (d.baseline, orig.contains_key(d.name)) {
            baseline.insert(d.name.to_string(), b);
        }
    }

    let sweep_of = |d: &ParamDef| -> Vec<i64> {
        let mut v: Vec<i64> = d.sweep.to_vec();
        for (k, vals) in sweep_ov {
            if find(defs, k).map(|x| x.name) == Some(d.name) {
                v = vals.clone();
            }
        }
        if quick {
            v = trim_quick(&v);
        }
        v
    };
    let ref_of = |d: &ParamDef| -> Option<i64> {
        for (k, val) in ref_ov {
            if find(defs, k).map(|x| x.name) == Some(d.name) {
                return Some(*val);
            }
        }
        d.reference
    };

    let mut sweeps = Vec::new();
    let mut ref_on = None;

    if groups.iter().any(|g| g == "bonus") && orig.contains_key("wakeup_bonus_ticks") {
        let mut r = baseline.clone();
        for d in defs.iter().filter(|d| d.group == "bonus" && orig.contains_key(d.name)) {
            if let Some(v) = ref_of(d) {
                r.insert(d.name.to_string(), v);
            }
        }
        for d in defs.iter().filter(|d| d.group == "bonus" && orig.contains_key(d.name)) {
            let rv = r[d.name];
            for v in sweep_of(d) {
                if v == rv {
                    continue;
                }
                let mut a = r.clone();
                a.insert(d.name.to_string(), v);
                sweeps.push(Cfg { id: format!("{}={}", d.short, v), assign: a });
            }
        }
        ref_on = Some(Cfg { id: "ref_on".into(), assign: r });
    }

    if groups.iter().any(|g| g == "stock") {
        for d in defs.iter().filter(|d| d.group == "stock" && orig.contains_key(d.name)) {
            let ov = orig[d.name];
            for v in sweep_of(d) {
                if v == ov {
                    continue;
                }
                let mut a = baseline.clone();
                a.insert(d.name.to_string(), v);
                sweeps.push(Cfg { id: format!("stock:{}={}", d.short, v), assign: a });
            }
        }
    }

    Built { baseline: Cfg { id: "baseline".into(), assign: baseline }, ref_on, sweeps }
}

pub fn assign_str(a: &Assign) -> String {
    a.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(";")
}

pub fn parse_assign(s: &str) -> Assign {
    let mut a = Assign::new();
    for p in s.split(';') {
        if let Some((k, v)) = p.split_once('=') {
            if let Ok(v) = v.parse() {
                a.insert(k.to_string(), v);
            }
        }
    }
    a
}
