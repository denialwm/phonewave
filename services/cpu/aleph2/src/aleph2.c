/* SPDX-License-Identifier: GPL-2.0 */
/*
 * aleph2 loader: reads the phone's topology, frequency tables and energy
 * model, turns them into the tables the BPF scheduler looks speeds up in,
 * loads it and reports.
 */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <signal.h>
#include <time.h>
#include <dirent.h>
#include <libgen.h>
#include <math.h>
#include <bpf/bpf.h>
#include <scx/common.h>
#include "aleph2.h"
#include "aleph2.bpf.skel.h"

#define MAX_OPPS 96

struct opp {
	unsigned long freq;	/* kHz */
	unsigned long perf;	/* capacity at this frequency */
	unsigned long cost;	/* energy per unit of work */
	unsigned long power;
};

struct cluster {
	int leader;
	int nr_cpus;
	int cpus[A2_MAX_CPUS];
	unsigned long cap;
	int nr_opps;
	struct opp opps[MAX_OPPS];	/* efficient ones, ascending */
};

static struct cluster clusters[A2_MAX_CLUSTERS];
static int nr_clusters;
static int nr_cpus;
static int cpu_cluster[A2_MAX_CPUS];

static bool verbose;
static int stats_secs;
static int dbg_secs;
static long crossover = -1;	/* -x: from this speed on, the fastest cluster first */

struct a2_dbg {
	__u64 hot_ns, run_ns, big_ns, period;
	__u32 acap, need, max_req, frames, root, med;
	__u32 skipped;
	__u8 live;
};

/* Print the threads that held the clock high, hottest first, and reset. */
static void dump_dbg(struct aleph2 *skel)
{
	int fd = bpf_map__fd(skel->maps.dbg_map);
	__u32 key, next, *prev = NULL, keys[4096];
	struct a2_dbg v[4096], z = {};
	int n = 0, order[4096];

	while (n < 4096 && !bpf_map_get_next_key(fd, prev, &next)) {
		keys[n] = next;
		if (!bpf_map_lookup_elem(fd, &next, &v[n]))
			n++;
		key = next;
		prev = &key;
	}
	for (int i = 0; i < n; i++)
		order[i] = i;
	for (int i = 1; i < n; i++)
		for (int j = i; j > 0 && v[order[j]].hot_ns > v[order[j - 1]].hot_ns; j--) {
			int t = order[j]; order[j] = order[j - 1]; order[j - 1] = t;
		}
	printf("--- hot (request > 450) ms, run ms, max request, frame: period ms, frames, skipped beats, need, ceiling\n");
	for (int i = 0; i < n && i < 25; i++) {
		struct a2_dbg *d = &v[order[i]];
		char comm[32] = "?", path[64];
		FILE *f;

		snprintf(path, sizeof(path), "/proc/%u/comm", keys[order[i]]);
		if ((f = fopen(path, "r"))) {
			if (fgets(comm, sizeof(comm), f))
				comm[strcspn(comm, "\n")] = 0;
			fclose(f);
		}
		if (!d->run_ns && !d->frames)
			continue;
		printf("%7u %-16s hot %6.0f run %6.0f big %6.0f max %4u live %u root %7u | per %5.2f fr %5u skip %4u need %4u cap %4u med %4u\n",
		       keys[order[i]], comm, d->hot_ns / 1e6, d->run_ns / 1e6, d->big_ns / 1e6, d->max_req, d->live, d->root,
		       d->period / 1e6, d->frames, d->skipped, d->need, d->acap, d->med);
	}
	fflush(stdout);
	for (int i = 0; i < n; i++)
		bpf_map_delete_elem(fd, &keys[i]);
	(void)z;
}
static volatile int exit_req;

/*
 * Critical placement (-K N). The BPF side credits every thread on a frame's
 * longest chain of wakes with its own work in that frame. Every 500 ms the
 * threads are ranked by that work a second (in cores at full capacity,
 * smoothed), and the N at the top, from 5 % of a core, go to the fastest
 * cluster first; one stays there down to 2.5 %.
 */
static int crit_n = 2;
struct a2_crit {
	__u64 work;
	__u32 tgid, frames;
};
#define CRIT_TAB 256
static struct {
	__u32 pid;
	double score;
	bool in;
} crit_tab[CRIT_TAB];
static int crit_tab_n;
static u64 crit_last;

