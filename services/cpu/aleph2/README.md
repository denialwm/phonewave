# aleph2

aleph2 is a sched_ext CPU scheduler for phones. It finds frames by wakeup causality, remembers for every thread how much CPU service its part of a frame took, and runs each job on the energy-optimal clock schedule for a job of unknown size that still meets the frame's deadline.

Every phone runs it: the `aleph2` package's `aleph2.service` starts it when
the kernel has sched_ext and BTF, which perpetua's `mobile.config` turns on.
Without them the kernel keeps its own scheduler. When the kernel ends it (a
stalled task, an error), the service starts it again, at most three times in
ten minutes.

```sh
make                      # build/aleph2, for AArch64 (image/pack aleph2 packages it)
aleph2                    # balanced: frame threads on the main cluster, prime for heavy load
aleph2 -K 0               # no critical-path placement (default 2 threads)
aleph2 -e performance     # frame threads that ask for speed 400 go to the prime cores first
aleph2 -p                 # inspect discovered clusters, operating points and pace weights
aleph2 -s 5               # attach and print approximate event counts
aleph2 -F                 # disable frame pacing
aleph2 -C                 # leave the kernel's full-scale clock targets in place
aleph2 -Q                 # disable the adaptive idle-exit latency request
aleph2 -u                 # place tasks without their utilization clamps (sched_setattr uclamp)
aleph2 -P                 # the waker does not set the woken task's clock
aleph2 -m 8 -k 32         # plan margin and largest tail reserve, in 1/256 (the defaults)
aleph2 -3                 # turn 3's rules, before the tuning against stock Android
aleph2 -D 20              # every 20 s, the threads that asked for the most speed
aleph2 -a 1.7             # power curve exponent, instead of the energy model's
```

## Frames by causality

A root learns its period from external wakes between 2 and 50 ms apart. A recent wake of a thread in its process allows acquisition after two consistent intervals. A solitary thread needs ten. An established period can survive missed beats. A monotonic timer wake with at most 1 ms slack supplies the intended start time when the optional `hrtimer_wakeup` probe is available.

A root whose frames take longer than its real period skips beats and looks like a root with twice the period, and a plan made for that period keeps it there. So the first six frames after acquisition run flat out: if the period was a skipped one, the root now wakes on the real grid. A regular root that wakes at 1/2, 1/3 or 1/4 of its period (once while it runs flat out, otherwise twice in a row) takes that period: the samples of the real grid used to count as bad ones and threw the root back to irregular, where the slow clock skipped beats again. A root locked on a period also runs two frames flat out every 128 frames, twice as long after every check that found nothing, up to 4096, so a root that locked onto a skipped period later gets out too.

A root that goes idle, as an app does between two scrolls, keeps its period and its path history for up to 30 s: a wake more than four beats after the last one is a pause, not skipped beats, however short. The first wake after it is planned as a frame at once, and the next wake confirms the period or ends it.

Each running member accumulates elapsed CPU time multiplied by the current frequency and capacity scales (service). A wake within the process carries the frame identity and the service along that path. At a join the receiver keeps the longer path. A member going to sleep reports path length and finish time to the root.

Every member has its own deadline. The root's is the next beat less the margin (`-m`). A thread woken into the frame gets its waker's deadline less one and a half times the waker's tail: the service the waker did, in past frames, after it was last woken by a thread it had started.

## The clock inside a frame: PACE

