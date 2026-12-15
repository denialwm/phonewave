/* SPDX-License-Identifier: GPL-2.0 */
/*
 * aleph2: a sched_ext scheduler for phones.
 *
 * Frames are found by wakeup causality. Every member of a frame knows the
 * service on the longest chain of wakeups that led to it, a distribution of
 * what that path came to in past frames and its own deadline. Its clock is
 * the energy-optimal schedule for a job of unknown size (PACE, re-solved at
 * every decision): slow while the job is probably short, faster with every
 * past job it outlives, flat out beyond everything seen. A job that needs
 * more than its cluster can give moves to a faster one.
 * See README.md for the queueing, energy model and timer clock conventions.
 */
#include <scx/common.bpf.h>
#include "aleph2.h"

char _license[] SEC("license") = "GPL";

UEI_DEFINE(uei);

#define SHARED_DSQ	0

/* indexes the verifier can see are in range */
#define CPU_IDX(x)	((u32)(x) & (A2_MAX_CPUS - 1))
#define CL_IDX(x)	((u32)(x) & (A2_MAX_CLUSTERS - 1))
#define B_IDX(x)	((u32)(x) & (A2_BUCKETS_SZ - 1))

/* Topology and operating points, written by the loader. */
const volatile u32 nr_cpus = 1;
const volatile u32 nr_clusters = 1;
const volatile u8 cpu_cluster[A2_MAX_CPUS];
const volatile u8 cluster_nr_cpus[A2_MAX_CLUSTERS];
const volatile u8 cluster_cpus[A2_MAX_CLUSTERS][A2_MAX_CPUS];
/* cpuperf target that makes schedutil pick the operating point for a speed */
const volatile u16 perf_tbl[A2_MAX_CLUSTERS][A2_BUCKETS_SZ];
/* clusters in the order a task of a speed should try them */
const volatile u8 pref_tbl[A2_BUCKETS_SZ][A2_MAX_CLUSTERS];

/* Tunables. */
const volatile u64 slice_ns = 3000000;
const volatile u64 credit_ns = 3000000;		/* what a sleeper may bring back */
const volatile u64 preempt_margin_ns = 1000000;
const volatile u32 margin_256 = 48;		/* frame: the plan ends this far before the deadline */
/* PACE weights, from the loader: 1024 * P(job outlives)^(1/alpha), by how many
 * of the 8 remembered jobs are longer; [0] is the weight of the window peak */
const volatile u16 pace_c[16];
const volatile u16 cluster_cap[A2_MAX_CLUSTERS];	/* top speed of a cluster */
const volatile u32 top_cap = A2_ONE;			/* top speed of the phone */
const volatile u32 plan_cap = 768;			/* speed a plan may count on */
const volatile u32 keep_256 = 128;		/* most of the time left a plan keeps for its tail */
const volatile bool no_move;
/* Tuning switches (tune-1). */
const volatile bool no_backlog;		/* waiting tasks do not send the clock to full speed */
const volatile bool no_run_frames;	/* the run rule leaves frame members alone */
const volatile bool short_peak;		/* plan for the last 8 paths, not the worst of 256 */
const volatile u32 frame_cap = 1024;	/* most a frame plan asks for */
const volatile bool no_adapt;
const volatile bool cap_util;
const volatile bool own_ceiling;	/* frame members learn their own ceiling */		/* the frame ceiling bounds the utilization rule too */		/* no per-root ceiling learned from lateness */
const volatile u32 acap_start = 384;	/* a new root's ceiling */
const volatile u32 acap_floor = 160;
const volatile bool no_prearm;
const volatile u64 cont_lo_ns = 8000000;	/* run rule: ramp starts */
const volatile u64 cont_hi_ns = 40000000;	/* run rule: full speed */
const volatile u32 new_task_util = 400;
const volatile u64 frame_min_ns = 1500000;
const volatile u64 period_min_ns = 2000000;
const volatile u64 period_max_ns = 50000000;
const volatile bool no_frames;
const volatile bool no_clock;			/* leave the clock at full scale */
const volatile bool no_uclamp;			/* ignore sched_setattr utilization clamps */

/* util half-life: 2^23 ns = 8.4 ms */
#define UTIL_HL_SHIFT	23
/* how long a root keeps its period through an idle gap */
#define A2_DORMANT_NS	30000000000ULL

u64 stats[A2_NR_STATS];
u64 last_latency_vote;	/* CLOCK_MONOTONIC, shared with the loader */
struct {
	__uint(type, BPF_MAP_TYPE_RINGBUF);
	__uint(max_entries, 4096);
} wake_events SEC(".maps");
static u64 vtime_now = 1ULL << 40;

struct cpu_ctx {
	u64 cur_vt;	/* virtual runtime of the task running here */
	u32 target;	/* cpuperf target last set */
	u32 speed;
	u32 timer_tid;
	u64 timer_fired;
	u64 timer_due;
	u64 timer_latest;
} __attribute__((aligned(64)));

static struct cpu_ctx cpu_ctxs[A2_MAX_CPUS];

struct task_ctx {
	u64 vtime;
	u64 run_start;
	u64 u_ts;
	u64 burst_ns;		/* on-CPU time since the last sleep */
	u64 burst_avg;
	u64 last_sleep;
	u64 last_fanout;
	u64 root_finish;
	u64 root_path;	/* frame start plus longest reported capacity-normalized path */
	u64 path_work;
	u64 burst_work;
	u64 prev_work;
	u64 wake_ts;
	u32 delivery_late;
	u8 short_wakes;
	u8 needs_latency;
	/* as the root of its own frames */
	u64 root_start;
	u64 period;
	u32 bad_periods;
	u64 sleep_gap;
	u32 nr_samples;
	/* the frame it runs in, its own or inherited */
	u64 f_start;
	u64 f_dl;
	u64 f_jdl;		/* when this task's own part has to be done */
	u64 f_work;		/* ns at full system capacity in this frame */
	u64 tail_mark;		/* f_work when it was last woken by a member */
	u64 tail_work;		/* what it still does after its join */
	s32 f_root;
	s32 f_waker;		/* the member its path in this frame came through */
	s32 crit_end;		/* as a root: the member that ended the longest path */
	/* its path in past frames: the last 8, sorted, and the plan from each */
	u32 pj[8];
	u32 px[8];
	u32 pt[8];		/* weighted work left beyond px[i] */
	u32 pk_cur;		/* longest path of this window of 128 frames */
	u32 pk_prev;		/* and of the window before */
	u8 pj_pos;
	u8 pk_n;
	u8 moved;		/* asked for a faster cluster in this frame */
	u8 forked;		/* woke a thread into this frame */
	u8 probe;		/* frames left to run flat out: is the period real? */
	u32 f_speed;		/* what the plan last asked for */
	u32 acap;		/* as a root: the ceiling its frames have earned */
	u32 f_cap;		/* the ceiling of the frame it runs in */
	u32 acap_q;		/* acap in sixteenths */
	u32 nmed;		/* its typical (median) need */
	u32 nmed_q;		/* nmed in sixteenths */
	u32 u_fast;
	u32 util_est;
	u8 f_live;
	u8 regular;
	u8 wake_done;
	u16 reprobe_in;		/* frames until it checks for a shorter period */
	u16 reprobe_every;
	u8 short_n;		/* wakes in a row at a fraction of its period */
	u8 dormant;		/* took its period back after an idle gap, unconfirmed */
	u16 umin;		/* utilization clamps it was given (sched_setattr) */
	u16 umax;
};