static void thread_comm(__u32 pid, char *comm, size_t len)
{
	char path[64];
	FILE *f;

	snprintf(comm, len, "?");
	snprintf(path, sizeof(path), "/proc/%u/comm", pid);
	if ((f = fopen(path, "r"))) {
		if (fgets(comm, len, f))
			comm[strcspn(comm, "\n")] = 0;
		fclose(f);
	}
}

static bool crit_update(struct aleph2 *skel, u64 now)
{
	static __u32 keys[4096];
	static double rate[4096];
	int fd = bpf_map__fd(skel->maps.crit_map);
	int sfd = bpf_map__fd(skel->maps.crit_set);
	double dt = crit_last ? (now - crit_last) / 1e9 : 0;
	__u32 key, next, *prev = NULL;
	struct a2_crit v;
	int n = 0, chosen = 0;

	crit_last = now;
	while (n < 4096 && !bpf_map_get_next_key(fd, prev, &next)) {
		if (!bpf_map_lookup_elem(fd, &next, &v)) {
			keys[n] = next;
			rate[n] = dt > 0 ? v.work / 1e9 / dt : 0;
			n++;
		}
		key = next;
		prev = &key;
	}
	for (int i = 0; i < n; i++)
		bpf_map_delete_elem(fd, &keys[i]);

	/* smooth over ~2 s: a thread off the path for a few frames stays where it is */
	for (int j = 0; j < crit_tab_n; j++)
		crit_tab[j].score *= 0.75;
	for (int i = 0; i < n; i++) {
		int j;

		for (j = 0; j < crit_tab_n && crit_tab[j].pid != keys[i]; j++)
			;
		if (j == crit_tab_n) {
			if (crit_tab_n == CRIT_TAB || rate[i] < 0.01)
				continue;
			crit_tab[crit_tab_n].pid = keys[i];
			crit_tab[crit_tab_n].score = 0;
			crit_tab[crit_tab_n].in = false;
			crit_tab_n++;
		}
		crit_tab[j].score += rate[i] / 4;
	}
	/* highest first */
	for (int i = 1; i < crit_tab_n; i++)
		for (int j = i; j > 0 && crit_tab[j].score > crit_tab[j - 1].score; j--) {
			__typeof__(crit_tab[0]) t = crit_tab[j];

			crit_tab[j] = crit_tab[j - 1];
			crit_tab[j - 1] = t;
		}
	for (int j = 0; j < crit_tab_n; j++) {
		bool want = chosen < crit_n && crit_tab[j].score >= (crit_tab[j].in ? 0.01 : 0.05);
		char comm[32];

		if (want)
			chosen++;
		if (want == crit_tab[j].in)
			continue;
		crit_tab[j].in = want;
		if (want) {
			__u8 one = 1;

			bpf_map_update_elem(sfd, &crit_tab[j].pid, &one, BPF_ANY);
		} else {
			bpf_map_delete_elem(sfd, &crit_tab[j].pid);
		}
		thread_comm(crit_tab[j].pid, comm, sizeof(comm));
		printf("aleph2: critical %c %u %s (%.3f)\n", want ? '+' : '-', crit_tab[j].pid, comm,
		       crit_tab[j].score);
		fflush(stdout);
	}
	/* forget what has faded and is not placed */
	for (int j = 0; j < crit_tab_n; ) {
		if (!crit_tab[j].in && crit_tab[j].score < 0.003)
			crit_tab[j] = crit_tab[--crit_tab_n];
		else
			j++;
	}
	return n > 0 || crit_tab_n > 0;
}

static const char help_fmt[] =
"aleph2: a sched_ext scheduler for phones.\n"
"\n"
"Usage: %s [-s SECS] [-F] [-C] [-M] [-P] [-Q] [-m MARGIN] [-k KEEP] [-a ALPHA] [-p] [-v]\n"
"\n"
"  -s SECS       Print counters every SECS seconds\n"
"  -F            No frames: only the utilization and run rules set the clock\n"
"  -C            No clock control: every CPU stays at full scale\n"
"  -Q            Disable the adaptive idle wake-latency request\n"
"  -u            Place tasks without their utilization clamps (sched_setattr uclamp)\n"
"  -B            Waiting tasks do not send the clock to full speed (default)\n"
"  -R            The run rule leaves frame members alone (default)\n"
"  -T            Plan frames for the last 8 paths, not the worst of 256 (default)\n"
"  -A            No per-root ceiling learned from late frames\n"
"  -U            The frame ceiling bounds the utilization rule too (default)\n"
"  -e MODE       balanced (default): frame jobs on the main cluster, the fastest\n"
"                cluster for heavy load; performance: from speed 400 the fastest first\n"
"  -x SPEED      From SPEED on, place on the fastest cluster first (0; performance 400)\n"
"  -O            Frame members learn their own ceiling (default)\n"
"  -3            Turn 3's rules: undo every default above, -x 0 -m 48 -k 128\n"
"  -f            A frame job starts at its typical need, not slow with a fast end\n"
"  -L            Place frame jobs by their typical need, not the plan's start\n"
"  -c CAP        Most a frame plan asks for, of 1024\n"
"  -K N          The N threads frames wait for most go to the fastest cluster first\n"
"                (default 2, 0 turns it off)\n"
"  -M            Never move a running frame job to a faster cluster (default)\n"
"  -P            The waker does not set the woken task's clock\n"
"  -m MARGIN     A frame's plan ends MARGIN/256 of the period early (8)\n"
"  -k KEEP       A plan keeps at most KEEP/256 of the time left for its tail (32)\n"
"  -a ALPHA      Exponent of the power curve, instead of the energy model's\n"
"  -p            Print the tables and exit\n"
"  -v            Print libbpf debug messages\n"
"  -h            Display this help and exit\n";

