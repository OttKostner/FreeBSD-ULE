# FreeBSD ULE Scheduler Enhancements

**An experimental enhancement to the FreeBSD ULE scheduler, focused on interactive responsiveness.**

## Project Goal

The goal of this project is to improve the FreeBSD ULE scheduler so that it provides better responsiveness for interactive workloads, particularly desktop environments.

Modern desktop systems run a mixture of workloads with very different scheduling requirements:

- Interactive applications that frequently wake up to process user input and system events.
- Window managers, desktop shells and graphical services that need predictable response times.
- Background tasks that perform sustained CPU-intensive work.
- System services that alternate between short periods of execution and relatively long periods of sleep.

The standard ULE scheduler already includes mechanisms for recognizing interactive workloads and adjusting thread priorities accordingly. This project explores an additional mechanism that makes wakeup responsiveness more configurable and adaptive, while preserving ULE's existing scheduling classes and fairness mechanisms.

The main idea is to reward threads that voluntarily sleep and subsequently wake up, giving them a temporary priority advantage that gradually disappears as they consume CPU time.

The implementation is based on the FreeBSD 15.2 ULE scheduler (`releng/15.2`).

## Current Implementation

The current development version is **Generation 6**.

It introduces an optional, configurable wakeup bonus mechanism on top of the original ULE scheduling logic.

### Wakeup bonus

A thread can earn a temporary scheduling bonus when it wakes up after sleeping for a sufficiently long period.

The amount of bonus earned depends on the sleep duration and the configured earning ratio. The accumulated bonus is capped at a configurable maximum.

The bonus has two effects:

1. It can temporarily improve the thread's scheduling priority.
2. It can optionally reduce the maximum time slice while the bonus remains active.

The bonus is consumed according to actual CPU execution time, rather than wall-clock time. Consequently, a thread cannot retain its scheduling advantage indefinitely simply by remaining runnable.

### Priority handling

The bonus is applied before the thread is inserted into a run queue.

The implementation is designed to preserve the existing ULE priority model:

- The bonus can improve a thread's priority, but cannot make its active priority worse.
- A batch thread remains within the batch priority range.
- An interactive thread remains within the interactive priority range.
- The bonus does not move a thread between ULE scheduling classes.
- Any remaining bonus is discarded when a thread leaves the timeshare scheduling class.

Generation 6 also handles the case where a thread wakes up within the same scheduler tick while still having an unconsumed bonus. This ensures that an existing bonus is not ignored merely because the wakeup occurred within the same tick.

### Time-slice control

An optional time-slice cap can be applied while a thread has an active wakeup bonus.

This allows interactive threads to receive shorter execution intervals under contention, potentially improving responsiveness for other runnable threads.

The cap is independent of the priority bonus and can be enabled or disabled separately.

### Compatibility and safety considerations

The wakeup bonus is disabled by default.

With the bonus disabled and the slice cap set to zero, the intention is to preserve the original ULE scheduling behavior. The implementation also includes safeguards for long sleep intervals and ensures that the minimum scheduler slice does not become zero during initialization.

These changes do not make the implementation completely identical to an unmodified FreeBSD kernel. A clean stock kernel remains necessary as the reference baseline for performance comparisons.

## Configuration

The implementation introduces the following sysctl variables under:

`kern.sched.ule`

| Variable | Default | Description |
|---|---:|---|
| `wakeup_bonus_ticks` | `0` | Maximum wakeup bonus, expressed in statclock ticks of CPU execution time. |
| `wakeup_bonus_pri` | `4` | Maximum number of priority levels granted by a full wakeup bonus. |
| `wakeup_bonus_slp_min` | `2` | Minimum sleep duration, in hardclock ticks, required to earn a bonus. |
| `wakeup_bonus_earn_ratio` | `4` | Determines how much bonus is earned relative to sleep duration. |
| `wakeup_bonus_slice_cap` | `0` | Maximum time slice, in statclock ticks, while a bonus is active. Zero disables the cap. |
| `branch_version` | Read-only | Identifies the current ULE generation and included features. |

### `wakeup_bonus_ticks`

Controls the maximum amount of wakeup bonus a thread can accumulate.