struct {
	__uint(type, BPF_MAP_TYPE_TASK_STORAGE);
	__uint(map_flags, BPF_F_NO_PREALLOC);
	__type(key, int);
	__type(value, struct task_ctx);
} task_ctxs SEC(".maps");

/* Debug: what each thread asks of the clock (loader -D). */
struct a2_dbg {
	u64 hot_ns;	/* on a CPU whose request was above dbg_hot */
	u64 run_ns;
	u64 big_ns;	/* on the fastest cluster */
	u64 period;	/* as a root */
	u32 acap;
	u32 need;	/* the last frame's needed speed */
	u32 max_req;	/* highest request while it ran, this interval */
	u32 frames;
	u32 root;
	u32 med;
	u32 skipped;	/* frames followed by a skipped beat */
	u8 live;
};
const volatile bool dbg;
const volatile u32 dbg_hot = 450;
const volatile bool balanced;	/* frame jobs on frame_cl first, prime only when it is full */
const volatile s32 frame_cl = -1;
const volatile bool flat;		/* -f: a frame job starts at its typical need */
const volatile bool learned_place;	/* -L: place frame jobs by their typical need */
struct {
	__uint(type, BPF_MAP_TYPE_HASH);
	__uint(max_entries, 4096);
	__type(key, u32);
	__type(value, struct a2_dbg);
} dbg_map SEC(".maps");

/*
 * Critical placement (loader -K). When a frame closes, every thread on its
 * longest chain of wakes is credited with its own work in that frame. The
 * loader ranks threads by that, and the few it names go to crit_cl first:
 * the threads each frame waits for get the cores that do the most per clock.
 */
const volatile s32 crit_cl = -1;
struct a2_crit {
	u64 work;	/* own work on the longest path, ns at full capacity */
	u32 tgid;
	u32 frames;
};
struct {
	__uint(type, BPF_MAP_TYPE_HASH);
	__uint(max_entries, 4096);
	__type(key, u32);
	__type(value, struct a2_crit);
} crit_map SEC(".maps");
struct {
	__uint(type, BPF_MAP_TYPE_HASH);
	__uint(max_entries, 64);
	__type(key, u32);
	__type(value, u8);
} crit_set SEC(".maps");

static __always_inline struct a2_dbg *dbg_of(u32 pid)
{
	struct a2_dbg *d, z = {};

	d = bpf_map_lookup_elem(&dbg_map, &pid);
	if (d)
		return d;
	bpf_map_update_elem(&dbg_map, &pid, &z, BPF_NOEXIST);
	return bpf_map_lookup_elem(&dbg_map, &pid);
}

static __always_inline void stat_inc(u32 idx)
{
	if (idx < A2_NR_STATS)
		stats[idx]++;
}

static __always_inline struct cpu_ctx *cpu_ctx_of(s32 cpu)
{
	if (cpu < 0 || cpu >= A2_MAX_CPUS)
		return NULL;
	return &cpu_ctxs[CPU_IDX(cpu)];
}

/* cluster of @cpu, -1 when there is no such CPU */
static __noinline s32 cluster_of(s32 cpu)
{
	u32 idx = cpu;

	barrier_var(idx);
	if (idx >= A2_MAX_CPUS)
		return -1;
	return cpu_cluster[idx];
}

static __always_inline struct task_ctx *task_ctx_of(struct task_struct *p)
{
	return bpf_task_storage_get(&task_ctxs, p, 0, 0);
}

/*
 * The utilization clamps the task was given with sched_setattr(). Denial
 * floors the focused application's frame threads (above the little cores
 * while the user touches the screen) and caps applications that lost focus;
 * Android's performance hints arrive the same way. The kernel already
 * applies them to the clock: sched_ext is uclamp-enabled and schedutil
 * clamps our cpuperf target with the runqueue's clamps. What it cannot do
 * is place the task, so they count here only for placement. Kernels without
 * uclamp: none.
 */
static __always_inline void uclamp_read(struct task_struct *p, struct task_ctx *t)
{
	struct uclamp_se *lo, *hi;

	if (no_uclamp || !bpf_core_field_exists(p->uclamp_req)) {
		t->umin = 0;
		t->umax = A2_ONE;
		return;
	}
	lo = &p->uclamp_req[UCLAMP_MIN];
	hi = &p->uclamp_req[UCLAMP_MAX];

	t->umin = BPF_CORE_READ_BITFIELD(lo, value);
	t->umax = BPF_CORE_READ_BITFIELD(hi, value);
}

/*
 * The clamps applied to the speed a task is placed by: the floor only while
 * no frame plan is live (a live plan knows the deadline; the floor is for
 * the moments it does not, such as the first frames of a touch), the cap
 * always.
 */
static __always_inline u32 uclamp_apply(struct task_ctx *t, u32 s)
{
	if (!t->f_live && t->umin > s)
		s = t->umin;
	if (t->umax && s > t->umax)
		s = t->umax;
	return s;
}

/* x * 2^(-dt / half-life) */
static __always_inline u32 decay(u32 x, u64 dt)
{
	u64 n = dt >> UTIL_HL_SHIFT;
	u64 rem = dt & ((1ULL << UTIL_HL_SHIFT) - 1);

	if (n >= 16)
		return 0;
	x >>= n;
	return x - (u32)(((u64)x * rem) >> (UTIL_HL_SHIFT + 1));
}

/* Move the task's fast utilization towards @perf (0 while it does not run). */
static __always_inline void util_update(struct task_ctx *t, u64 now, u32 perf)
{
	u64 dt = now - t->u_ts;

	if ((s64)dt <= 0)
		return;
	t->u_ts = now;
	if (perf >= t->u_fast)
		t->u_fast = perf - decay(perf - t->u_fast, dt);
	else
		t->u_fast = perf + decay(t->u_fast - perf, dt);
}

/* Capacity the CPU delivers right now, at its present clock. */
static __always_inline u32 cpu_perf_now(s32 cpu)
{
	return (scx_bpf_cpuperf_cap(cpu) * scx_bpf_cpuperf_cur(cpu)) >> 10;
}

static __always_inline bool in_irq_ctx(struct task_struct *cur)
{
#if defined(__TARGET_ARCH_arm64)
	/* softirq, hardirq and NMI bits of the preempt count */
	return cur->thread_info.preempt.count & 0x00ffff00;
#else
	return cur->pid == 0;
#endif
}

/* Forget the path distribution: the task works for another root now. */
static __noinline void pace_reset(struct task_ctx *t)
{
	u32 i;

	if (!t)
		return;
	bpf_for(i, 0, 8) {
		t->pj[i & 7] = 0;
		t->px[i & 7] = 0;
		t->pt[i & 7] = 0;
	}
	t->pk_cur = 0;
	t->pk_prev = 0;
	t->pk_n = 0;
	t->tail_work = 0;
}

/*
 * A frame of @t is over and its path came to @work. Remember it and solve
 * the plan again: px[] are the last 8 paths in order, pt[i] is the work
 * from px[i] to the longest of them with every stretch weighted by how likely
 * a job gets there, to the power 1/alpha. The longest path of the last 128
 * to 256 frames is the tail beyond: rare, but a job that outlives the 8 has
 * to get that far. (With 32 to 64 frames a spike that comes every 25 frames
 * to one worker was forgotten a quarter of the time, and then missed.)
 */