static int libbpf_print_fn(enum libbpf_print_level level, const char *format, va_list args)
{
	if (level == LIBBPF_DEBUG && !verbose)
		return 0;
	return vfprintf(stderr, format, args);
}

static void sig_handler(int sig)
{
	exit_req = 1;
}

static int read_str(char *buf, size_t len, const char *fmt, ...)
{
	char path[256];
	va_list ap;
	FILE *f;
	size_t n;

	va_start(ap, fmt);
	vsnprintf(path, sizeof(path), fmt, ap);
	va_end(ap);
	f = fopen(path, "r");
	if (!f)
		return -1;
	n = fread(buf, 1, len - 1, f);
	fclose(f);
	buf[n] = 0;
	return 0;
}

static long read_long(const char *fmt, ...)
{
	char path[256], buf[64];
	va_list ap;
	FILE *f;
	long v = -1;

	va_start(ap, fmt);
	vsnprintf(path, sizeof(path), fmt, ap);
	va_end(ap);
	f = fopen(path, "r");
	if (!f)
		return -1;
	if (fgets(buf, sizeof(buf), f))
		v = strtol(buf, NULL, 0);
	fclose(f);
	return v;
}

static int cmp_opp(const void *a, const void *b)
{
	const struct opp *x = a, *y = b;

	return x->freq < y->freq ? -1 : x->freq > y->freq;
}

/* frequencies cpufreq may use, 0 terminated; empty when unknown */
static void read_freqs(int leader, unsigned long *freqs, int max)
{
	char buf[4096], *s, *tok;
	int n = 0;

	freqs[0] = 0;
	if (read_str(buf, sizeof(buf),
		     "/sys/devices/system/cpu/cpu%d/cpufreq/scaling_available_frequencies", leader)) {
		/* time_in_state: "freq time" per line */
		if (read_str(buf, sizeof(buf),
			     "/sys/devices/system/cpu/cpu%d/cpufreq/stats/time_in_state", leader))
			return;
		for (s = strtok_r(buf, "\n", &tok); s && n < max - 1; s = strtok_r(NULL, "\n", &tok))
			freqs[n++] = strtoul(s, NULL, 10);
	} else {
		for (s = strtok_r(buf, " \n", &tok); s && n < max - 1; s = strtok_r(NULL, " \n", &tok))
			freqs[n++] = strtoul(s, NULL, 10);
	}
	freqs[n] = 0;
}

static bool freq_listed(const unsigned long *freqs, unsigned long f)
{
	int i;

	if (!freqs[0])
		return true;
	for (i = 0; freqs[i]; i++)
		if (freqs[i] == f)
			return true;
	return false;
}

/* operating points from the energy model; false when it has none for @cl */
static bool read_em(struct cluster *cl, const unsigned long *freqs)
{
	char dir[128], path[512];
	struct dirent *de;
	DIR *d;

	snprintf(dir, sizeof(dir), "/sys/kernel/debug/energy_model/cpu%d", cl->leader);
	d = opendir(dir);
	if (!d)
		return false;
	while ((de = readdir(d)) && cl->nr_opps < MAX_OPPS) {
		struct opp *o = &cl->opps[cl->nr_opps];
		long perf, cost, power;

		if (strncmp(de->d_name, "ps:", 3))
			continue;
		o->freq = strtoul(de->d_name + 3, NULL, 10);
		snprintf(path, sizeof(path), "%s/%s", dir, de->d_name);
		if (read_long("%s/inefficient", path) == 1 || !freq_listed(freqs, o->freq))
			continue;
		perf = read_long("%s/performance", path);
		cost = read_long("%s/cost", path);
		power = read_long("%s/power", path);
		if (perf <= 0)
			continue;
		o->perf = perf;
		o->power = power > 0 ? power : 0;
		o->cost = cost > 0 ? cost : (power > 0 ? power * 10 / perf : perf);
		cl->nr_opps++;
	}
	closedir(d);
	return cl->nr_opps > 0;
}