The value is expressed in statclock ticks of CPU execution time.

- `0` disables the wakeup bonus mechanism.
- A positive value enables bonus accumulation.
- The maximum accepted value is `1000`.

The bonus is consumed as the thread executes. For example, a thread with an accumulated bonus of 8 ticks will gradually lose that advantage as it receives CPU time.

### `wakeup_bonus_pri`

Defines the maximum priority improvement granted by a fully accumulated bonus.

The default value is `4`.

A larger value allows a stronger temporary priority advantage. The actual improvement is proportional to the remaining bonus, and is limited so that the thread cannot cross its existing interactive or batch priority range.

The maximum accepted value is determined by the available ULE timeshare priority range.

### `wakeup_bonus_slp_min`

Defines the minimum sleep duration required to earn a wakeup bonus.

The value is expressed in hardclock (`hz`) ticks.

The default is `2`.

This threshold prevents extremely short sleep intervals from continuously generating bonus credit.

### `wakeup_bonus_earn_ratio`

Controls the rate at which a thread earns bonus credit.

The default value is `4`.

The interpretation is:

- `0`: Every qualifying wakeup replenishes the bonus to its full configured value.
- `1`: Sleeping for one tick earns one tick of bonus.
- `4`: Sleeping for four ticks earns one tick of bonus.
- `8`: Sleeping for eight ticks earns one tick of bonus.

Accumulation is capped by `wakeup_bonus_ticks`.

A higher ratio makes the mechanism more conservative: a thread must sleep longer to accumulate the same amount of bonus.

The ratio therefore provides a way to balance responsiveness against sustained CPU consumption.

### `wakeup_bonus_slice_cap`

Optionally limits the time slice of a thread while it has an active wakeup bonus.

The value is expressed in statclock ticks.

- `0`: Disabled.
- `3`: Limits the time slice to 3 statclock ticks while the bonus is active.

For example, the following setting enables a three-tick slice cap:

```sh
sysctl kern.sched.ule.wakeup_bonus_slice_cap=3
```

The cap is applied only when the thread has at least one full statclock tick of unconsumed bonus remaining. It does not affect idle or interrupt threads.

The default value is `0`, so the slice cap is disabled unless explicitly configured.

### `branch_version`

A read-only identifier describing the active implementation.

The current Generation 6 implementation reports a version identifying:

- The FreeBSD 15.2 base.
- Wakeup bonus applied before enqueue.
- Priority improvement without lowering an existing active priority.
- Priority-class boundaries.
- Proportional bonus earning.
- Optional time-slice cap.
- Same-tick wakeup synchronization.
- Bonus reset when leaving the timeshare class.
- Long-sleep accounting protection.
- Minimum time-slice protection.

The value can be queried with:

```sh
sysctl kern.sched.ule.branch_version
```

## Example Configuration

The following is an experimental configuration, not a recommended universal setting:

```sh
sysctl kern.sched.ule.wakeup_bonus_ticks=8
sysctl kern.sched.ule.wakeup_bonus_pri=4
sysctl kern.sched.ule.wakeup_bonus_slp_min=2
sysctl kern.sched.ule.wakeup_bonus_earn_ratio=4
sysctl kern.sched.ule.wakeup_bonus_slice_cap=3
```

These values enable a bounded wakeup bonus, require at least two hardclock ticks of sleep, and limit the time slice while the bonus remains active.

Actual results depend on CPU topology, system load, clock frequency, workload characteristics and other scheduler parameters.

The defaults are intentionally conservative:

```text
kern.sched.ule.wakeup_bonus_ticks=0
kern.sched.ule.wakeup_bonus_pri=4
kern.sched.ule.wakeup_bonus_slp_min=2
kern.sched.ule.wakeup_bonus_earn_ratio=4
kern.sched.ule.wakeup_bonus_slice_cap=0
```

## Benchmarking

The project includes a small Rust-based userspace benchmark, `sched-bench`.

Its purpose is to compare scheduler behavior under a controlled mixture of interactive and CPU-intensive workloads.

It creates two types of threads:

**Interactive threads**