static __noinline void pace_record(struct task_ctx *t, u64 work)
{
	u32 w = work > (1U << 30) ? (1U << 30) : work;
	u32 i, j, k;
	u64 acc, tail;

	if (!t)
		return;
	tail = t->tail_mark && t->f_work > t->tail_mark ? t->f_work - t->tail_mark : 0;
	if (tail > t->tail_work)
		t->tail_work = tail;
	else
		t->tail_work -= (t->tail_work - tail) >> 3;

	t->pj[t->pj_pos & 7] = w;
	t->pj_pos++;
	if (w > t->pk_cur)
		t->pk_cur = w;
	if (++t->pk_n >= 128) {
		t->pk_prev = t->pk_cur;
		t->pk_cur = w;
		t->pk_n = 0;
	}

	bpf_for(i, 0, 8)
		t->px[i & 7] = t->pj[i & 7];
	bpf_for(i, 1, 8) {
		u32 v = t->px[i & 7];

		j = i;
		bpf_for(k, 0, 8) {
			if (!j || t->px[(j - 1) & 7] <= v)
				break;
			t->px[j & 7] = t->px[(j - 1) & 7];
			j--;
		}
		t->px[j & 7] = v;
	}
	acc = 0;
	t->pt[7] = 0;
	bpf_for(k, 0, 7) {
		i = 6 - k;
		acc += ((u64)(t->px[(i + 1) & 7] - t->px[i & 7]) * pace_c[(7 - i) & 15]) >> 10;
		t->pt[i & 7] = acc;
	}
}

/*
 * The speed @t needs now. With S(x) the share of past paths longer than x,
 * the schedule that spends the least expected energy and still ends the
 * longest known path at the deadline runs at a speed proportional to
 * S^(-1/alpha) (Lorch and Smith's PACE; alpha is the exponent of the phone's
 * power curve). Solved again from where the task is now, it is
 *
 *	speed = integral from w to peak of (S(x) / S(w))^(1/alpha) dx / time left
 *
 * so lateness of any kind, waiting included, raises it, and work that went
 * faster than planned lowers it. That schedule knows no top speed, though,
 * and a slow start can leave more for the end than any CPU does in time. So
 * there is a second, hard bound: for every remembered path px[k] still ahead,
 * the job has to get there early enough to do the rest, up to the peak, at
 * @plan_cap (as far as half of the time left can buy that: a peak nothing
 * can meet must not make every frame run flat out). The answer is the larger
 * of the two and may be more than full scale: then this CPU cannot do it.
 */
static __always_inline u64 pace_speed(struct task_ctx *t, u64 now, u64 ahead)
{
	u64 w = t->path_work + ahead, need;
	s64 left = t->f_jdl - now;
	u32 i, n = 8, peak = short_peak ? 0 : (t->pk_cur > t->pk_prev ? t->pk_cur : t->pk_prev);

	if (left < 100000)
		return 4 * A2_ONE;
	bpf_for(i, 0, 8) {
		if (t->px[i & 7] > w) {
			n = i;
			break;
		}
	}
	if (n < 8) {
		u32 c = pace_c[(8 - n) & 15] ? : 1;
		u64 body = t->px[n & 7] - w + ((u64)t->pt[n & 7] << 10) / c;
		u64 tail = peak > t->px[7] ? peak - t->px[7] : 0;
		u32 k;

		if (peak < t->px[7])
			peak = t->px[7];
		need = (body + tail * pace_c[0] / c) * A2_ONE / (u64)left;
		bpf_for(k, n, 8) {
			u64 at = t->px[k & 7];
			u64 keep = (peak - at) * A2_ONE / plan_cap;
			u64 fit;

			if (at <= w)
				continue;
			if (keep > ((u64)left * keep_256) >> 8)
				keep = ((u64)left * keep_256) >> 8;
			fit = (at - w) * A2_ONE / ((u64)left - keep);
			if (fit > need)
				need = fit;
		}
	} else {
		if (peak <= w) {
			if (!short_peak)
				return 4 * A2_ONE;	/* longer than anything seen */
			/* past every recent path: expect a quarter more */
			need = (w >> 2) * A2_ONE / (u64)left;
		} else {
			need = (peak - w) * A2_ONE / (u64)left;
		}
	}
	return need > 4 * A2_ONE ? 4 * A2_ONE : need;
}

/* Move @t's ceiling towards the 98th percentile of the speeds its jobs needed. */
static __always_inline void ceiling_learn(struct task_ctx *t, u64 need)
{
	if (!t->acap_q)
		t->acap_q = acap_start << 4;
	if (need > t->acap) {
		t->acap_q += 16 << 4;
		if (t->acap_q > A2_ONE << 4)
			t->acap_q = A2_ONE << 4;
	} else {
		u32 down = (16 << 4) / 49;

		t->acap_q = t->acap_q > (acap_floor << 4) + down ? t->acap_q - down : acap_floor << 4;
	}
	t->acap = t->acap_q >> 4;

	/* the median: equal steps up and down */
	if (!t->nmed_q)
		t->nmed_q = (u32)(need > A2_ONE ? A2_ONE : need) << 4;
	else if (need > t->nmed)
		t->nmed_q = t->nmed_q + (8 << 4) > A2_ONE << 4 ? A2_ONE << 4 : t->nmed_q + (8 << 4);
	else if (t->nmed_q > 8 << 4)
		t->nmed_q -= 8 << 4;
	t->nmed = t->nmed_q >> 4;
}

/* The most a frame member may ask for: the global cap and its frame's ceiling. */
static __always_inline u32 frame_ceiling(struct task_ctx *t)
{
	u32 c = frame_cap;

	if (!no_adapt && t->f_cap && t->f_cap < c)
		c = t->f_cap;
	return c;
}

/* Frame state expires after two periods if the causal chain went silent. */
static __always_inline u32 frame_speed(struct task_ctx *t, u64 now)
{
	u64 period, s;

	if (!t->f_live)
		return 0;
	period = t->f_dl - t->f_start;
	if (now - t->f_start >= 2 * period) {
		t->f_live = 0;
		return 0;
	}
	/* The clock is next set a tick from now: plan for the work the task
	 * will have done by then, or every step up comes a tick late. */
	s = pace_speed(t, now, ((u64)t->f_speed * 1000000) >> 10);
	t->f_speed = s > A2_ONE ? A2_ONE : s;
	s = frame_ceiling(t);
	return t->f_speed > s ? s : t->f_speed;
}

static __always_inline u32 task_speed(struct task_ctx *t, u64 now)
{
	u32 u = t->u_fast > t->util_est ? t->u_fast : t->util_est;
	u32 s = u + (u >> 2);
	u32 f = frame_speed(t, now);

	/*
	 * Inside a frame the plan has the last word: utilization measured at the
	 * clock a task runs at, plus headroom, climbs by itself for a task that
	 * runs back to back (a job worker), all the way to the top.
	 */
	if (cap_util && t->f_live && s > frame_ceiling(t))
		s = frame_ceiling(t);
	u64 lo = cont_lo_ns + (t->sleep_gap < cont_lo_ns ? t->sleep_gap : cont_lo_ns);

	if (f > s)
		s = f;
	/*
	 * Flat: start the job at the speed its frames typically need, not slow
	 * with a fast finish. Power grows faster than the clock, so one steady
	 * clock costs less than slow then fast for the same work.
	 */
	if (flat && t->f_live && t->nmed > s)
		s = t->nmed < frame_ceiling(t) ? t->nmed : frame_ceiling(t);
	if (t->burst_ns > lo && !(no_run_frames && t->f_live)) {
		u64 c = ((t->burst_ns - lo) * A2_ONE) / (cont_hi_ns - lo + 1);

		if (c > s)
			s = c;
	}
	return s > A2_ONE ? A2_ONE : s;
}

