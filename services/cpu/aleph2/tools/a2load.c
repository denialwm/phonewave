// SPDX-License-Identifier: GPL-2.0
/*
 * a2load: loads to judge a scheduler with, no display needed.
 *
 *   a2load [-t SECS] [-f FPS] [-w WORKERS] [-j UNITS] [-r UNITS] [-V PCT]
 *          [-H PCT] [-S PCT] [-b THREADS] [-g HOGS] [-i]
 *
 * -f  a render thread wakes every 1/FPS s on an absolute grid, runs -r units,
 *     starts -w workers with -j units each (varied by +-V %), waits for them
 *     and runs -r units again. A frame misses when it ends after the next
 *     grid point. -H: chance of a heavy frame (all jobs x2). -S: chance that
 *     one job takes three times as long.
 * -R  a separate vsync thread wakes the renderer on the same grid.
 * -b  background threads: random bursts of work, random sleeps.
 * -g  hogs: threads that never sleep.
 * -i  an interactive thread: sleeps 2..20 ms, reports how late it woke.
 *
 * One unit is a fixed amount of work (a few microseconds at a high clock), so
 * a slower clock makes every job longer. Build on the phone: gcc -O2 -pthread.
 */
#define _GNU_SOURCE
#include <pthread.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

static int secs = 20, fps, workers = 3, job_units = 400, render_units = 150, vary = 30;
static int heavy_pct, spike_pct, bg_threads, hogs, interactive, relay, profile, dump;
static atomic_int stop;
static atomic_ullong units_done;

static uint64_t now_ns(void)
{
	struct timespec ts;

	clock_gettime(CLOCK_MONOTONIC, &ts);
	return ts.tv_sec * 1000000000ull + ts.tv_nsec;
}

static void sleep_until(uint64_t t)
{
	struct timespec ts = { t / 1000000000ull, t % 1000000000ull };

	clock_nanosleep(CLOCK_MONOTONIC, TIMER_ABSTIME, &ts, NULL);
}

static uint64_t rnd(uint64_t *s)
{
	*s ^= *s << 13;
	*s ^= *s >> 7;
	*s ^= *s << 17;
	return *s;
}

static _Thread_local volatile uint64_t sink;

static void work(int units)
{
	uint64_t x = 88172645463325252ull + units;
	int u, i;

	for (u = 0; u < units; u++) {
		for (i = 0; i < 1500; i++)
			x = x * 6364136223846793005ull + 1442695040888963407ull + (x >> 29);
		sink += x;
	}
	atomic_fetch_add(&units_done, units);
}

static int cmp_u64(const void *a, const void *b)
{
	uint64_t x = *(const uint64_t *)a, y = *(const uint64_t *)b;

	return x < y ? -1 : x > y;
}

static uint64_t pct(uint64_t *v, int n, int p)
{
	if (!n)
		return 0;
	qsort(v, n, sizeof(*v), cmp_u64);
	return v[(long)n * p / 100 < n ? (long)n * p / 100 : n - 1];
}

/* fork-join frame */
static pthread_mutex_t mtx = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t go = PTHREAD_COND_INITIALIZER, done = PTHREAD_COND_INITIALIZER;
static int frame_gen, jobs_left, job_size[64], render_done;

static void *worker(void *arg)
{
	int id = (long)arg, seen = 0, n;

	for (;;) {
		pthread_mutex_lock(&mtx);
		while (frame_gen == seen && !render_done)
			pthread_cond_wait(&go, &mtx);
		if (frame_gen == seen) {
			pthread_mutex_unlock(&mtx);
			return NULL;
		}
		seen = frame_gen;
		n = job_size[id];
		pthread_mutex_unlock(&mtx);
		work(n);
		pthread_mutex_lock(&mtx);
		if (!--jobs_left)
			pthread_cond_signal(&done);
		pthread_mutex_unlock(&mtx);
	}
}

#define MAX_SAMPLES 200000
static uint64_t frame_ns[MAX_SAMPLES], lat_ns[MAX_SAMPLES];
static int nr_frames, nr_miss, nr_miss2, nr_lat;
static unsigned char frame_class[MAX_SAMPLES];

/* Optional separate vsync producer. Its own burst ends as soon as it wakes
 * the renderer. While a frame is in flight, newer pulses replace old ones. */
static pthread_mutex_t vsync_mtx = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t vsync = PTHREAD_COND_INITIALIZER;
static uint64_t pulse;

static void *ticker(void *arg)
{
	uint64_t period = 1000000000ull / fps, next = now_ns() + period;

	while (!stop) {
		sleep_until(next);
		pthread_mutex_lock(&vsync_mtx);
		pulse = next;
		pthread_cond_signal(&vsync);
		pthread_mutex_unlock(&vsync_mtx);
		next += period;
	}
	pthread_mutex_lock(&vsync_mtx);
	pthread_cond_broadcast(&vsync);
	pthread_mutex_unlock(&vsync_mtx);
	return NULL;
}