- Sleep for a configurable period.
- Wake up and execute a short simulated event-handling workload.
- Measure the difference between the requested and actual wakeup time.

**Batch threads**

- Continuously execute CPU-intensive work.
- Count completed iterations.
- Provide an indication of how evenly CPU time is distributed among competing threads.

The benchmark reports interactive wakeup overshoot percentiles:

- p50
- p90
- p99
- p99.9
- Maximum

It also reports batch workload statistics, including the coefficient of variation (CV) of completed iterations.

A lower wakeup latency is desirable, but it must not come at the cost of unacceptable batch starvation or reduced overall throughput.

### Example

```sh
sched-bench \
    --label baseline \
    --batch 48 \
    --interactive 8 \
    --duration-secs 60 \
    --period-ms 10 \
    --warmup-secs 3 \
    --out-csv results.csv
```

The benchmark is intended for comparative testing. Its wakeup measurement includes both timer granularity and scheduler run-queue waiting time; it does not isolate those components.

For reliable comparisons:

- Use the same workload and benchmark parameters.
- Keep CPU topology and system configuration unchanged.
- Repeat each test several times.
- Compare percentile distributions rather than relying only on averages.
- Monitor batch fairness and throughput alongside interactive latency.
- Use a clean stock FreeBSD 15.2 kernel as the reference baseline.

The benchmark does not currently pin threads to individual CPUs. CPU affinity and topology-specific experiments can be added when needed.

## Mathematical Model

The project also includes a Rust library that models parts of the ULE scheduling algorithms.

It provides deterministic implementations and tests for:

- ULE interactivity score calculation.
- Interactivity history updates and decay.
- Priority offset calculations.
- Load-dependent time-slice calculation.
- Experimental hysteresis-based classification.
- EWMA-based short-term interactivity estimation.
- Thread-specific time-slice experiments.

This model is intended to explore and validate scheduling algorithms before implementing them in kernel code.

It is not a complete simulation of the FreeBSD scheduler. In particular, the current mathematical model does not yet reproduce the complete Generation 6 wakeup-bonus lifecycle.

## Development Status

**Current version: ULE Generation 6**

The project is experimental and is being developed incrementally.

The current implementation focuses on improving interactive wakeup behavior without replacing ULE's existing scheduling architecture.

The next development steps include:

1. Validate Generation 6 under different workloads and system loads.
2. Compare results against an unmodified FreeBSD 15.2 kernel.
3. Evaluate the effect of wakeup bonus parameters on interactive latency.
4. Measure batch CPU distribution, throughput and context-switch overhead.
5. Investigate priority propagation and bonus-decay behavior under real workloads.
6. Explore further improvements to CPU placement and scheduling fairness only after the current changes have been validated.

Testing is performed in virtual machines before moving to physical hardware. Virtualization can introduce substantial timing noise, so physical-system measurements are also important.

## Design Principles

The project follows several principles:

- **Preserve ULE:** Improve existing mechanisms rather than replace the scheduler wholesale.
- **Incremental development:** Make small, independently testable changes.
- **Measurable results:** Evaluate changes using repeatable benchmarks.
- **Interactive responsiveness:** Prioritize the latency of tasks that frequently sleep and wake up.
- **Fairness:** Avoid improving interactive latency by allowing sustained CPU consumers to starve.
- **Configurability:** Keep experimental mechanisms independently tunable through sysctl.
- **Conservative defaults:** New mechanisms should remain disabled unless explicitly enabled.

## Scope and Future Research

The current wakeup-bonus mechanism is a priority and time-slice enhancement layered on top of ULE. It is not an implementation of EEVDF.

Future research may explore:

- More advanced interactive workload classification.
- Improved handling of short-term versus long-term CPU usage.
- CPU topology and SMT-aware placement decisions.
- Migration costs and cache affinity.
- More precise fairness measurements under mixed workloads.
- EEVDF-inspired scheduling concepts, where appropriate.

Any such changes will be evaluated independently to avoid introducing unnecessary complexity before the current implementation has been validated.

## License

The scheduler implementation is derived from the FreeBSD ULE scheduler and retains its applicable source-file licensing and copyright notices.