/* without an energy model: capacity scales with frequency, cost with its square */
static void guess_opps(struct cluster *cl, const unsigned long *freqs)
{
	unsigned long max = 0;
	int i;

	for (i = 0; freqs[i]; i++)
		if (freqs[i] > max)
			max = freqs[i];
	for (i = 0; freqs[i] && cl->nr_opps < MAX_OPPS; i++) {
		struct opp *o = &cl->opps[cl->nr_opps++];

		o->freq = freqs[i];
		o->perf = cl->cap * freqs[i] / max;
		if (!o->perf)
			o->perf = 1;
		o->cost = 1000 + o->perf * o->perf / 256;
	}
	if (!cl->nr_opps) {
		cl->opps[0] = (struct opp){ .freq = 1, .perf = cl->cap, .cost = 1000 };
		cl->nr_opps = 1;
	}
}

static void discover(void)
{
	unsigned long freqs[MAX_OPPS + 1];
	int cpu, c, i;

	nr_cpus = libbpf_num_possible_cpus();
	if (nr_cpus > A2_MAX_CPUS)
		nr_cpus = A2_MAX_CPUS;

	for (cpu = 0; cpu < nr_cpus; cpu++) {
		char buf[256];
		int leader = 0;

		/* a cluster is a cpufreq policy; without cpufreq, one cluster */
		if (!read_str(buf, sizeof(buf),
			      "/sys/devices/system/cpu/cpu%d/cpufreq/related_cpus", cpu))
			leader = atoi(buf);
		for (c = 0; c < nr_clusters; c++)
			if (clusters[c].leader == leader)
				break;
		if (c == nr_clusters) {
			long cap;

			if (nr_clusters == A2_MAX_CLUSTERS) {
				c = nr_clusters - 1;
			} else {
				nr_clusters++;
				clusters[c].leader = leader;
				cap = read_long("/sys/devices/system/cpu/cpu%d/cpu_capacity", cpu);
				clusters[c].cap = cap > 0 ? cap : 1024;
			}
		}
		clusters[c].cpus[clusters[c].nr_cpus++] = cpu;
		cpu_cluster[cpu] = c;
	}

	for (c = 0; c < nr_clusters; c++) {
		struct cluster *cl = &clusters[c];

		read_freqs(cl->leader, freqs, MAX_OPPS + 1);
		if (!read_em(cl, freqs))
			guess_opps(cl, freqs);
		qsort(cl->opps, cl->nr_opps, sizeof(cl->opps[0]), cmp_opp);
		for (i = 0; i < cl->nr_opps; i++)
			if (cl->opps[i].perf > 1024)
				cl->opps[i].perf = 1024;
	}
}

/* the operating point @cl runs a task of @speed at */
static int opp_for(const struct cluster *cl, unsigned long speed)
{
	int i;

	for (i = 0; i < cl->nr_opps - 1; i++)
		if (cl->opps[i].perf >= speed)
			break;
	return i;
}

static unsigned long cluster_max(const struct cluster *cl)
{
	return cl->opps[cl->nr_opps - 1].perf;
}

/*
 * schedutil asks for capacity 1.25 * target and takes the lowest frequency
 * that delivers it, so operating point i is chosen for targets in
 * (0.8 * perf[i-1], 0.8 * perf[i]]. Aim inside that range; the top point is
 * full scale.
 */
static unsigned target_for(const struct cluster *cl, int i)
{
	unsigned long lo = i ? cl->opps[i - 1].perf : 0;
	unsigned long hi = cl->opps[i].perf;

	if (i == cl->nr_opps - 1)
		return A2_ONE;
	return (lo + (hi - lo) * 6 / 10) * 4 / 5;
}

/*
 * The exponent of power over speed, fitted to the operating points of the
 * energy model (least squares on the logarithms, slopes within clusters). It
 * decides how much slower the likely part of a job may run than its unlikely
 * end: see pace_speed().
 */
