# FreeBSD ULE Wakeup Bonus

An experimental modification of the FreeBSD ULE scheduler that targets the responsiveness of interactive workloads.

**Status:** generation 6, based on `releng/15.2`. Experimental; its performance has not yet been validated against stock ULE. It is not an implementation of EEVDF.

## Motivation

Desktop systems mix threads with very different needs: applications and window managers that sleep, wake and must run promptly, and background jobs that consume CPU for long periods. ULE already separates these through its interactivity score. This project adds an optional, bounded mechanism on top: a thread that sleeps voluntarily earns a temporary priority advantage, which it loses as it is charged CPU time. ULE's scheduling classes and run-queue structure are unchanged.

## Repository layout

| Path | Contents |
|---|---|
| `scheduler/sched_ule.c` | Complete modified `sys/kern/sched_ule.c` |
| `scheduler/ott-ule-gen6-15.2.diff` | The same change as a patch against `releng/15.2` |

## Building

Apply the patch to a `releng/15.2` source tree and build a kernel. Install it under a separate name so that the stock kernel remains available:

```sh
cd /usr/src
patch sys/kern/sched_ule.c < /path/to/ott-ule-gen6-15.2.diff
make -j"$(sysctl -n hw.ncpu)" buildkernel KERNCONF=GENERIC
make installkernel KERNCONF=GENERIC INSTKERNNAME=ott
nextboot -k ott
shutdown -r now
```

After the reboot, confirm which scheduler is running:

```sh
sysctl kern.sched.name kern.sched.ule.branch_version
```

Test in a virtual machine first.

## How it works

### Earning

On wakeup, a timeshare thread that slept at least `wakeup_bonus_slp_min` hardclock ticks earns `sleep time / wakeup_bonus_earn_ratio` of bonus, up to the CPU time of `wakeup_bonus_ticks` statclock ticks. With a ratio of 0, every qualifying wakeup refills the bonus completely. A newly created thread starts with no bonus, and the bonus is discarded when a thread leaves the timeshare class.

Sleep is measured in `hz` ticks and the cap in `stathz` ticks. For example, with `hz=1000`, `stathz=127`, a cap of 8 ticks (about 63 ms) and a ratio of 4, filling an empty bonus takes about 252 ms of accumulated sleep.

### Spending

The bonus is reduced by the statclock ticks charged to the thread, not by wall-clock time. Statclock accounting is sampled, so this approximates actual CPU time. A thread whose short bursts consistently fall between statclock ticks can be undercharged, a limitation that also applies to ULE's own runtime accounting.

If every sleep qualifies and the ratio is *k* > 0, the bonus grows over time only for a thread that runs less than a fraction 1/(1+*k*) of the time (20% for *k* = 4). With *k* = 0 there is no such bound.

### Priority

The priority improvement is proportional to the remaining bonus, rounded to the nearest level, with at most `wakeup_bonus_pri` levels. It never moves a thread out of its interactive or batch range, and at wakeup it never worsens the thread's active priority.

On wakeup, the active priority is updated before the thread is placed on a run queue. Note that with the default `kern.sched.ule.static_boost`, stock ULE already raises a sleeping batch thread to the best batch priority. The bonus therefore does not change the initial wakeup placement of batch threads. It takes effect once the thread's priority falls back to its user priority, for example on return to user space.

### Time-slice cap

`wakeup_bonus_slice_cap` limits the slice of a timeshare thread that holds at least one statclock tick of bonus. It requires `wakeup_bonus_ticks > 0` but works independently of `wakeup_bonus_pri`.

ULE already shortens slices as load rises. With `stathz=127`, the default slice is 12 ticks, divided by the number of other threads on the CPU's queue when there are two or more, with a floor of 2. A cap of 3 therefore has an effect only when that CPU's load is between 2 and 4 threads. At higher load, ULE's own slice is already 3 ticks or less.

## Configuration

All variables are under `kern.sched.ule`. The writable ones can also be set in `/boot/loader.conf`.

| Variable | Default | Range | Meaning |
|---|---:|---|---|
| `wakeup_bonus_ticks` | 0 | 0–1000 | Maximum bonus in statclock ticks; 0 disables the mechanism |
| `wakeup_bonus_pri` | 4 | 0 to timeshare range − 1 | Priority levels granted by a full bonus |
| `wakeup_bonus_slp_min` | 2 | 0 or more | Minimum sleep, in hardclock ticks, that earns bonus |
| `wakeup_bonus_earn_ratio` | 4 | 0–1000 | *k*: sleeping for *t* earns *t*/*k*; 0 means full refill |
| `wakeup_bonus_slice_cap` | 0 | 0 or more | Slice cap in statclock ticks; 0 disables it |
| `branch_version` | — | read-only | Generation, base branch and feature list |

An experimental starting point, not a recommendation:

```sh
sysctl kern.sched.ule.wakeup_bonus_ticks=8
sysctl kern.sched.ule.wakeup_bonus_slice_cap=3
```

## Differences from stock ULE at default settings

With `wakeup_bonus_ticks=0`, the bonus and the slice cap are inactive. Two fixes remain in effect:

- **Long sleeps:** the accounted sleep time is clamped, preventing an integer overflow after roughly 70 minutes of sleep at `hz=1000`.
- **Minimum slice:** `sched_slice_min` is kept at 1 or more during boot-time initialization.

The patch also adds a field to the per-thread scheduler data, new sysctls and two DTrace probes. Use an unmodified 15.2 kernel as the performance baseline.

## Observability

Two SDT probes show whether the mechanism is active under a given workload:

```sh
dtrace -n 'sched:::ott-earn { @["earn"] = count(); }
    sched:::ott-boost { @["boost", args[1]] = count(); }'
```

`ott-earn` reports the thread, the clamped sleep in `hz` ticks and the resulting bonus. `ott-boost` reports the thread, its new priority and the remaining bonus. The bonus is in internal fixed-point units (`hz` ticks × 1024).

## Evaluation

No results are claimed for this generation yet. Planned method:

- Compare against a clean stock 15.2 kernel on identical hardware and settings.
- Change one parameter at a time and repeat every run.
- Separate run-queue waiting time from timer and wakeup overhead.
- Report latency percentiles (p50 to p99.9 and maximum) together with batch throughput, fairness and context-switch rate.
- Treat tail latencies measured in virtual machines with caution, and confirm them on physical hardware.

The userspace benchmark and the mathematical model used during development are not yet published in this repository.

## Future work

Validation of generation 6 comes first. Later, separate steps may cover CPU placement and SMT awareness, migration cost, fairness measurement and staged EEVDF concepts.

## License

`sched_ule.c` is derived from FreeBSD and keeps its original BSD-2-Clause copyright notice. See [LICENSE](LICENSE) for the license of this project's additions.
