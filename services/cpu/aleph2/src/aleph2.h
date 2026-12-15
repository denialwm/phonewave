/* SPDX-License-Identifier: GPL-2.0 */
/* aleph2: what the BPF scheduler and its loader share. */
#ifndef __ALEPH2_H
#define __ALEPH2_H

#define A2_MAX_CPUS	64
#define A2_MAX_CLUSTERS	8
/* Speeds are capacity units, 0..1024, looked up in buckets of 16. */
#define A2_NR_BUCKETS	65
/* array sizes are powers of two so that the BPF side can mask its indexes */
#define A2_BUCKETS_SZ	128
#define A2_WAKE_BUDGET_US 750
#define A2_WAKE_HOLD_NS 80000000ULL
#define A2_ONE		1024

enum a2_stat {
	A2_STAT_DIRECT,		/* placed on an idle CPU */
	A2_STAT_SHARED,		/* queued on the shared queue */
	A2_STAT_PINNED,		/* queued on its only CPU */
	A2_STAT_PREEMPT,	/* a wakeup preempted a running task */
	A2_STAT_FRAMES,		/* frames started by a regular root */
	A2_STAT_FRAMES_LATE,	/* frames that ended past the soft point */
	A2_STAT_INHERIT,	/* wakeups that joined the waker's frame */
	A2_STAT_ESCALATE,	/* ticks that raised the clock inside a frame */
	A2_STAT_BACKLOG,	/* clock decisions forced to full by a backlog */
	A2_STAT_PERF_SET,	/* cpuperf changes */
	A2_STAT_TIMER,
	A2_STAT_WAKE_LEASE,
	A2_STAT_MOVE,		/* frame jobs moved to a faster cluster */
	A2_STAT_SKIPPED,	/* frames whose root next woke a beat or more late */
	A2_STAT_ADOPT,		/* roots that took a shorter period */
	A2_STAT_REPROBE,	/* checks for a shorter period by a locked root */
	A2_NR_STATS,
};

#endif