static double power_alpha(void)
{
	double sxx = 0, sxy = 0, a;
	int c, i;

	for (c = 0; c < nr_clusters; c++) {
		double mx = 0, my = 0;
		int m = 0;

		for (i = 0; i < clusters[c].nr_opps; i++)
			if (clusters[c].opps[i].power) {
				mx += log(clusters[c].opps[i].perf);
				my += log(clusters[c].opps[i].power);
				m++;
			}
		if (m < 3)
			continue;
		mx /= m;
		my /= m;
		for (i = 0; i < clusters[c].nr_opps; i++)
			if (clusters[c].opps[i].power) {
				double x = log(clusters[c].opps[i].perf) - mx;
				double y = log(clusters[c].opps[i].power) - my;

				sxx += x * x;
				sxy += x * y;
			}
	}
	a = sxx > 0 ? sxy / sxx : 2.0;
	return a < 1.2 ? 1.2 : a > 3.0 ? 3.0 : a;
}

static double alpha_opt;

static void fill_tables(struct aleph2 *skel, bool print)
{
	unsigned long global_max = 0;
	double alpha = alpha_opt > 0 ? alpha_opt : power_alpha();
	int c, b, i, j;

	/* [m]: m of the 8 remembered jobs are longer; the window peak counts
	 * for one job in 32 */
	for (i = 0; i <= 8; i++) {
		double share = i / 8.0 * 31 / 32 + 1.0 / 32;
		long v = lround(1024 * pow(share, 1 / alpha));

		skel->rodata->pace_c[i] = v < 1 ? 1 : v;
	}

	skel->rodata->nr_cpus = nr_cpus;
	skel->rodata->nr_clusters = nr_clusters;
	for (i = 0; i < nr_cpus; i++)
		skel->rodata->cpu_cluster[i] = cpu_cluster[i];
	for (c = 0; c < nr_clusters; c++) {
		struct cluster *cl = &clusters[c];

		skel->rodata->cluster_nr_cpus[c] = cl->nr_cpus;
		for (i = 0; i < cl->nr_cpus; i++)
			skel->rodata->cluster_cpus[c][i] = cl->cpus[i];
		skel->rodata->cluster_cap[c] = cluster_max(cl);
		if (cluster_max(cl) > global_max)
			global_max = cluster_max(cl);
		for (b = 0; b < A2_NR_BUCKETS; b++)
			skel->rodata->perf_tbl[c][b] = target_for(cl, opp_for(cl, b * 16));
	}

	/*
	 * The frame cluster: the main cluster (most CPUs, of those the slower).
	 * On 3+ cluster SoCs where the little tier has the most CPUs (e.g.
	 * 4+3+1 SM8450/SM8475/SM8250/SM8350 or 4+2+2 GS101/GS201), skip the
	 * slowest tier so frame threads land on the mid/performance cluster
	 * rather than the efficiency cores.
	 */
	{
		unsigned long min_cap = global_max;
		int best = -1;

		if (nr_clusters > 2) {
			for (c = 0; c < nr_clusters; c++)
				if (cluster_max(&clusters[c]) < min_cap)
					min_cap = cluster_max(&clusters[c]);
		}
		for (c = 0; c < nr_clusters; c++) {
			if (nr_clusters > 2 && min_cap < global_max &&
			    cluster_max(&clusters[c]) == min_cap)
				continue;
			if (best < 0 || clusters[c].nr_cpus > clusters[best].nr_cpus ||
			    (clusters[c].nr_cpus == clusters[best].nr_cpus &&
			     cluster_max(&clusters[c]) < cluster_max(&clusters[best])))
				best = c;
		}
		skel->rodata->frame_cl = nr_clusters > 1 ? best : -1;
	}
	/* critical threads: the cluster with the highest top speed */
	if (crit_n && nr_clusters > 1) {
		int fast = 0;

		for (c = 1; c < nr_clusters; c++)
			if (cluster_max(&clusters[c]) > cluster_max(&clusters[fast]))
				fast = c;
		skel->rodata->crit_cl = fast;
	}

	/*
	 * Cluster order per speed: those that reach the speed by energy per
	 * unit of work, then the rest by how close they get.
	 */
	for (b = 0; b < A2_NR_BUCKETS; b++) {
		unsigned long speed = b * 16 < global_max ? b * 16 : global_max;
		unsigned long key[A2_MAX_CLUSTERS];
		int order[A2_MAX_CLUSTERS];

		for (c = 0; c < nr_clusters; c++) {
			struct cluster *cl = &clusters[c];

			order[c] = c;
			if (crossover && speed >= crossover)
				key[c] = 1024 - cluster_max(cl);
			else if (cluster_max(cl) >= speed)
				key[c] = cl->opps[opp_for(cl, speed)].cost;
			else
				key[c] = (1UL << 30) + (1024 - cluster_max(cl));
		}
		for (i = 1; i < nr_clusters; i++)
			for (j = i; j > 0 && key[order[j]] < key[order[j - 1]]; j--) {
				int tmp = order[j];

				order[j] = order[j - 1];
				order[j - 1] = tmp;
			}
		for (i = 0; i < nr_clusters; i++)
			skel->rodata->pref_tbl[b][i] = order[i];
	}

	skel->rodata->top_cap = global_max;
	skel->rodata->plan_cap = global_max * 5 / 8 ? : 1;

	if (!print)
		return;
	printf("power ~ speed^%.2f; pace weights:", alpha);
	for (i = 0; i <= 8; i++)
		printf(" %u", skel->rodata->pace_c[i]);
	printf("\n");
	for (c = 0; c < nr_clusters; c++) {
		struct cluster *cl = &clusters[c];

		printf("cluster %d: cpus %d-%d capacity %lu, %d operating points\n", c,
		       cl->cpus[0], cl->cpus[cl->nr_cpus - 1], cl->cap, cl->nr_opps);
		for (i = 0; i < cl->nr_opps; i++)
			printf("  %8lu kHz perf %4lu cost %5lu target %4u\n", cl->opps[i].freq,
			       cl->opps[i].perf, cl->opps[i].cost, target_for(cl, i));
	}
	printf("speed: cluster order\n");
	for (b = 0; b < A2_NR_BUCKETS; b += 4) {
		printf("  %4d:", b * 16);
		for (i = 0; i < nr_clusters; i++)
			printf(" %d", skel->rodata->pref_tbl[b][i]);
		printf("\n");
	}
}