/*
 * schedutil drops a request that comes within its rate limit of the policy's
 * last change and nothing asks again for us, so a request that must not be
 * lost is repeated: @again says to ask even when the target is unchanged.
 */
static __always_inline void cpu_set_speed(s32 cpu, struct cpu_ctx *cctx, u32 speed, bool again)
{
	u32 c, b, target;

	if (no_clock)
		return;
	if (cpu < 0 || cpu >= A2_MAX_CPUS)
		return;
	c = cluster_of(cpu);
	b = (speed + 15) >> 4;
	if (b >= A2_NR_BUCKETS)
		b = A2_NR_BUCKETS - 1;
	target = perf_tbl[CL_IDX(c)][B_IDX(b)];
	cctx->speed = speed;
	if (cctx->target == target && !again)
		return;
	cctx->target = target;
	scx_bpf_cpuperf_set(cpu, target);
	stat_inc(A2_STAT_PERF_SET);
}

/* Decide and apply the clock for @p running on @cpu. */
static __always_inline void apply_speed(struct task_ctx *t, s32 cpu, u64 now, bool again)
{
	struct cpu_ctx *cctx = cpu_ctx_of(cpu);
	u32 s;

	if (!cctx)
		return;
	s = task_speed(t, now);
	if (!no_backlog && s < A2_ONE && scx_bpf_dsq_nr_queued(SHARED_DSQ) > 0) {
		s = A2_ONE;
		stat_inc(A2_STAT_BACKLOG);
	}
	cpu_set_speed(cpu, cctx, s, again);
}

/*
 * Walk the longest path of the frame that started at @f_start back from the
 * thread that ended it, through the member each came through, and credit
 * every one with its own work in the frame.
 */
static __noinline void crit_credit(s32 end, s32 tgid, u64 f_start)
{
	s32 pid = end;
	u32 i;

	bpf_for(i, 0, 8) {
		struct task_struct *q;
		struct task_ctx *c;
		struct a2_crit *e, z = {};
		u32 key;
		s32 next = 0;
		u64 work = 0;
		bool ok = false;

		if (pid <= 0)
			break;
		q = bpf_task_from_pid(pid);
		if (!q)
			break;
		c = task_ctx_of(q);
		if (c && q->tgid == tgid && c->f_start == f_start) {
			ok = true;
			work = c->f_work;
			next = c->f_waker;
		}
		bpf_task_release(q);
		if (!ok)
			break;
		key = pid;
		e = bpf_map_lookup_elem(&crit_map, &key);
		if (!e) {
			z.tgid = tgid;
			bpf_map_update_elem(&crit_map, &key, &z, BPF_NOEXIST);
			e = bpf_map_lookup_elem(&crit_map, &key);
		}
		if (e) {
			__sync_fetch_and_add(&e->work, work);
			e->frames++;
		}
		if (next == pid)
			break;
		pid = next;
	}
}

/*
 * The root's frame is over: its path is the longest any member reported.
 * @beats: how many of its periods passed before it woke again, 0 when it
 * was not an integer number.
 */
static __always_inline void root_close_frame(struct task_struct *p, struct task_ctx *t, u32 beats)
{
	u64 path = READ_ONCE(t->root_path) - t->root_start;
	u64 finish = READ_ONCE(t->root_finish);
	u64 budget = t->period - (t->period * margin_256 >> 8);

	if (time_after(t->last_sleep, finish))
		finish = t->last_sleep;
	if (finish - t->root_start > budget)
		stat_inc(A2_STAT_FRAMES_LATE);
	if (beats >= 2)
		stat_inc(A2_STAT_SKIPPED);
	/*
	 * The ceiling tracks the 98th percentile of the speed this root's frames
	 * needed: the critical path's work (at full capacity) over the time the
	 * frame had. Up 16 when a frame needed more than the ceiling, down 16/49
	 * when it needed less. Waiting on anything but a CPU does not count, so
	 * a frame held up by the GPU raises nothing. acap_q is in sixteenths.
	 */
	{
		/*
		 * The longer of the path's work and its wall time: a path that
		 * waits on the GPU in the middle has less time for its CPU part.
		 * (Work alone measured 87 repeats/min against 38.)
		 */
		u64 p2 = t->path_work > path ? t->path_work : path;
		u64 need = budget ? p2 * A2_ONE / budget : A2_ONE;

		ceiling_learn(t, need);
		if (dbg) {
			struct a2_dbg *d = dbg_of(p->pid);

			if (d) {
				d->period = t->period;
				d->acap = t->acap;
				d->need = need > 0xffffffff ? 0xffffffff : need;
				d->frames++;
				if (beats >= 2)
					d->skipped++;
			}
		}
	}

	if (crit_cl >= 0) {
		s32 end = t->crit_end;

		/* the root's own path, if no member's was longer */
		if (!end || t->path_work >= path)
			end = p->pid;
		crit_credit(end, p->tgid, t->root_start);
	}
	if (t->path_work > path)
		path = t->path_work;
	if (path < 2 * t->period)
		pace_record(t, path);
}

/*
 * A regular root woke at @since, about 1/k of its period. A root whose frames
 * take longer than its real period skips beats and looks like one with k
 * times the period; once its frames are fast enough it wakes on the real
 * grid. Take that period: with the longer one every frame would be planned
 * slow enough to skip again. Returns k, or 0.
 */
static __always_inline u32 period_fraction(struct task_ctx *t, u64 since, bool fanout)
{
	u64 k, d;
	s64 e;

	if (!t->regular || !t->period || since < period_min_ns ||
	    since > t->period - (t->period >> 2))
		return 0;
	k = (t->period + since / 2) / since;
	if (k < 2 || k > 4)
		return 0;
	e = (s64)(since * k) - (s64)t->period;
	d = e < 0 ? -e : e;
	return d <= t->period / (fanout ? 5 : 10) ? k : 0;
}

/*
 * The root of a frame wakes for the next one: remember what the last frame
 * came to, then learn the period.
 */
