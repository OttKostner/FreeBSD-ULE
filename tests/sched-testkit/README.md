# sched-testkit

Kaks Rust crate't ULE (FreeBSD `sched_ule.c`) interaktiivsuse-parenduste
katsetamiseks **enne** kerneli koodi puutumist, järjestatud riski järgi.

## Tier 0 — sysctl ise (pole selles kitis, aga tee see esimesena)

Enne mistahes koodimuudatust: `kern.sched.ule.interact`,
`kern.sched.ule.preempt_thresh`, `kern.sched.ule.slice`,
`kern.sched.ule.steal_thresh` on runtime-tuunitavad sysctl'id. Muuda,
mõõda `sched-bench`-iga, tagasta `sysctl -w` vana väärtusega. Ei
reboot'i, ei riski.

## Tier 1 — `sched-model` (nullriskiga, kerneliväline)

Puhas Rust port `sched_interact_score()`, `sched_interact_update()`,
`tdq_slice()` aritmeetikast + käsitsi kirjutatud property-testid
(seemnestatud PRNG, std-only, väliseid sõltuvusi pole). Siin saab
katsetada algoritmilisi ideid (hüsterees, lõimipõhine kvant,
EWMA-lagunemine) enne C-koodi kirjutamist.

```
cd sched-model && cargo test
```

10 testi, sh kaks huvitavat leidu, mis tulid testide kirjutamisel välja:

- (KEHTIB AINULT vanema `sched_source.c` vormi kohta, mida mudel portis; 15.2 `imax(sched_slice_min, …)` vormis on null välistatud)
  `tdq_slice_can_hit_zero_at_moderate_load` — baseline `tdq_slice()`
  saab tagastada **0 tikki**, kui `sched_slice` on käsitsi väga
  madalale keeratud (nt katsetamaks väiksemat kvanti) ja süsteemikoormus
  jääb vahemikku 2..`SCHED_SLICE_MIN_DIVISOR`. Vaikeväärtustega ei
  juhtu, aga kui katsetad `kern.sched.ule.slice` alandamist, jälgi seda.
- `score_plateaus_at_half_once_runtime_dominates` — doc2 "kalju, mitte
  gradient" täpsustus: piiril (`runtime≈slptime`) valem on tegelikult
  järjepidev; päris probleem on **platoo** pärast piiri — 20ms vs 1ms
  ja 20000ms vs 1ms töö/uni annavad täpselt sama skoori (50).

## Tier 2 — `sched-bench` (kasutajaruumi mõõteriist, päris masinal/VM-is)

Std-only binaar, mis mõõdab (a) interaktiivsete lõimede
ärkamislatentsi (`sleep` ülejääk, cyclictest-laadne metoodika) ja
(b) CPU-mahukate lõimede õiglust (iteratsioone lõime kohta,
variatsioonikoefitsient). Ei vaja privileege, ei puuduta kernelit.

```
cd sched-bench && cargo build --release
./target/release/sched-bench --label baseline --batch 4 --interactive 4 \
    --duration-secs 20 --period-ms 8 --trials 5 --out-csv results.csv
```

`--trials N` kordab sama konfiguratsiooni N korda ja trükib lõpus
**müraPõranda**: mediaani + vahemiku p50/p99/p99.9/max ja batch-CV
üle trial'ide. **Tee seda alati enne**, kui hakkad kahte erinevat
konfiguratsiooni võrdlema — kui A ja B erinevus jääb sama suureks
kui trial'ide omavaheline kõikumine, pole erinevus usaldatav.

Tööriist hoiatab automaatselt ka siis, kui `batch+interactive ≤ ncpu`
(kontentsiooni pole tagatud) või kui p99/p99.9 põhineb liiga vähestel
näidistel (n.ö `n × (1-p)` reegel — p99.9 vajab tuhandeid näidiseid).

`results.csv` kogub kokkuvõtte-read (üks trial kohta) võrdlemiseks.

## v2: wakeup-delay vs dispatch-delay lahutus