static const char *stat_names[A2_NR_STATS] = {
	[A2_STAT_DIRECT] = "direct",
	[A2_STAT_SHARED] = "shared",
	[A2_STAT_PINNED] = "pinned",
	[A2_STAT_PREEMPT] = "preempt",
	[A2_STAT_FRAMES] = "frames",
	[A2_STAT_FRAMES_LATE] = "late",
	[A2_STAT_INHERIT] = "inherit",
	[A2_STAT_ESCALATE] = "escalate",
	[A2_STAT_BACKLOG] = "backlog",
	[A2_STAT_PERF_SET] = "perf_set",
	[A2_STAT_TIMER] = "timer_wakes",
	[A2_STAT_WAKE_LEASE] = "wake_votes",
	[A2_STAT_MOVE] = "moves",
	[A2_STAT_SKIPPED] = "skipped",
	[A2_STAT_ADOPT] = "adopt",
	[A2_STAT_REPROBE] = "reprobe",
};

static u64 mono_ns(void)
{
	struct timespec ts;

	clock_gettime(CLOCK_MONOTONIC, &ts);
	return (u64)ts.tv_sec * 1000000000 + ts.tv_nsec;
}

static int wake_notice(void *ctx, void *data, size_t size)
{
	return 0;	/* notification only, the latest expiry is in BSS */
}