static __always_inline void root_new_frame(struct task_struct *p, struct task_ctx *t, u64 now)
{
	u64 since = now - t->root_start;
	bool fanout = t->last_fanout >= t->root_start;

	if (t->root_start && t->regular && t->period && !t->dormant &&
	    since > 4 * t->period + t->period / 2 && since < A2_DORMANT_NS) {
		/*
		 * Back after an idle gap, as an app is between two scrolls, or
		 * after one very long frame: more than four beats is no skipped
		 * beat but a pause, however short. The first frame is planned
		 * with the period it had, and the next wake confirms it or ends
		 * it.
		 */
		if (t->f_live && t->f_root == p->pid)
			root_close_frame(p, t, 0);
		t->dormant = 1;
		t->bad_periods = 0;
		t->short_n = 0;
	} else if (t->root_start && since < 4 * period_max_ns) {
		u64 sample = since;
		u32 beats = 1, k;

		/* Acquire from consecutive intervals. Only a locked clock can
		 * interpret a near-integer multiple as a skipped beat. */
		if (t->regular && t->period && sample > t->period + t->period / 2) {
			beats = (sample + t->period / 2) / t->period;
			if (beats <= 4)
				sample /= beats;
			else
				beats = 0;
		}
		if (t->regular && t->period && t->f_live && t->f_root == p->pid)
			root_close_frame(p, t, beats);

		k = period_fraction(t, since, fanout);
		if (k) {
			/* one such wake may be an outside one; two in a row, or
			 * one while it runs flat out to find out, are not */
			if (t->probe || ++t->short_n >= 2) {
				t->period = since;
				t->short_n = 0;
				t->bad_periods = 0;
				t->dormant = 0;
				t->reprobe_in = 0;
				t->reprobe_every = 128;
				stat_inc(A2_STAT_ADOPT);
			}
			goto frame;
		}
		t->short_n = 0;

		s64 error = (s64)sample - (s64)t->period;
		u64 distance = error < 0 ? -error : error;

		if (t->period && distance <= t->period / (fanout ? 5 : 10)) {
			t->period += error / 8;
			t->bad_periods = 0;
			t->dormant = 0;
			if (t->nr_samples < 1000)
				t->nr_samples++;
		} else if (!t->regular || ++t->bad_periods >= (fanout && !t->dormant ? 3 : 1)) {
			t->regular = 0;
			t->bad_periods = 0;
			t->dormant = 0;
			t->period = since;
			t->nr_samples = 0;
		}
	} else {
		t->nr_samples = 0;
		t->period = 0;
		t->regular = 0;
		t->dormant = 0;
		t->short_n = 0;
		pace_reset(t);
	}
	if (!t->regular && t->period >= period_min_ns && t->period <= period_max_ns) {
		bool has_workers = t->last_fanout && now - t->last_fanout < 4 * t->period;

		if (t->nr_samples >= (has_workers ? 2 : 10)) {
			t->regular = 1;
			/*
			 * A root whose frames take longer than its real period
			 * skips beats and looks like one with twice the period;
			 * planning for that keeps it there. Flat out it wakes on
			 * the real grid, and the samples say so.
			 */
			t->probe = 6;
			t->reprobe_in = 0;
			t->reprobe_every = 128;
			if (t->f_root != p->pid)
				pace_reset(t);
		}
	}
frame:
	/*
	 * A root locked on a period runs two frames flat out now and then, to
	 * see whether it was skipping beats after all: every 128 frames, twice
	 * as long after every check that found nothing, up to 4096.
	 */
	if (t->regular && !t->probe && !t->dormant && t->period >= 2 * period_min_ns &&
	    ++t->reprobe_in >= t->reprobe_every) {
		t->reprobe_in = 0;
		if (t->reprobe_every < 4096)
			t->reprobe_every <<= 1;
		t->probe = 2;
		stat_inc(A2_STAT_REPROBE);
	}
	t->f_work = 0;
	t->tail_mark = 0;
	t->moved = 0;
	t->forked = 0;

	t->path_work = 0;
	WRITE_ONCE(t->root_path, now);
	WRITE_ONCE(t->root_finish, now);
	t->root_start = now;
	t->f_start = now;
	t->f_dl = now + t->period;
	t->f_jdl = t->f_dl - (t->period * margin_256 >> 8);
	t->f_speed = 0;
	if (t->probe) {
		t->probe--;
		t->f_jdl = now;
	}
	t->f_root = p->pid;
	t->f_waker = 0;
	t->crit_end = 0;
	if (!t->acap_q) {
		t->acap_q = acap_start << 4;
		t->acap = acap_start;
	}
	t->f_cap = t->acap;
	t->f_live = t->regular && !no_frames;
	if (t->f_live)
		stat_inc(A2_STAT_FRAMES);
}

/*
 * The timer callback wakes its sleeper synchronously. Hand off only the
 * timestamp, identified by tid and delivery CPU. The normal wake path also
 * works without fentry, for other clocks, and for wakes delivered elsewhere.
 */
SEC("fentry/hrtimer_wakeup")
int BPF_PROG(aleph2_timer, struct hrtimer *timer)
{
	struct hrtimer_sleeper *sleeper = (void *)timer;
	struct cpu_ctx *c = cpu_ctx_of(bpf_get_smp_processor_id());

	if (!c || timer->base->clockid != CLOCK_MONOTONIC)
		return 0;
	c->timer_tid = BPF_CORE_READ(sleeper, task, pid);
	c->timer_due = timer->_softexpires;
	c->timer_latest = timer->node.expires;
	c->timer_fired = bpf_ktime_get_ns();
	return 0;
}

/* Once a short-burst stream actually misses its wake budget, protect it
 * while it continues. The first vote wakes the loader. Renewals only store
 * a timestamp, so they do not themselves create a train of timer wakes. */
static __always_inline void latency_vote(void)
{
	u64 now = bpf_ktime_get_ns();
	u64 elapsed = now - READ_ONCE(last_latency_vote);
	u32 dummy = 0;

	if ((s64)elapsed < 10000000)
		return;
	WRITE_ONCE(last_latency_vote, now);
	if (elapsed >= A2_WAKE_HOLD_NS)
		bpf_ringbuf_output(&wake_events, &dummy, sizeof(dummy), 0);
	stat_inc(A2_STAT_WAKE_LEASE);
}

/* @p wakes up. Runs in the context of whatever woke it. */
static __always_inline void task_wake(struct task_struct *p, struct task_ctx *t, u64 now)
{
	struct task_struct *cur = bpf_get_current_task_btf();
	struct task_ctx *w;
	struct cpu_ctx *c = cpu_ctx_of(bpf_get_smp_processor_id());
	u64 phase = now;
	u64 gap = now - t->last_sleep;
	bool from_timer = false;

	t->sleep_gap = gap;
	uclamp_read(p, t);

	t->wake_ts = now;
	t->delivery_late = 0;
	if (c && c->timer_tid == p->pid) {
		u64 stamp = bpf_ktime_get_ns();

		c->timer_tid = 0;
		if (stamp - c->timer_fired < 1000000 && stamp >= c->timer_due &&
		    stamp - c->timer_due < period_max_ns && c->timer_latest - c->timer_due <= 1000000) {
			phase = c->timer_due;
			from_timer = true;
			if (stamp > c->timer_latest)
				t->delivery_late = stamp - c->timer_latest;
			stat_inc(A2_STAT_TIMER);
		}
	}
	if (!(p->flags & PF_KTHREAD) && gap >= 500000 && gap < period_max_ns &&
	    t->prev_work >= 8000 && t->prev_work <= 250000) {
		if (t->short_wakes < 8)
			t->short_wakes++;
	} else {
		if (gap >= A2_WAKE_HOLD_NS)
			t->short_wakes = 0;
		else if (t->short_wakes)
			t->short_wakes--;
		if (!t->short_wakes)
			t->needs_latency = 0;
	}
	util_update(t, now, 0);

	/*
	 * Woken by a thread of its own process: the wakeup is part of whatever
	 * that thread is doing. Join its frame if it has one; either way this
	 * is no new frame of @p's own (a root woken by its workers goes on).
	 */
	if (!from_timer && cur->tgid == p->tgid && cur->pid != p->pid && !in_irq_ctx(cur)) {
		w = task_ctx_of(cur);
		if (w)
			w->last_fanout = now;
		if (w && w->f_live &&
		    (!t->f_live || !time_before(w->f_start, t->f_start)) &&
		    time_before(now, w->f_dl + (w->f_dl - w->f_start))) {
			u64 path = w->path_work;
			if (w->run_start && now > w->run_start)
				path += ((now - w->run_start) * cpu_perf_now(bpf_get_smp_processor_id())) >> 10;
			u64 tail = w->tail_work + (w->tail_work >> 1);
			s64 room = w->f_jdl - now;

			if (t->f_start == w->f_start && t->f_root == w->f_root) {
				/* a join, if @p started threads in this frame:
				 * what it does from here is its tail */
				if (path > t->path_work) {
					t->path_work = path;
					t->f_waker = cur->pid;
				}
				if (t->forked)
					t->tail_mark = t->f_work;
				return;
			}
			if (w->f_root == p->pid)
				return;
			if (t->f_root != w->f_root) {
				pace_reset(t);
			} else if (t->f_work) {
				pace_record(t, t->path_work);
				if (own_ceiling && t->f_jdl > t->f_start)
					ceiling_learn(t, (u64)t->path_work * A2_ONE / (t->f_jdl - t->f_start));
			}
			t->path_work = path;
			t->f_waker = cur->pid;
			t->f_work = 0;
			t->tail_mark = 0;
			t->moved = 0;
			t->forked = 0;
			t->f_speed = 0;
			w->forked = 1;
			t->f_start = w->f_start;
			t->f_dl = w->f_dl;
			/* the waker's tail comes after this job, at full speed
			 * when it has to */
			t->f_jdl = w->f_jdl - tail;
			if (room > 0 && (s64)(t->f_jdl - now) < room / 2)
				t->f_jdl = now + room / 2;
			t->f_root = w->f_root;
			t->f_cap = w->f_cap;
			if (own_ceiling && t->acap_q && t->acap < t->f_cap)
				t->f_cap = t->acap;
			t->f_live = 1;
			stat_inc(A2_STAT_INHERIT);
		}
		return;
	}

	/* woken by time or from outside; a short nap does not end a frame */
	if (t->root_start && now - t->root_start < frame_min_ns)
		return;
	root_new_frame(p, t, phase);
}