Every member remembers what its path came to in its last 8 frames, and the longest in the last 128 to 256. From these it runs the schedule that spends the least expected energy on a job of unknown size and still finishes the longest known one in time: with S(x) the share of past paths longer than x, speed proportional to S^(-1/alpha) (Lorch and Smith's PACE). alpha is the exponent of power over speed, fitted at load time to the phone's energy model (1.72 on nx809j). The job starts slow, while it is probably short, and speeds up with every remembered job it outlives. Beyond the longest known path it runs flat out.

The schedule is solved again at every decision (task start, every tick) from the path done and the time left, so lateness of any kind raises the speed: a late wake, waiting for a lock or a CPU, a clock that came late. It is evaluated for the work the task will have done a tick ahead, because that is when the clock is next set.

PACE knows no top speed. A second bound does: for every remembered path still ahead, the job must get there early enough to do the rest, up to the peak, at 5/8 of the phone's top speed. At most half of the time left is kept back this way, so a peak nothing can meet does not make every frame run flat out. The clock is the larger of the two.

A job that has outlived its 8 remembered ones and needs more than its cluster has, flat out, gives up its CPU once when a CPU of a faster cluster is idle and is placed there (`SCX_OPS_ENQ_LAST`; every other task that nobody waits for has its slice refilled on the tick and never goes through the queues). This is not proven to help: see NOTES.md.

## CPUs, queues and clocks

A job is placed for the longest path known: if that would not fit flat out in seven eighths of the time left, it starts on a faster cluster. The loader reads cpufreq policies, CPU capacities, frequencies and the kernel energy model. It ranks policies by the energy cost of reaching a target speed, with capacity as the fallback when the target is unreachable. It uses a frequency-based estimate when the EM is unavailable. The BPF program claims an allowed idle CPU in that order, preferring the previous CPU within a policy.

Tasks that need to wait enter a shared queue ordered by weighted virtual runtime plus predicted burst duration. Sleep credit is bounded at 3 ms, including direct dispatches. A wake can preempt an eligible CPU running a task ahead in virtual time. A shared insertion that does not preempt nudges a compatible CPU to cover an idle transition. Pinned tasks use their local queue. A lone runnable task continues across slice boundaries. The watchdog timeout is 5 s.

Each running task also has a utilization estimate with an 8.4 ms half-life. Sustained CPU work ramps to full speed by 40 ms. A recent sleep postpones the start of this ramp by up to 8 ms. Backlog can request full speed. Idle CPUs drop their targets, and a running CPU repeats its request on the tick to recover from schedutil rate limiting.

The waker sets the woken task's clock, on the idle CPU it picked, at wake time. The clock is then there when the task arrives. And the request comes before the waker goes to sleep and drops its own: asked for by the task on arrival, it fell within schedutil's rate limit of that drop and was lost until the next tick, at every fork and join of a frame.

## The threads frames wait for

When a frame ends, the BPF program walks its longest path back from the
thread that ended it, through the member each came through, up to eight
threads, and credits each with its own work in the frame. Once a second the
loader turns that into the CPU seconds per second each thread spends on
frames' longest paths, smoothed over about two seconds, and names the `-K`
threads with the most (two by default): a thread joins at 5 % and leaves
below 1 %. Those start on the fastest cluster, where the rest of the frame
waits for them; every other frame job starts on the main cluster.

## Utilization clamps

Tasks get utilization clamps with `sched_setattr()`. Denial puts a floor on the focused application's main and frame threads (above the little cores' capacity while the user touches the screen) and caps applications that lost focus to the little cores; Android's performance hints arrive the same way. The kernel applies them to the clock itself: sched_ext is uclamp-enabled, and schedutil clamps aleph2's target with the runqueue's floor and cap. aleph2 uses them where the kernel cannot, to place tasks: the cap always, the floor only while no frame plan is live for the thread (a live plan knows the deadline, and the floor covers the moments it does not, such as a touch's first frames).

## Interactive wakeups

The scheduler tracks recurrent short user bursts and the delay from wakeup to execution. On recognized timed sleeps it also measures delivery past the timer's latest permitted expiry. Once a stream exceeds a 750 µs wake budget, BPF notifies the loader through a ring buffer. Renewals update a timestamp in shared memory. The loader holds a 750 µs `/dev/cpu_dma_latency` request until 80 ms after the last vote. Closing the descriptor releases the request, including on process exit.

This is a system-wide idle latency budget. On the test phone the individual CPU sleep states remain eligible while the expensive cluster sleep is restricted. Its idle-domain energy cost is outside the active CPU energy model. A device without the QoS interface continues with scheduling and clock control.

## Phone measurements

Build `tools/a2load.c` with `gcc -O2 -pthread a2load.c -o a2load`. The generator offers fork–join frames, random heavy frames, single-job spikes, background bursts, hogs and an interactive sleeper. Use `-R` with `-f` for a separate vsync producer. `-P` prints the ordinary, single-spike, heavy and combined frame distributions, `-D` every frame time.

| Tool | Measurement |
|---|---|
| `a2bench 30` | Four 30-second workloads using the tools in `/root/a2` |
| `a2bench3 20 E S H L` | Heavier game (E) and spike (S) loads, saturation, light, `G` and the relay load `R`, each under `a2measure` and `a2energy` with the per-class frame breakdown (wants `a2load3` built from `a2load.c`) |
| `a2measure CMD ...` | Workload-window busy cores, mean clocks and busy time multiplied by mean policy power |
| `a2energy CMD ...` | EM power integrated over coincident busy intervals and OPP transitions using a private tracefs instance |
| `a2wake ./a2load -i -t 30` | Timer deadline to scheduler wake and scheduler wake to switch-in, matched per sleep |
| `a2storm 30` | Per-process progress under concurrent forks, yields, timer wakes and CPU loops on overlapping affinity masks |

Both power readings estimate active CPU power. The trace-based reading preserves the correlation between executing work and raising a shared clock. Battery power and idle-domain leakage require a separate measurement.