static void monitor(struct aleph2 *skel, bool with_qos)
{
	struct ring_buffer *events = ring_buffer__new(bpf_map__fd(skel->maps.wake_events),
						      wake_notice, NULL, NULL);
	u64 last[A2_NR_STATS] = {}, next_stats = mono_ns() + (u64)stats_secs * 1000000000;
	u64 next_dbg = mono_ns() + (u64)dbg_secs * 1000000000;
	u64 next_crit = mono_ns();
	bool crit_active = true;
	int qos = -1;
	s32 budget = A2_WAKE_BUDGET_US;

	if (!events)
		with_qos = false;
	while (!exit_req && !UEI_EXITED(skel, uei)) {
		u64 now = mono_ns();
		u64 vote = __atomic_load_n(&skel->bss->last_latency_vote, __ATOMIC_RELAXED);
		s64 remaining = vote ? (s64)(vote + A2_WAKE_HOLD_NS - now) : 0;
		int timeout = 5000;

		if (with_qos && remaining > 0) {
			timeout = (remaining + 999999) / 1000000;
			if (qos < 0) {
				qos = open("/dev/cpu_dma_latency", O_WRONLY | O_CLOEXEC);
				if (qos < 0 || write(qos, &budget, sizeof(budget)) != sizeof(budget)) {
					perror("aleph2: wake latency QoS unavailable");
					if (qos >= 0)
						close(qos);
					qos = -1;
					with_qos = false;
				}
			}
		} else if (qos >= 0) {
			close(qos);
			qos = -1;
		}
		if (stats_secs && now >= next_stats) {
			for (int i = 0; i < A2_NR_STATS; i++) {
				u64 v = skel->bss->stats[i];

				printf("%s=%llu ", stat_names[i], (unsigned long long)(v - last[i]));
				last[i] = v;
			}
			printf("wake_qos=%d\n", qos >= 0);
			fflush(stdout);
			next_stats = now + (u64)stats_secs * 1000000000;
		}
		if (crit_n && now >= next_crit) {
			crit_active = crit_update(skel, now);
			next_crit = now + (crit_active ? 500000000ULL : 5000000000ULL);
		}
		if (crit_n && crit_active && timeout > 500)
			timeout = 500;
		if (stats_secs && timeout > 1000)
			timeout = 1000;
		if (dbg_secs && timeout > 1000)
			timeout = 1000;
		if (dbg_secs && now >= next_dbg) {
			dump_dbg(skel);
			next_dbg = now + (u64)dbg_secs * 1000000000;
		}
		if (events) {
			int err = ring_buffer__poll(events, timeout);

			if (err < 0 && err != -EINTR)
				break;
		} else {
			sleep(1);
		}
	}
	if (qos >= 0)
		close(qos);
	ring_buffer__free(events);
}