/*
 * Claim an eligible idle CPU in energy order, preferring its warm cache.
 * @below: stop at this cluster, to look only at those preferred to it.
 */
/*
 * Balanced: a frame job wants steady, not fast. It starts on the frame
 * cluster, whose shared clock its siblings keep warm, and goes elsewhere
 * only when that cluster has no idle CPU. The fastest cluster is for load
 * that needs more than the frame cluster can give.
 */
static __always_inline s32 frame_first(struct task_struct *p, struct task_ctx *t)
{
	u32 key = p->pid;

	if (crit_cl >= 0 && bpf_map_lookup_elem(&crit_set, &key))
		return crit_cl;
	return balanced && t->f_live ? frame_cl : -1;
}

/* Claim an idle CPU of cluster @c that @p may use, @prev_cpu first. */
static __always_inline s32 claim_in(struct task_struct *p, const struct cpumask *idle,
				    s32 prev_cpu, s32 prev_cl, u32 c)
{
	u32 j, n, ci;

	if (c >= A2_MAX_CLUSTERS)
		return -1;
	/* bounded where the verifier can see it, whichever caller chose @c */
	ci = CL_IDX(c);
	barrier_var(ci);
	if (ci >= A2_MAX_CLUSTERS)
		return -1;
	if (prev_cl == (s32)c &&
	    bpf_cpumask_test_cpu(prev_cpu, idle) &&
	    bpf_cpumask_test_cpu(prev_cpu, p->cpus_ptr) &&
	    scx_bpf_test_and_clear_cpu_idle(prev_cpu))
		return prev_cpu;
	n = cluster_nr_cpus[ci];
	bpf_for(j, 0, n) {
		u32 row = ci;
		s32 cpu;

		if (j >= A2_MAX_CPUS)
			break;
		/* the loop widens what it does not re-derive: mask it here */
		barrier_var(row);
		cpu = cluster_cpus[CL_IDX(row)][CPU_IDX(j)];
		if (!bpf_cpumask_test_cpu(cpu, idle) ||
		    !bpf_cpumask_test_cpu(cpu, p->cpus_ptr))
			continue;
		if (scx_bpf_test_and_clear_cpu_idle(cpu))
			return cpu;
	}
	return -1;
}

static s32 pick_idle(struct task_struct *p, s32 prev_cpu, u32 speed, s32 below, s32 first)
{
	const struct cpumask *idle;
	u32 b = (speed + 15) >> 4;
	s32 prev_cl = cluster_of(prev_cpu);
	s32 ret = -1;
	u32 i;

	if (b >= A2_NR_BUCKETS)
		b = A2_NR_BUCKETS - 1;

	idle = scx_bpf_get_idle_cpumask();
	if (bpf_cpumask_empty(idle))
		goto out;

	if (first >= 0) {
		ret = claim_in(p, idle, prev_cpu, prev_cl, first);
		if (ret >= 0)
			goto out;
	}
	bpf_for(i, 0, nr_clusters) {
		u32 c;

		if (i >= A2_MAX_CLUSTERS)
			break;
		c = pref_tbl[B_IDX(b)][CL_IDX(i)];
		if (c >= A2_MAX_CLUSTERS || (s32)c == below)
			break;
		if ((s32)c == first)
			continue;
		ret = claim_in(p, idle, prev_cpu, prev_cl, c);
		if (ret >= 0)
			break;
	}
out:
	scx_bpf_put_idle_cpumask(idle);
	return ret;
}

/*
 * Where to start a job. The clock plan begins slow, but the place has to do
 * for the longest job known: if that would not fit on a cluster running flat
 * out from now, with an eighth of the time kept back, start on a faster one.
 */
static __always_inline u32 placement_speed(struct task_ctx *t, u64 now)
{
	u32 speed = task_speed(t, now);
	u32 peak = short_peak ? t->px[7] : (t->pk_cur > t->pk_prev ? t->pk_cur : t->pk_prev);

	if (t->f_live && time_before(now, t->f_jdl) && peak > t->path_work) {
		u64 left = t->f_jdl - now;
		u64 need = (u64)(peak - t->path_work) * A2_ONE / (left - left / 8 + 1);

		if (need > frame_ceiling(t))
			need = frame_ceiling(t);
		if (need > speed)
			speed = need > A2_ONE ? A2_ONE : need;
	}
	if (learned_place && t->f_live && t->nmed > speed)
		speed = t->nmed < frame_ceiling(t) ? t->nmed : frame_ceiling(t);
	return uclamp_apply(t, speed);
}

/* Is a CPU of a cluster faster than @cap idle, one @p may use? */
static bool faster_idle(struct task_struct *p, u32 cap)
{
	const struct cpumask *idle = scx_bpf_get_idle_cpumask();
	bool ret = false;
	u32 cpu;

	bpf_for(cpu, 0, nr_cpus) {
		if (cpu >= A2_MAX_CPUS)
			break;
		if (cluster_cap[CL_IDX(cpu_cluster[CPU_IDX(cpu)])] > cap &&
		    bpf_cpumask_test_cpu(cpu, idle) &&
		    bpf_cpumask_test_cpu(cpu, p->cpus_ptr)) {
			ret = true;
			break;
		}
	}
	scx_bpf_put_idle_cpumask(idle);
	return ret;
}

/* Preempt the CPU whose task is furthest ahead of @key, if far enough. */
static bool try_preempt(struct task_struct *p, u64 key)
{
	s64 best_d = preempt_margin_ns;
	s32 best = -1;
	struct cpu_ctx *cctx;
	u32 cpu;

	bpf_for(cpu, 0, nr_cpus) {
		s64 d;

		if (cpu >= A2_MAX_CPUS)
			break;
		if (!bpf_cpumask_test_cpu(cpu, p->cpus_ptr))
			continue;
		d = (s64)(READ_ONCE(cpu_ctxs[CPU_IDX(cpu)].cur_vt) - key);
		if (d > best_d) {
			best_d = d;
			best = cpu;
		}
	}
	cctx = cpu_ctx_of(best);
	if (!cctx)
		return false;
	cctx->cur_vt = key;
	scx_bpf_kick_cpu(best, SCX_KICK_PREEMPT);
	stat_inc(A2_STAT_PREEMPT);
	return true;
}