`--reference N` lisab N dedikeeritud lõime, mis jooksevad kogu programmi
kestel (üle kõigi trial'ide), sama perioodiga mis interactive lõimed.
Kui need on pinnitud MUUST koormusest eraldi tuumale (soovitavalt sama
`--reference-cpu`-ga, mis kutsub automaatselt `cpuset -l <cpu> -t <tid>`
välja — vt allpool), on nende ülejääk ligikaudu **puhas wakeup-delay**
(taimeri/hüperviisori fire-latents), kuna miski ei konkureeri nendega
CPU pärast. Iga trial'i jaoks trükitakse:

```
sched-bench --label test --batch 48 --interactive 8 --reference 1 \
    --reference-cpu 10 --duration-secs 60 --period-ms 10 \
    --warmup-secs 3 --trials 8 --out-csv results.csv
```

- **Interaktiivne (contended)**: nagu enne — wakeup + dispatch kokku.
- **Referents (isoleeritud)**: ligikaudu ainult wakeup-delay.
- **Tuletatud dispatch-delay**: `contended - referents` samal ajaaknal
  (soojendus-nihkega joondatud) — statistiline lähend, MITTE otsene
  per-sündmuse mõõtmine.

Ilma `--reference-cpu`-ta trükitakse iga referentslõime TID
(`pthread_getthreadid_np()`, ainult FreeBSD), mille saab käsitsi
`cpuset -l <cpu> -t <tid>` pinnida. Tööriist teadlikult VÄLDIB
`cpuset_t` binaarpaigutuse käsitsi FFI-sse kodeerimist (riskantne,
kontrollimatu ilma reaalse FreeBSD masinata) ja kutsub selle asemel
välja päris `cpuset(1)` binaari.

**KRIITILINE:** `--reference-cpu` üksi EI PIISA isolatsiooniks —
see pinnib referentslõime sellele CPU-le, aga ei RESERVEERI seda
CPU-d teiste (batch/interactive) lõimede eest. Esimesel füüsilise
masina testil nägime täpselt seda: referents oli 11-300× HULLEM kui
contended, kuna miski muu (host'i enda ULE poolt vabalt jaotatud
batch-lõimed) sattus samale CPU-le ja selle SMT-õele. Kasuta
**alati koos** `--pin-process`-iga:

```sh
./target/release/sched-bench --label test --batch 48 --interactive 8 \
    --reference 1 --reference-cpu 10 \
    --pin-process 0,1,2,3,4,5,6,7,8,9 \
    --duration-secs 60 --period-ms 10 --warmup-secs 3 --trials 8
```

`--pin-process "<CPU-loend>"` piirab kogu protsessi (seega kõiki
batch/interactive lõimi, mis pärivad selle vaikeafiinsuse) neile
CPU-dele, EI TOHI sisaldada reference-CPU-sid ega nende SMT-õdesid.
Rakendub alles pärast seda, kui referentslõim on juba oma spetsiifilise
pinni saanud (kood: `spawn_reference()` enne, `--pin-process` pärast),
et thread-taseme override ei kaoks. Tööriist trükib ka
`cpuset -g -p <PID>` väljundi kontrolliks — vaata seda üle, ära usalda
ainult "õnnestus" teadet.

`--hist-us "10,25,50,100,250,1000,5000,10000,25000"` (vaikeväärtus
näidatud) trükib iga trial'i kohta, mitu näidist ületab iga läve —
aitab kohe eristada "pikk aga pidev saba" (palju näidiseid keskmistes
lävendites) vs "harvad katastroofilised outlier'id" (peaaegu kõik
näidised madalas lävendis, mõni üksik väga kõrges).



Hüperviisori enda vCPU-ajastamine lisab müra, mis on tihti suurusjärgu
võrra suurem kui see, mida guest-kerneli ULE-muudatus ise tekitab.
Enne A/B võrdlemist:

1. **Host: pinni VM kindlatele tuumadele.** `procstat -t <VBoxHeadless PID>`
   näitab EMT-lõimed; `cpuset -l <tuumad> -p <pid>` kinnitab kogu
   protsessi neile, host ei tohi neid testi ajal jagada.
2. **Host: kontrolli C-state sügavust.** `sysctl dev.cpu.0.cx_lowest` —
   kui sügavam kui `C1`, alanda testi ajaks (`sysctl dev.cpu.N.cx_lowest=C1`
   kõigile pinnitud tuumadele). Sügav idle-uni on ise mikro-millisekundite
   ärkamislatents, enne kui VM üldse mängu tuleb.
3. **Host: `service powerd stop`** testi ajaks (väldib sagedusülemineku
   latentsi).
4. **VBoxManage:** `--nestedpaging on --vtxvpid on --largepages on --ioapic on`,
   ja kaalu ebavajalike seadmete väljalülitamist (`--audio-driver none`,
   `--usb off`).
5. **Guest (kui FreeBSD ULE): `kern.sched.ule.idlespinthresh`.**
   `sched_ule_idletd()` (rida 2301) laseb tühjal tuumal enne `cpu_idle()`
   (= HLT = VM-exit = host peab hiljem vCPU uuesti ajastama) kuni
   `sched_idlespins` (vaikimisi 10000) korda spinnida, aga ainult kui
   `switchcnt > sched_idlespinthresh` (vaikimisi ~157). Alanda seda
   läve (`sysctl kern.sched.ule.idlespinthresh=0`), et vCPU spinniks
   HLT-i asemel — väldib VM-exit/taasajastamise ringi, hinnaks host-CPU
   kulu jõude ajal. Elav sysctl, tühistatav, sobib lühikeseks seansiks.

Piirangud (loe `sched-bench/src/main.rs` doc-kommentaari algust): mõõdab
taimeri+run-queue latentsi kokku, mitte puhast run-queue ooteaega; pole
CPU-afiinsust kinnitatud (tee see väliselt, punkt 1 ülal). Sobib
**suhtelise** A/B võrdluse jaoks, mitte absoluutsete numbrite tsiteerimiseks.

## Tier 3 — päris kerneli patch (SELLEST KITIST VÄLJAS)

Alles pärast Tier 0-2: minimaalne C-patch (nt `tdq_slice_thread()`
lisamine), testitud **ühekordselt kasutatavas bhyve/qemu VM-is**
snapshot'iga enne boot'i, mitte pärismasinal. Hoia stock-kernel
alternatiivse boot-kirjena (`bectl`/loader.conf), et halva patchi
korral saaks kohe eelmisesse boot environment'i tagasi minna.

## `sched-sweep` — automaatne sysctl-läbivaatus ja koondskoor

Üks käsk: loob sünteetilise interaktiivse keskkonna paljude päris
protsessidega, muudab `kern.sched.ule.wakeup_bonus_*` väärtusi ükshaaval ja
annab iga konfiguratsiooni kohta ühe skoori (baseline = bonus väljas = 100).

```sh
cargo build --release -p sched-sweep
./target/release/sched-sweep --list-plan          # plaan ja kestus, midagi ei muuda
./target/release/sched-sweep --quick              # root; kiire ülevaade
./target/release/sched-sweep                      # root; täismaht
./target/release/sched-sweep --groups bonus,stock # lisaks preempt_thresh, interact, slice, steal_thresh
./target/release/sched-sweep --sweep pri=4,6,8 --sweep ticks=16 --repeats 6   # sihitud kordus
./target/release/sched-sweep --report-only DIR/runs.csv
```

Käivita `tmux`-is (või `nohup ... --yes`): SSH katkemine lõpetab programmi
(sysctl'id taastatakse, aruande saab hiljem `--report-only` abil).
Mõõtmise ajaks `service powerd stop` ja muu koormus kinni.

Väljundkaustas: `report.md`, `runs.csv` (iga jooks kohe kettale),
`meta.txt`, `restore.sh` (algväärtused, kirjutatud enne esimest muudatust).

Skoor = kaalutud geomeetriline keskmine: interaktiivsete klasside p99
reaktsiooniaeg (ui 0.25, kbd 0.15, pipe 0.15, phase 0.15), batch'i
läbilaskevõime (0.20) ja hog-protsesside õiglus (0.10). `100 ± X` usaldusriba
tuleb baseline'i enda kordustest; selle sisse jääv erinevus pole tõend.
Kontroll ilma sysctl'e puutumata: `--dry-run` (numbrid ei tähenda midagi).

`pipe` ja `kbd` töötavad suletud ahelas (uus sündmus planeeritakse alles
pärast eelmise lõppu), esimene jooks on soojendus ja visatakse ära ning
baseline on täpselt 100. Üle 100 ms seisakud loetakse eraldi tabelisse.
Enne seda muudatust tehtud jooksude pipe/kbd numbrid EI OLE uutega
võrreldavad.