static void *render(void *arg)
{
	uint64_t period = 1000000000ull / fps, seed = 0x9e3779b97f4a7c15ull;
	uint64_t next = now_ns() + period;
	int i;

	while (!stop) {
		uint64_t start, end;
		int mul = 1, spike = 0;

		if (relay) {
			pthread_mutex_lock(&vsync_mtx);
			while (!stop && !pulse)
				pthread_cond_wait(&vsync, &vsync_mtx);
			start = pulse;
			pulse = 0;
			pthread_mutex_unlock(&vsync_mtx);
			if (!start)
				break;
		} else {
			sleep_until(next);
			start = next;
		}
		work(render_units);
		pthread_mutex_lock(&mtx);
		if (heavy_pct && rnd(&seed) % 100 < (unsigned)heavy_pct)
			mul = 2;
		for (i = 0; i < workers; i++) {
			int v = vary ? (int)(rnd(&seed) % (2 * vary + 1)) - vary : 0;

			job_size[i] = job_units * mul * (100 + v) / 100;
		}
		if (spike_pct && rnd(&seed) % 100 < (unsigned)spike_pct) {
			job_size[rnd(&seed) % workers] *= 3;
			spike = 1;
		}
		jobs_left = workers;
		frame_gen++;
		pthread_cond_broadcast(&go);
		while (jobs_left)
			pthread_cond_wait(&done, &mtx);
		pthread_mutex_unlock(&mtx);
		work(render_units);
		end = now_ns();
		if (nr_frames < MAX_SAMPLES) {
			frame_class[nr_frames] = 2 * (mul - 1) + spike;
			frame_ns[nr_frames++] = end - start;
		}
		if (end > start + period)
			nr_miss++;
		if (end > start + 2 * period)
			nr_miss2++;
		next += period;
		while (next <= end)
			next += period;
	}
	pthread_mutex_lock(&mtx);
	render_done = 1;
	pthread_cond_broadcast(&go);
	pthread_mutex_unlock(&mtx);
	return NULL;
}

static void *background(void *arg)
{
	uint64_t seed = 0x2545f4914f6cdd1dull * ((long)arg + 3);

	while (!stop) {
		work(20 + rnd(&seed) % 1500);
		usleep(500 + rnd(&seed) % 30000);
	}
	return NULL;
}

static void *hog(void *arg)
{
	while (!stop)
		work(100);
	return NULL;
}

static void *inter(void *arg)
{
	uint64_t seed = 0xdeadbeefcafef00dull;

	pthread_setname_np(pthread_self(), "a2-inter");
	while (!stop) {
		uint64_t t = now_ns() + 2000000 + rnd(&seed) % 18000000, n;

		sleep_until(t);
		n = now_ns();
		if (nr_lat < MAX_SAMPLES)
			lat_ns[nr_lat++] = n - t;
		work(30);
	}
	return NULL;
}

int main(int argc, char **argv)
{
	pthread_t th[256];
	int n = 0, opt, i;
	uint64_t t0;
	double el;

	while ((opt = getopt(argc, argv, "t:f:w:j:r:V:H:S:b:g:iRPD")) != -1) {
		switch (opt) {
		case 't': secs = atoi(optarg); break;
		case 'f': fps = atoi(optarg); break;
		case 'w': workers = atoi(optarg); break;
		case 'j': job_units = atoi(optarg); break;
		case 'r': render_units = atoi(optarg); break;
		case 'V': vary = atoi(optarg); break;
		case 'H': heavy_pct = atoi(optarg); break;
		case 'S': spike_pct = atoi(optarg); break;
		case 'b': bg_threads = atoi(optarg); break;
		case 'g': hogs = atoi(optarg); break;
		case 'R': relay = 1; break;
		case 'i': interactive = 1; break;
		case 'P': profile = 1; break;
		case 'D': dump = 1; break;
		default: return 1;
		}
	}
	if (workers < 1 || workers > 64 || bg_threads + hogs > 180)
		return 1;

	t0 = now_ns();
	if (fps) {
		if (relay)
			pthread_create(&th[n++], NULL, ticker, NULL);
		for (i = 0; i < workers; i++)
			pthread_create(&th[n++], NULL, worker, (void *)(long)i);
		pthread_create(&th[n++], NULL, render, NULL);
	}
	for (i = 0; i < bg_threads; i++)
		pthread_create(&th[n++], NULL, background, (void *)(long)i);
	for (i = 0; i < hogs; i++)
		pthread_create(&th[n++], NULL, hog, NULL);
	if (interactive)
		pthread_create(&th[n++], NULL, inter, NULL);
	sleep(secs);
	stop = 1;
	for (i = 0; i < n; i++)
		pthread_join(th[i], NULL);
	el = (now_ns() - t0) / 1e9;

	if (fps && profile) {
		uint64_t *v = calloc(nr_frames + 1, sizeof(*v));

		if (!v)
			return 1;
		for (int k = 0; k < 4; k++) {
			int n = 0, misses = 0;
			for (i = 0; i < nr_frames; i++) {
				if (frame_class[i] != k)
					continue;
				v[n++] = frame_ns[i];
				misses += frame_ns[i] > 1000000000ull / fps;
			}
			if (n)
				fprintf(stderr, "heavy=%d spike=%d n=%d misses=%d p50_ms=%.2f p99_ms=%.2f\n",
					k / 2, k % 2, n, misses, pct(v, n, 50) / 1e6, pct(v, n, 99) / 1e6);
		}
		free(v);
	}
	if (fps && dump) {
		for (i = 0; i < nr_frames; i++)
			fprintf(stderr, "%.1f%c", frame_ns[i] / 1e6, i % 20 == 19 ? '\n' : ' ');
		fprintf(stderr, "\n");
	}
	if (fps)
		printf("frames=%d misses_per_min=%.1f over_2x_per_min=%.1f frame_p50_ms=%.2f frame_p99_ms=%.2f ",
		       nr_frames, nr_miss * 60 / el, nr_miss2 * 60 / el,
		       pct(frame_ns, nr_frames, 50) / 1e6, pct(frame_ns, nr_frames, 99) / 1e6);
	if (interactive)
		printf("lat_p50_ms=%.3f lat_p99_ms=%.3f ", pct(lat_ns, nr_lat, 50) / 1e6,
		       pct(lat_ns, nr_lat, 99) / 1e6);
	printf("units_per_s=%.0f\n", atomic_load(&units_done) / el);
	return 0;
}