s32 BPF_STRUCT_OPS(aleph2_select_cpu, struct task_struct *p, s32 prev_cpu, u64 wake_flags)
{
	struct task_ctx *t = task_ctx_of(p);
	u64 now;
	s32 cpu;

	if (!t)
		return prev_cpu;

	now = bpf_ktime_get_ns();
	task_wake(p, t, now);
	t->wake_done = 1;

	cpu = pick_idle(p, prev_cpu, placement_speed(t, now), -1, frame_first(p, t));
	if (cpu >= 0) {
		struct cpu_ctx *cctx = cpu_ctx_of(cpu);

		/*
		 * The waker sets the clock the woken task will want, now: it
		 * is there when the task arrives, and it is asked for before
		 * the waker goes to sleep and drops its own. Asked for by the
		 * task itself on arrival, it comes within schedutil's rate
		 * limit of that drop and is lost until the next tick: at
		 * every fork and every join of a frame. No rq is locked here.
		 */
		if (cctx && !no_prearm)
			cpu_set_speed(cpu, cctx, task_speed(t, now), false);
		scx_bpf_dsq_insert(p, SCX_DSQ_LOCAL, slice_ns, 0);
		stat_inc(A2_STAT_DIRECT);
		return cpu;
	}
	return prev_cpu;
}

void BPF_STRUCT_OPS(aleph2_runnable, struct task_struct *p, u64 enq_flags)
{
	struct task_ctx *t = task_ctx_of(p);

	if (!t)
		return;
	/* wakeups that skipped select_cpu: tasks bound to one CPU */
	if (!t->wake_done && (enq_flags & SCX_ENQ_WAKEUP))
		task_wake(p, t, bpf_ktime_get_ns());
	t->wake_done = 0;
}

void BPF_STRUCT_OPS(aleph2_enqueue, struct task_struct *p, u64 enq_flags)
{
	struct task_ctx *t = task_ctx_of(p);
	s32 task_cpu = scx_bpf_task_cpu(p);
	struct cpu_ctx *cctx;
	u64 now, vt, req, key;
	u32 speed;
	s32 cpu;

	if (!t) {
		scx_bpf_dsq_insert(p, SCX_DSQ_GLOBAL, slice_ns, enq_flags);
		return;
	}

	/* virtual deadline: virtual runtime plus the burst it is expected to run */
	vt = t->vtime;
	if (time_before(vt, vtime_now - credit_ns))
		vt = vtime_now - credit_ns;
	t->vtime = vt;
	req = t->burst_avg < slice_ns ? t->burst_avg : slice_ns;
	key = vt + req * 100 / p->scx.weight;

	if (p->nr_cpus_allowed == 1 || is_migration_disabled(p)) {
		cctx = cpu_ctx_of(task_cpu);
		if (cctx && ((p->flags & PF_KTHREAD) ||
			     (s64)(cctx->cur_vt - key) > (s64)preempt_margin_ns))
			enq_flags |= SCX_ENQ_PREEMPT;
		scx_bpf_dsq_insert(p, SCX_DSQ_LOCAL_ON | task_cpu, slice_ns, enq_flags);
		stat_inc(A2_STAT_PINNED);
		return;
	}

	/*
	 * Nothing else wants this CPU and the task's slice is over, which the
	 * tick lets happen only to a job that needs more than this cluster
	 * has: give it an idle CPU of a faster one, or let it go on here.
	 */
	if (enq_flags & SCX_ENQ_LAST) {
		if (t->moved == 1) {
			t->moved = 2;
			cpu = pick_idle(p, task_cpu, A2_ONE, cluster_of(task_cpu), -1);
			if (cpu >= 0) {
				scx_bpf_dsq_insert(p, SCX_DSQ_LOCAL_ON | cpu, slice_ns, 0);
				stat_inc(A2_STAT_MOVE);
				return;
			}
		}
		scx_bpf_dsq_insert(p, SCX_DSQ_LOCAL, slice_ns, enq_flags);
		return;
	}

	now = bpf_ktime_get_ns();
	speed = placement_speed(t, now);

	cpu = pick_idle(p, task_cpu, speed, -1, frame_first(p, t));
	if (cpu >= 0) {
		scx_bpf_dsq_insert(p, SCX_DSQ_LOCAL_ON | cpu, slice_ns, 0);
		stat_inc(A2_STAT_DIRECT);
		return;
	}

	scx_bpf_dsq_insert_vtime(p, SHARED_DSQ, slice_ns, key, enq_flags);
	stat_inc(A2_STAT_SHARED);
	if ((enq_flags & SCX_ENQ_WAKEUP) && try_preempt(p, key))
		return;
	/* Publish before nudging a compatible rq. This closes the idle race
	 * without repeatedly kicking unrelated idle CPUs for an affinity queue. */
	if (!bpf_cpumask_test_cpu(task_cpu, p->cpus_ptr))
		task_cpu = scx_bpf_pick_any_cpu(p->cpus_ptr, 0);
	if (task_cpu >= 0)
		scx_bpf_kick_cpu(task_cpu, SCX_KICK_IDLE);
}

void BPF_STRUCT_OPS(aleph2_dispatch, s32 cpu, struct task_struct *prev)
{
	scx_bpf_dsq_move_to_local(SHARED_DSQ, 0);
}

/* Charge the time @p ran since the last charge. */
static __always_inline void account(struct task_struct *p, struct task_ctx *t, s32 cpu, u64 now)
{
	u64 dt = now - t->run_start;

	if (!t->run_start || (s64)dt <= 0)
		return;
	t->run_start = now;
	t->burst_ns += dt;
	t->vtime += dt * 100 / p->scx.weight;
	if (dbg) {
		struct a2_dbg *d = dbg_of(p->pid);
		struct cpu_ctx *cc = cpu_ctx_of(cpu);

		if (d && cc) {
			d->run_ns += dt;
			if (cpu >= 0 && cpu < A2_MAX_CPUS &&
			    cluster_cap[CL_IDX(cpu_cluster[CPU_IDX(cpu)])] >= top_cap)
				d->big_ns += dt;
			if (cc->speed > dbg_hot)
				d->hot_ns += dt;
			if (cc->speed > d->max_req)
				d->max_req = cc->speed;
			d->live = t->f_live;
			d->med = t->nmed;
			if (t->acap)
				d->acap = t->acap;
			d->root = t->f_root;
		}
	}
	u32 perf = cpu_perf_now(cpu);
	u64 work = (dt * perf) >> 10;
	t->burst_work += work;
	if (t->f_live) {
		t->f_work += work;
		t->path_work += work;
	}
	util_update(t, now, perf);
}