int main(int argc, char **argv)
{
	struct aleph2 *skel;
	struct bpf_link *link;
	bool timer_probe = true, with_qos = true, print = false, no_frames = false, no_clock = false, no_uclamp = false;
	/*
	 * The defaults are the clocks tuned against stock Android in Endfield
	 * (2026-12-02): main cluster about 1.58 GHz, mostly low, prime cores
	 * for the heavy frame threads. -3 brings back turn 3's rules.
	 */
	bool no_move = true, no_prearm = false, no_backlog = true, no_run_frames = true, short_peak = true, no_adapt = false, cap_util = true, own_ceiling = true, learned_place = false, flat = false, turn3 = false, performance = false;
	int frame_cap = 0;
	int margin = 8, keep = 32;
	__u64 ecode;
	int early_tries = 0;
	struct timespec t_att, t_end;
	struct bpf_link *timer = NULL;
	int opt;

	libbpf_set_print(libbpf_print_fn);
	signal(SIGINT, sig_handler);
	signal(SIGTERM, sig_handler);

	while ((opt = getopt(argc, argv, "s:D:K:FCMPQBRTAUOL3fue:c:x:m:k:a:pvh")) != -1) {
		switch (opt) {
		case 's':
			stats_secs = atoi(optarg);
			break;
		case 'D':
			dbg_secs = atoi(optarg);
			break;
		case 'K':
			crit_n = atoi(optarg);
			if (crit_n < 0 || crit_n > 16) {
				fprintf(stderr, "-K wants 0 to 16 threads\n");
				return 1;
			}
			break;
		case 'x':
			crossover = strtoul(optarg, NULL, 10);
			break;
		case 'F':
			no_frames = true;
			break;
		case 'C':
			no_clock = true;
			break;
		case 'Q':
			with_qos = false;
			break;
		case 'u':
			no_uclamp = true;
			break;
		case 'M':
			no_move = true;
			break;
		case 'B':
			no_backlog = true;
			break;
		case 'R':
			no_run_frames = true;
			break;
		case 'T':
			short_peak = true;
			break;
		case 'A':
			no_adapt = true;
			break;
		case 'U':
			cap_util = true;
			break;
		case 'O':
			own_ceiling = true;
			break;
		case 'L':
			learned_place = true;
			break;
		case 'e':
			if (!strcmp(optarg, "performance")) {
				performance = true;
			} else if (strcmp(optarg, "balanced")) {
				fprintf(stderr, "aleph2: -e takes balanced or performance\n");
				return 1;
			}
			break;
		case 'f':
			flat = true;
			break;
		case '3':
			turn3 = true;
			break;
		case 'c':
			frame_cap = atoi(optarg);
			break;
		case 'P':
			no_prearm = true;
			break;
		case 'm':
			margin = atoi(optarg);
			if (margin <= 0 || margin >= 256) {
				fprintf(stderr, "-m wants 0 < MARGIN < 256\n");
				return 1;
			}
			break;
		case 'k':
			keep = atoi(optarg);
			if (keep <= 0 || keep >= 256) {
				fprintf(stderr, "-k wants 0 < KEEP < 256\n");
				return 1;
			}
			break;
		case 'a':
			alpha_opt = atof(optarg);
			break;
		case 'p':
			print = true;
			break;
		case 'v':
			verbose = true;
			break;
		default:
			fprintf(stderr, help_fmt, basename(argv[0]));
			return opt != 'h';
		}
	}

	/*
	 * Balanced keeps frame jobs on the frame cluster and lets energy order
	 * the rest; performance sends whatever asks for 400 to the fastest
	 * cluster first. -x overrides either.
	 */
	if (crossover < 0)
		crossover = performance ? 400 : 0;
	if (turn3) {
		no_move = no_backlog = no_run_frames = short_peak = cap_util = own_ceiling = false;
		crossover = 0;
		margin = 48;
		keep = 128;
	}
	discover();
restart:
	skel = SCX_OPS_OPEN(aleph2_ops, aleph2);
	fill_tables(skel, print);
	if (print) {
		aleph2__destroy(skel);
		return 0;
	}
	skel->rodata->no_frames = no_frames;
	skel->rodata->no_clock = no_clock;
	skel->rodata->no_uclamp = no_uclamp;
	skel->rodata->no_move = no_move;
	skel->rodata->no_prearm = no_prearm;
	skel->rodata->no_backlog = no_backlog;
	skel->rodata->no_run_frames = no_run_frames;
	skel->rodata->short_peak = short_peak;
	skel->rodata->no_adapt = no_adapt;
	skel->rodata->cap_util = cap_util;
	skel->rodata->own_ceiling = own_ceiling;
	skel->rodata->learned_place = learned_place;
	skel->rodata->flat = flat;
	skel->rodata->balanced = !performance && !turn3;
	skel->rodata->dbg = dbg_secs > 0;
	if (frame_cap > 0)
		skel->rodata->frame_cap = frame_cap;
	if (margin)
		skel->rodata->margin_256 = margin;
	if (keep)
		skel->rodata->keep_256 = keep;

	bpf_program__set_autoattach(skel->progs.aleph2_timer, false);
	timer_probe = timer_probe && __COMPAT_has_ksym("hrtimer_wakeup");
	bpf_program__set_autoload(skel->progs.aleph2_timer, timer_probe);
	UEI_SET_SIZE(skel, aleph2_ops, uei);
	if (aleph2__load(skel)) {
		aleph2__destroy(skel);
		if (!timer_probe)
			return 1;
		fprintf(stderr, "aleph2: retrying load without optional timer probe\n");
		timer_probe = false;
		goto restart;
	}
	__scx_ops_assoc_prog(skel->progs.aleph2_reset_perf, skel->maps.aleph2_ops, "aleph2_ops");
	link = SCX_OPS_ATTACH(skel, aleph2_ops, aleph2);
	clock_gettime(CLOCK_MONOTONIC, &t_att);
	if (timer_probe) {
		timer = bpf_program__attach_trace(skel->progs.aleph2_timer);
		if (!timer)
			fprintf(stderr, "aleph2: using scheduler wake timestamps only\n");
	}

	/* idle CPUs start at the kernel's full-scale target: drop them */
	{
		LIBBPF_OPTS(bpf_test_run_opts, opts);
		int err = bpf_prog_test_run_opts(bpf_program__fd(skel->progs.aleph2_reset_perf), &opts);

		if (err)
			fprintf(stderr, "aleph2: resetting idle CPU clocks failed: %d\n", err);
	}

	monitor(skel, with_qos);

	if (timer) {
		bpf_link__destroy(timer);
		timer = NULL;
	}
	bpf_link__destroy(link);
	ecode = UEI_REPORT(skel, uei);
	aleph2__destroy(skel);

	if (!exit_req && UEI_ECODE_RESTART(ecode)) {
		goto restart;
	}
	/*
	 * Setting up every task at once can find the kernel short of memory
	 * for one task's storage for a moment (init_task -ENOMEM): an exit
	 * within seconds of attaching gets another try.
	 */
	clock_gettime(CLOCK_MONOTONIC, &t_end);
	if (!exit_req && t_end.tv_sec - t_att.tv_sec < 3 && early_tries++ < 3) {
		fprintf(stderr, "aleph2: stopped right after starting, trying again\n");
		sleep(1);
		goto restart;
	}
	/*
	 * Not asked to stop: the kernel ended the scheduler (a stalled task, an
	 * error), and the service manager may start it again.
	 */
	return exit_req ? 0 : 1;
}