void BPF_STRUCT_OPS(aleph2_running, struct task_struct *p)
{
	struct task_ctx *t = task_ctx_of(p);
	s32 cpu = scx_bpf_task_cpu(p);
	struct cpu_ctx *cctx = cpu_ctx_of(cpu);
	u64 now;

	if (!t || !cctx)
		return;
	now = bpf_ktime_get_ns();
	util_update(t, now, 0);
	uclamp_read(p, t);
	t->run_start = now;
	if (t->wake_ts && t->short_wakes >= 3) {
		if (t->delivery_late + now - t->wake_ts > A2_WAKE_BUDGET_US * 1000ULL)
			t->needs_latency = 1;
		if (t->needs_latency)
			latency_vote();
	}
	t->wake_ts = 0;
	if (time_before(t->vtime, vtime_now - credit_ns))
		t->vtime = vtime_now - credit_ns;
	if (time_before(vtime_now, t->vtime))
		vtime_now = t->vtime;
	cctx->cur_vt = t->vtime;
	apply_speed(t, cpu, now, false);
}

void BPF_STRUCT_OPS(aleph2_tick, struct task_struct *p)
{
	struct task_ctx *t = task_ctx_of(p);
	s32 cpu = scx_bpf_task_cpu(p);
	struct cpu_ctx *cctx = cpu_ctx_of(cpu);
	u64 now;
	u32 before;
	bool lone;

	if (!t || !cctx)
		return;
	lone = !scx_bpf_dsq_nr_queued(SHARED_DSQ) &&
	       !scx_bpf_dsq_nr_queued(SCX_DSQ_LOCAL_ON | cpu);
	now = bpf_ktime_get_ns();
	account(p, t, cpu, now);
	cctx->cur_vt = t->vtime;
	if (time_before(vtime_now, t->vtime))
		vtime_now = t->vtime;
	before = cctx->speed;
	apply_speed(t, cpu, now, true);
	if (t->f_live && cctx->speed > before)
		stat_inc(A2_STAT_ESCALATE);

	/*
	 * A frame job that has outlived the 8 remembered ones and needs more
	 * than this cluster has even flat out gives its CPU up once, to be
	 * placed on a faster one. Anything else keeps a CPU nobody waits for
	 * without a trip through the queues.
	 */
	if (!no_move && t->f_live && !t->moved && p->nr_cpus_allowed > 1 &&
	    t->path_work > t->px[7]) {
		u32 cap = cluster_cap[CL_IDX(cluster_of(cpu))];

		if (cap < top_cap && lone && pace_speed(t, now, 0) > cap &&
		    faster_idle(p, cap)) {
			t->moved = 1;
			scx_bpf_task_set_slice(p, 0);
			return;
		}
	}
	if (lone)
		scx_bpf_task_set_slice(p, slice_ns);
}

static __always_inline void report_member_completion(struct task_struct *p, struct task_ctx *t, u64 now)
{
	struct task_struct *root;
	struct task_ctx *r;

	if (!t->f_live || t->f_root == p->pid || !time_before(now, t->f_dl + (t->f_dl - t->f_start)))
		return;
	root = bpf_task_from_pid(t->f_root);
	if (!root)
		return;
	r = task_ctx_of(root);
	if (r && root->tgid == p->tgid && READ_ONCE(r->root_start) == t->f_start) {
		u64 old = READ_ONCE(r->root_finish);
		u64 mark = READ_ONCE(r->root_path);
		u64 path = t->f_start + t->path_work;

		if (mark >= t->f_start && mark < path &&
		    __sync_val_compare_and_swap(&r->root_path, mark, path) == mark)
			WRITE_ONCE(r->crit_end, p->pid);
		if (old >= t->f_start && old < now)
			__sync_val_compare_and_swap(&r->root_finish, old, now);
	}
	bpf_task_release(root);
}

void BPF_STRUCT_OPS(aleph2_stopping, struct task_struct *p, bool runnable)
{
	struct task_ctx *t = task_ctx_of(p);
	u64 now;

	if (!t)
		return;
	now = bpf_ktime_get_ns();
	account(p, t, scx_bpf_task_cpu(p), now);
	if (runnable)
		return;

	/* the burst is over */
	t->burst_avg = (t->burst_avg * 3 + t->burst_ns) >> 2;
	t->burst_ns = 0;
	t->prev_work = t->burst_work;
	t->burst_work = 0;
	report_member_completion(p, t, now);
	t->last_sleep = now;
	if (t->u_fast > t->util_est)
		t->util_est = t->u_fast;
	else
		t->util_est -= (t->util_est - t->u_fast) >> 2;
}

void BPF_STRUCT_OPS(aleph2_update_idle, s32 cpu, bool idle)
{
	struct cpu_ctx *cctx = cpu_ctx_of(cpu);

	if (!idle || !cctx)
		return;
	cctx->cur_vt = 0;
	if (no_clock)
		return;
	/* an idle CPU asks for nothing, so its policy follows the busy ones */
	cctx->speed = 0;
	if (cctx->target) {
		cctx->target = 0;
		scx_bpf_cpuperf_set(cpu, 0);
	}
}

void BPF_STRUCT_OPS(aleph2_enable, struct task_struct *p)
{
	struct task_ctx *t = task_ctx_of(p);

	if (t)
		t->vtime = vtime_now;
}

s32 BPF_STRUCT_OPS(aleph2_init_task, struct task_struct *p, struct scx_init_task_args *args)
{
	struct task_ctx *t;

	t = bpf_task_storage_get(&task_ctxs, p, 0, BPF_LOCAL_STORAGE_GET_F_CREATE);
	if (!t)
		return -ENOMEM;
	t->vtime = vtime_now;
	/* nothing is known about a new task: start it in the middle, not at the bottom */
	t->util_est = new_task_util;
	t->u_ts = bpf_ktime_get_ns();
	t->umax = A2_ONE;
	return 0;
}

s32 BPF_STRUCT_OPS_SLEEPABLE(aleph2_init)
{
	u32 cpu;

	/* what the kernel set every CPU to when it enabled us */
	bpf_for(cpu, 0, A2_MAX_CPUS)
		cpu_ctxs[CPU_IDX(cpu)].target = A2_ONE;
	return scx_bpf_create_dsq(SHARED_DSQ, -1);
}

void BPF_STRUCT_OPS(aleph2_exit, struct scx_exit_info *ei)
{
	UEI_RECORD(uei, ei);
}

/*
 * The kernel starts every CPU at full scale. Run once by the loader after
 * attaching: CPUs that are idle now would hold their policy at the top until
 * they next run something.
 */
SEC("syscall")
int aleph2_reset_perf(void *ctx)
{
	u32 cpu;

	if (no_clock)
		return 0;
	bpf_for(cpu, 0, nr_cpus) {
		struct cpu_ctx *cctx = cpu_ctx_of(cpu);

		if (!cctx)
			break;
		if (cctx->speed)
			continue;
		cctx->target = 0;
		scx_bpf_cpuperf_set(cpu, 0);
	}
	return 0;
}

SCX_OPS_DEFINE(aleph2_ops,
	       .select_cpu		= (void *)aleph2_select_cpu,
	       .runnable		= (void *)aleph2_runnable,
	       .enqueue			= (void *)aleph2_enqueue,
	       .dispatch		= (void *)aleph2_dispatch,
	       .running			= (void *)aleph2_running,
	       .tick			= (void *)aleph2_tick,
	       .stopping		= (void *)aleph2_stopping,
	       .update_idle		= (void *)aleph2_update_idle,
	       .enable			= (void *)aleph2_enable,
	       .init_task		= (void *)aleph2_init_task,
	       .init			= (void *)aleph2_init,
	       .exit			= (void *)aleph2_exit,
	       .flags			= SCX_OPS_KEEP_BUILTIN_IDLE | SCX_OPS_ENQ_LAST,
	       .timeout_ms		= 5000,
	       .name			= "aleph2");
