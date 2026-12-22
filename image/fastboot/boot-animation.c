// SPDX-License-Identifier: MIT
/*
 * The boot animation every phone shows: the Denial logo, from the early
 * userspace until Denial takes the screen, in three parts.
 * - Start: the crescent grows from its upper tip with a light at its head,
 *   and the two strokes follow from their outer ends.
 * - Loop: while the phone starts, the crescent's tail runs round to its
 *   far tip, its head runs round again from the upper tip, and it rests
 *   whole; the strokes stay.
 * - End: the strokes run out through their tips and the light sweeps the
 *   crescent away from its tail, to black.
 *
 * The early userspace starts it first, in the background, and it outlives
 * the switch to the installed root: it holds /dev, /run and
 * /sys/class/vtconsole open as directories, which follow their mounts
 * there. /run/boot-animation is a FIFO anyone may write to, locked while
 * the logo shows. It draws on whatever /dev/fb0 is, the bootloader's
 * framebuffer and then the display driver's, with the text console taken
 * off it.
 *
 * Anything written to /run/boot-animation plays the end: Denial's launcher,
 * denial-session, writes to it just before Denial starts and lets Denial go
 * once the lock is free. The FIFO is gone once the end has played; the
 * animation then waits for a DRM master to hold the display, Denial through
 * logind, and leaves the console off. Two minutes without Denial play the
 * end too. SIGTERM,
 * from the rescue before it draws its own screen, stops it at once. A DRM
 * master that takes the display without asking stops it within a quarter
 * second. Whenever it leaves with no DRM master holding the display, the
 * console comes back.
 *
 * Usage: boot-animation
 */
#include <errno.h>
#include <fcntl.h>
#include <linux/fb.h>
#include <math.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/file.h>
#include <sys/ioctl.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>

/* The logo on its 1024 x 1024 canvas, as denial-logo-on-dark.svg draws it:
 * the lavender crescent, then the two white strokes. Each subpath is a
 * piece, which grows from the point its outline starts at: the crescent's
 * upper tip and each stroke's outer end. */
#define CANVAS 1024.0f
/* The crescent sweeps round the centre of its outer arc, clockwise from
 * its upper tip, at SWEEP_FROM degrees (y down), through SWEEP_SPAN to
 * its left tip: how far along it a pixel is, is how far round. The
 * strokes run along themselves. */
#define SWEEP_X 512.0f
#define SWEEP_Y 545.0f
#define SWEEP_FROM -84.0f
#define SWEEP_SPAN 268.0f
#define PIECES 3
static const struct {
	uint8_t rgb[3];
	const char *d;
} paths[] = {
	{ { 0xc7, 0xb7, 0xfa },
	  "M556.07 169.708C548.5 152.769 640.345 174.701 642.441 175.451"
	  "C734.922 208.561 811.63 275.138 857.422 362.041"
	  "C903.214 448.944 914.763 549.856 889.788 644.857"
	  "C864.813 739.858 805.13 822.044 722.52 875.191"
	  "C639.91 928.338 540.377 948.584 443.57 931.931"
	  "C346.763 915.279 259.716 862.938 199.613 785.242"
	  "C137.207 704.568 122.405 597.499 121.848 555.457"
	  "C121.836 554.538 122.141 553.643 122.711 552.922"
	  "C123.281 552.201 124.082 551.699 124.979 551.499"
	  "C125.876 551.3 126.815 551.415 127.637 551.826"
	  "C128.459 552.237 129.114 552.919 129.493 553.756"
	  "C165.459 633.305 228.444 697.64 307.373 735.264"
	  "C388.215 773.8 480.292 781.697 566.515 757.491"
	  "C613.457 744.313 654.756 716.048 684.036 677.062"
	  "C720.18 628.936 742.779 572.011 749.485 512.199"
	  "C756.192 452.386 746.762 391.87 722.174 336.934"
	  "C697.587 281.998 658.739 234.648 609.665 199.802"
	  "C593.692 188.459 576.428 179.056 558.238 171.79"
	  "C557.272 171.404 556.494 170.657 556.07 169.708Z" },
	{ { 0xff, 0xff, 0xff },
	  "M131.043 85.133C295.789 233.338 462.665 108.73 613.557 248.436"
	  "C640.646 273.517 661.985 304.165 676.108 338.274"
	  "C688.582 368.401 695.165 400.599 695.547 433.125"
	  "C695.557 433.978 695.294 434.813 694.796 435.506"
	  "C694.298 436.199 693.592 436.715 692.78 436.977"
	  "C691.968 437.24 691.093 437.237 690.283 436.967"
	  "C689.474 436.697 688.771 436.176 688.279 435.479"
	  "C603.471 315.329 479.628 349.158 358.003 339.719"
	  "C230.517 329.826 125.588 207.535 124.368 88.148"
	  "C124.357 87.107 124.753 86.103 125.471 85.349"
	  "C126.189 84.595 127.173 84.15 128.213 84.11"
	  "C129.254 84.07 130.269 84.437 131.043 85.133Z"
	  "M124.541 274.902C117.355 374.434 141.559 522.495 187.214 590.073"
	  "C229.353 652.447 291.063 698.793 362.367 721.96"
	  "C363.216 722.235 364.132 722.219 364.97 721.915"
	  "C365.809 721.61 366.521 721.034 366.994 720.277"
	  "C367.467 719.521 367.674 718.629 367.582 717.741"
	  "C367.49 716.854 367.103 716.023 366.485 715.381"
	  "C283.315 629.014 293.596 570.982 292.119 477.967"
	  "C290.221 358.482 194.71 367.295 131.859 272.972"
	  "C131.397 272.278 130.729 271.746 129.949 271.45"
	  "C129.169 271.154 128.317 271.11 127.51 271.322"
	  "C126.704 271.535 125.984 271.995 125.452 272.636"
	  "C124.919 273.278 124.601 274.07 124.541 274.902Z" },
};

/* Each piece's part in the start and in the end: when it grows, from the
 * first frame, and when it runs out, from the end's first frame, in
 * seconds, and how it eases; and how soft its moving edge is, as a share
 * of its length. The strokes speed away in the end; the crescent eases
 * in and out both ways, its edges sharp. */
enum { EASE_OUT, EASE_IN_OUT, EASE_IN };
static const struct {
	float soft;
	struct {
		float start, length;
		int ease;
	} grow, leave;
} part[PIECES] = {
	/* crescent */
	{ 0.003f, { 0.10f, 1.05f, EASE_IN_OUT }, { 0.15f, 0.75f, EASE_IN_OUT } },
	/* upper stroke */
	{ 0.08f, { 0.72f, 0.62f, EASE_OUT }, { 0.00f, 0.40f, EASE_IN } },
	/* lower stroke */
	{ 0.08f, { 0.90f, 0.62f, EASE_OUT }, { 0.08f, 0.40f, EASE_IN } },
};
/* The loop, every LOOP seconds from the moment the crescent is whole:
 * its tail runs round to the far tip until UNSWEEP of the loop, its head
 * runs round again from the upper tip until RESWEEP, both easing in and
 * out, and it rests whole for the rest. The end lets the part under way
 * finish, and starts no other. */
#define LOOP 2.1f
#define UNSWEEP 0.42f
#define RESWEEP 0.86f
/* The light on the crescent: at its growing head in the start, and at the
 * edge that sweeps it away in the end. It mixes up to STRENGTH of white
 * into the lavender, WIDTH of the crescent's length either side of its
 * centre. */
#define LIGHT_WIDTH 0.11f
#define LIGHT_STRENGTH 0.65f
#define END_S 0.90f
/* Steps along a piece the frame tables hold. */
#define STEPS 4096
#define FRAME_NS (1000000000L / 60)
/* Without Denial: the end after two minutes. After the end: how long
 * Denial may take to hold the display before the console comes back. */
#define GIVE_UP_NS (120 * 1000000000LL)
#define WAIT_NS (30 * 1000000000LL)

static struct piece {
	uint8_t rgb[3];
	float start[2];		/* where the outline starts, on the canvas */
	float *edges;		/* x0 y0 x1 y1 */
	int n, cap;
} pieces[PIECES];
static int npieces;

/* The screen, and the logo's square on it. */
static struct {
	int fd;
	struct fb_var_screeninfo var;
	struct fb_fix_screeninfo fix;
	unsigned bytes;			/* per pixel */
	uint32_t channel[3][256], opaque;
	unsigned size, x0, y0, prev_w, prev_h;
	uint8_t *band;			/* the rows the square covers */
	uint8_t *owner;			/* piece + 1, or 0 */
	uint8_t *cover;			/* how much of the pixel it covers */
	uint16_t *along;		/* how far along the piece, of 65535 */
	int taken;			/* cleared, with the console off it */
	struct fb_cmap probe;
	uint16_t probe_rgb[3];
} fb = { .fd = -1 };

static int dev = -1, run = -1, vtcon = -1, consoled;
static volatile sig_atomic_t stop;

static void fail(const char *what)
{
	fprintf(stderr, "boot-animation: %s\n", what);
	exit(1);
}

static void *grab(size_t bytes)
{
	void *p = calloc(1, bytes);
	if (!p)
		fail("out of memory");
	return p;
}

static void edge(struct piece *p, float x0, float y0, float x1, float y1)
{
	if (p->n == p->cap) {
		p->cap = p->cap ? 2 * p->cap : 512;
		p->edges = realloc(p->edges, (size_t)p->cap * 4 * sizeof *p->edges);
		if (!p->edges)
			fail("out of memory");
	}
	float *e = p->edges + 4 * p->n++;
	e[0] = x0, e[1] = y0, e[2] = x1, e[3] = y1;
}

/* A cubic as 32 lines: under a tenth of a pixel from the curve at any
 * size a screen gives the logo. */
static void cubic(struct piece *p, const float *from, const float *c)
{
	float x = from[0], y = from[1];

	for (int i = 1; i <= 32; i++) {
		float t = i / 32.0f, u = 1 - t;
		float a = u * u * u, b = 3 * u * u * t, d = 3 * u * t * t, e = t * t * t;
		float nx = a * from[0] + b * c[0] + d * c[2] + e * c[4];
		float ny = a * from[1] + b * c[1] + d * c[3] + e * c[5];
		edge(p, x, y, nx, ny);
		x = nx, y = ny;
	}
}

/* The paths above use M, C, L and Z, absolute. */
static void parse(void)
{
	for (unsigned i = 0; i < sizeof paths / sizeof *paths; i++) {
		const char *s = paths[i].d;
		struct piece *p = NULL;
		float at[2] = { 0, 0 }, v[6];
		char cmd = 0;

		for (;;) {
			while (*s == ' ' || *s == ',')
				s++;
			if (!*s)
				break;
			if (strchr("MCLZ", *s))
				cmd = *s++;
			int need = cmd == 'M' || cmd == 'L' ? 2 : cmd == 'C' ? 6 : 0;
			for (int k = 0; k < need; k++) {
				char *end;
				v[k] = strtof(s, &end);
				if (end == s)
					fail("bad logo path");
				for (s = end; *s == ' ' || *s == ','; s++)
					;
			}
			if (cmd != 'M' && !p)
				fail("bad logo path");
			switch (cmd) {
			case 'M':
				if (npieces == PIECES)
					fail("more pieces in the logo than PIECES");
				p = &pieces[npieces++];
				memcpy(p->rgb, paths[i].rgb, 3);
				p->start[0] = at[0] = v[0];
				p->start[1] = at[1] = v[1];
				cmd = 'L';
				break;
			case 'L':
				edge(p, at[0], at[1], v[0], v[1]);
				at[0] = v[0], at[1] = v[1];
				break;
			case 'C':
				cubic(p, at, v);
				at[0] = v[4], at[1] = v[5];
				break;
			case 'Z':
				edge(p, at[0], at[1], p->start[0], p->start[1]);
				at[0] = p->start[0], at[1] = p->start[1];
				cmd = 0;
				break;
			default:
				fail("bad logo path");
			}
		}
	}
	if (npieces != PIECES)
		fail("fewer pieces in the logo than PIECES");
}

/* Of pixel column k, the share right of an edge that runs from xa to xb
 * (xa <= xb) down one row, averaged over the row. */
static float right_of(float xa, float xb, int k)
{
	if (xb - xa < 1e-6f)
		return fminf(fmaxf(k + 1 - xa, 0), 1);
	float a = fminf(fmaxf(xa, k), k + 1), b = fminf(fmaxf(xb, k), k + 1);
	float whole = fmaxf(fminf(xb, k) - xa, 0);
	return (whole + (b - a) * (k + 1 - (a + b) / 2)) / (xb - xa);
}

/* How much of each pixel of the square a piece covers, by signed area:
 * every edge adds, in the row it crosses, the change in coverage from one
 * pixel to the next, and a running sum along the row gives each pixel's. */
static void rasterize(const struct piece *p, float *acc, unsigned n)
{
	unsigned stride = n + 2;
	float scale = n / CANVAS;

	memset(acc, 0, (size_t)stride * n * sizeof *acc);
	for (int i = 0; i < p->n; i++) {
		const float *e = p->edges + 4 * i;
		float x0 = e[0] * scale, y0 = e[1] * scale;
		float x1 = e[2] * scale, y1 = e[3] * scale, dir = 1;

		if (y0 == y1)
			continue;
		if (y0 > y1) {
			float t = x0; x0 = x1; x1 = t;
			t = y0; y0 = y1; y1 = t;
			dir = -1;
		}
		float dxdy = (x1 - x0) / (y1 - y0);
		int last = (int)ceilf(y1);
		if (last > (int)n)
			last = n;
		for (int y = y0 > 0 ? (int)y0 : 0; y < last; y++) {
			float ya = fmaxf(y0, y), yb = fminf(y1, y + 1);
			float d = dir * (yb - ya);
			float xa = x0 + (ya - y0) * dxdy, xb = x0 + (yb - y0) * dxdy;
			if (xa > xb) {
				float t = xa; xa = xb; xb = t;
			}
			xa = fminf(fmaxf(xa, 0), n);
			xb = fminf(fmaxf(xb, 0), n);
			float *row = acc + (size_t)y * stride, before = 0;
			int c1 = (int)xb;
			for (int k = (int)xa; k <= c1; k++) {
				float now = d * right_of(xa, xb, k);
				row[k] += now - before;
				before = now;
			}
			row[c1 + 1] += d - before;
		}
	}
}

/* How far along its piece each pixel is: the shortest way from where the
 * outline starts, inside the piece, in 8 directions. Passes down and up
 * the square until nothing changes; the crescent bends round, so it takes
 * a few. */
static void distances(int piece, float *dist)
{
	const float diag = 1.41421356f;
	unsigned n = fb.size;
	size_t all = (size_t)n * n, seed = 0;
	float best = INFINITY, sx = pieces[piece].start[0] * n / CANVAS;
	float sy = pieces[piece].start[1] * n / CANVAS;

	for (size_t i = 0; i < all; i++) {
		dist[i] = INFINITY;
		if (fb.owner[i] != piece + 1)
			continue;
		float dx = i % n + 0.5f - sx, dy = i / n + 0.5f - sy;
		if (dx * dx + dy * dy < best)
			best = dx * dx + dy * dy, seed = i;
	}
	if (best == INFINITY)
		return;
	dist[seed] = 0;
	for (int changed = 1, round = 0; changed && round < 64; round++) {
		changed = 0;
		for (unsigned y = 1; y < n - 1; y++)
			for (unsigned x = 1; x < n - 1; x++) {
				size_t i = (size_t)y * n + x;
				if (fb.owner[i] != piece + 1)
					continue;
				float d = dist[i];
				d = fminf(d, dist[i - 1] + 1);
				d = fminf(d, dist[i - n] + 1);
				d = fminf(d, dist[i - n - 1] + diag);
				d = fminf(d, dist[i - n + 1] + diag);
				if (d < dist[i])
					dist[i] = d, changed = 1;
			}
		for (unsigned y = n - 2; y >= 1; y--)
			for (unsigned x = n - 2; x >= 1; x--) {
				size_t i = (size_t)y * n + x;
				if (fb.owner[i] != piece + 1)
					continue;
				float d = dist[i];
				d = fminf(d, dist[i + 1] + 1);
				d = fminf(d, dist[i + n] + 1);
				d = fminf(d, dist[i + n + 1] + diag);
				d = fminf(d, dist[i + n - 1] + diag);
				if (d < dist[i])
					dist[i] = d, changed = 1;
			}
	}
}

static float clamp01(float v)
{
	return v < 0 ? 0 : v > 1 ? 1 : v;
}

static uint32_t channel(unsigned v, const struct fb_bitfield *f)
{
	if (!f->length)
		return 0;
	uint32_t top = f->length >= 32 ? UINT32_MAX : (1u << f->length) - 1;
	return (uint32_t)(((uint64_t)v * top + 127) / 255) << f->offset;
}

/* Where the logo goes on this screen, at what size, and what each of its
 * pixels belongs to. 28 mm across where the panel says its size, else
 * a quarter of the shorter side on landscape panels (tablets) or two
 * fifths on portrait ones; always between a quarter and nine twentieths
 * of it. When a second framebuffer replaces the first at the same pixel
 * dimensions (simplefb -> DRM fbdev), keep the already-chosen size so the
 * logo does not jump mid-animation. */
static void layout(void)
{
	unsigned w = fb.var.xres, h = fb.var.yres, shorter = w < h ? w : h;
	unsigned n;
	int reuse = fb.size && fb.owner && w == fb.prev_w && h == fb.prev_h;

	if (reuse) {
		n = fb.size;
	} else {
		n = w > h ? shorter / 4 : shorter * 2 / 5;
		if (fb.var.width > 0 && fb.var.width < 1000)
			n = w * 28 / fb.var.width;
		if (n < shorter / 4)
			n = shorter / 4;
		if (n > shorter * 9 / 20)
			n = shorter * 9 / 20;
		if (n < 16)
			n = 16 > shorter ? shorter : 16;
	}
	fb.size = n;
	fb.prev_w = w;
	fb.prev_h = h;
	fb.x0 = (w - n) / 2;
	fb.y0 = (h - n) / 2;
	fb.bytes = fb.var.bits_per_pixel / 8;
	for (unsigned v = 0; v < 256; v++) {
		fb.channel[0][v] = channel(v, &fb.var.red);
		fb.channel[1][v] = channel(v, &fb.var.green);
		fb.channel[2][v] = channel(v, &fb.var.blue);
	}
	fb.opaque = channel(255, &fb.var.transp);

	free(fb.band);
	fb.band = grab((size_t)n * fb.fix.line_length);
	/* The background, black, as the framebuffer wants it. */
	for (unsigned y = 0; y < n; y++)
		for (unsigned x = 0; x < w; x++)
			memcpy(fb.band + (size_t)y * fb.fix.line_length +
			       (size_t)(x + fb.var.xoffset) * fb.bytes, &fb.opaque, fb.bytes);

	if (reuse)
		return;

	size_t all = (size_t)n * n;
	free(fb.owner), free(fb.cover), free(fb.along);
	fb.owner = grab(all);
	fb.cover = grab(all);
	fb.along = grab(all * sizeof *fb.along);

	float *work = grab((size_t)(n + 2) * n * sizeof *work);
	for (int p = 0; p < npieces; p++) {
		rasterize(&pieces[p], work, n);
		for (unsigned y = 0; y < n; y++) {
			const float *row = work + (size_t)y * (n + 2);
			float sum = 0;
			for (unsigned x = 0; x < n; x++) {
				sum += row[x];
				unsigned c = (unsigned)(fminf(fabsf(sum), 1) * 255 + 0.5f);
				size_t i = (size_t)y * n + x;
				if (c && c > fb.cover[i])
					fb.cover[i] = c, fb.owner[i] = p + 1;
			}
		}
	}
	/* The crescent: how far round. */
	for (size_t i = 0; i < all; i++)
		if (fb.owner[i] == 1) {
			float x = (i % n + 0.5f) * CANVAS / n - SWEEP_X;
			float y = (i / n + 0.5f) * CANVAS / n - SWEEP_Y;
			float round = atan2f(y, x) * 180 / (float)M_PI;
			/* The gap between the tips, opposite the middle. */
			if (round < SWEEP_FROM + SWEEP_SPAN - 360 + (360 - SWEEP_SPAN) / 2)
				round += 360;
			fb.along[i] = (uint16_t)(clamp01((round - SWEEP_FROM) / SWEEP_SPAN) * 65535 + 0.5f);
		}
	/* The strokes: how far along. */
	for (int p = 1; p < npieces; p++) {
		float most = 0;
		distances(p, work);
		for (size_t i = 0; i < all; i++)
			if (fb.owner[i] == p + 1 && work[i] < INFINITY && work[i] > most)
				most = work[i];
		for (size_t i = 0; i < all; i++)
			if (fb.owner[i] == p + 1)
				fb.along[i] = work[i] < INFINITY && most > 0 ?
					(uint16_t)(work[i] / most * 65535 + 0.5f) : 65535;
	}
	free(work);
}

static float smoothstep(float v)
{
	v = clamp01(v);
	return v * v * (3 - 2 * v);
}

static float ease(float v, int how)
{
	v = clamp01(v);
	switch (how) {
	case EASE_IN:
		return v * v * v;
	case EASE_IN_OUT:
		return v < 0.5f ? 4 * v * v * v : 1 - powf(2 - 2 * v, 3) / 2;
	default:
		return 1 - powf(1 - v, 3);
	}
}

/* The crescent in the loop, loop seconds after it is whole: shown from
 * lo to hi along it. */
static void chase(float loop, float *lo, float *hi)
{
	float phase = loop > 0 ? fmodf(loop, LOOP) / LOOP : 1;

	*lo = 0, *hi = 1;
	if (phase < UNSWEEP)
		*lo = ease(phase / UNSWEEP, EASE_IN_OUT);
	else if (phase < RESWEEP)
		*hi = ease((phase - UNSWEEP) / (RESWEEP - UNSWEEP), EASE_IN_OUT);
}

/* The frame t seconds from the first, and e seconds into the end (below 0
 * before it), into fb.band. */
static void render(float t, float e)
{
	static uint16_t shown[PIECES][STEPS], light[PIECES][STEPS];
	unsigned n = fb.size;

	for (int p = 0; p < npieces; p++) {
		float soft = part[p].soft;
		float g = ease((t - part[p].grow.start) / part[p].grow.length, part[p].grow.ease);
		float x = e < 0 ? 0 : ease((e - part[p].leave.start) / part[p].leave.length,
					   part[p].leave.ease);
		float lo = 0, hi = 1;
		if (p == 0) {
			/* The loop goes on into the end only to finish the
			 * part under way: no loop if the end came first. */
			float whole = part[0].grow.start + part[0].grow.length;
			float loop = t - whole;
			if (e >= 0) {
				float began = t - e - whole;
				float cycle = floorf(began / LOOP) * LOOP;
				float phase = (began - cycle) / LOOP;
				float until = phase < UNSWEEP ? UNSWEEP : phase < RESWEEP ? RESWEEP : 0.999f;
				loop = began <= 0 ? 0 : fminf(loop, cycle + until * LOOP);
			}
			chase(loop, &lo, &hi);
		}
		/* Shown between the edge that sweeps it away, the tail, and
		 * the growing one, the head. */
		float head = fminf(g, hi) * (1 + soft), tail = fmaxf(lo, x) * (1 + soft);
		float centre[2] = { 0, 0 }, strength[2] = { 0, 0 };
		if (p == 0) {
			/* At the growing head, fading out at the far tip. */
			centre[0] = head - soft;
			strength[0] = g < 1 ? LIGHT_STRENGTH * (1 - smoothstep((g - 0.85f) / 0.15f)) : 0;
			/* At the tail as the end sweeps it away. */
			if (e >= 0) {
				centre[1] = tail;
				strength[1] = LIGHT_STRENGTH *
					smoothstep((e - part[0].leave.start) / 0.2f) *
					(1 - smoothstep((tail / (1 + soft) - 0.85f) / 0.15f));
			}
		}
		for (int q = 0; q < STEPS; q++) {
			float at = (q + 0.5f) / STEPS, l = 0;
			shown[p][q] = (uint16_t)(256 * smoothstep((head - at) / soft) *
						 (1 - smoothstep((tail - at) / soft)));
			for (int k = 0; k < 2; k++)
				if (strength[k] > 0) {
					float u = (at - centre[k]) / LIGHT_WIDTH;
					l = fmaxf(l, strength[k] * expf(-u * u));
				}
			light[p][q] = (uint16_t)(256 * l);
		}
	}
	for (unsigned y = 0; y < n; y++) {
		uint8_t *row = fb.band + (size_t)y * fb.fix.line_length +
			       (size_t)(fb.x0 + fb.var.xoffset) * fb.bytes;
		const uint8_t *owner = fb.owner + (size_t)y * n;
		const uint8_t *cover = fb.cover + (size_t)y * n;
		const uint16_t *along = fb.along + (size_t)y * n;
		for (unsigned x = 0; x < n; x++) {
			if (!owner[x])
				continue;
			int p = owner[x] - 1, q = along[x] * STEPS >> 16;
			unsigned a = cover[x] * shown[p][q] >> 8, mix = light[p][q];
			const uint8_t *rgb = pieces[p].rgb;
			uint32_t value = fb.opaque;
			for (int c = 0; c < 3; c++) {
				unsigned v = (rgb[c] * (256 - mix) + 255 * mix) >> 8;
				value |= fb.channel[c][v * a / 255];
			}
			memcpy(row + (size_t)x * fb.bytes, &value, fb.bytes);
		}
	}
}

#ifndef BOOT_ANIMATION_PREVIEW

/* The text console on the framebuffer, on or off. */
static void console(int on)
{
	for (int i = 0; i < 8; i++) {
		char path[32], name[64];
		snprintf(path, sizeof path, "vtcon%d/name", i);
		int fd = openat(vtcon, path, O_RDONLY | O_CLOEXEC);
		if (fd < 0)
			continue;
		ssize_t got = read(fd, name, sizeof name - 1);
		close(fd);
		if (got <= 0)
			continue;
		name[got] = 0;
		if (!strstr(name, "frame buffer"))
			continue;
		snprintf(path, sizeof path, "vtcon%d/bind", i);
		fd = openat(vtcon, path, O_WRONLY | O_CLOEXEC);
		if (fd >= 0) {
			if (write(fd, on ? "1" : "0", 1) < 0 && on)
				perror("boot-animation: console");
			close(fd);
		}
	}
}

static void forget(void)
{
	if (fb.fd >= 0)
		close(fb.fd);
	fb.fd = -1;
	fb.taken = 0;
}

/* Rows of the framebuffer, from row y0 of the screen. */
static int put(const uint8_t *rows, unsigned y0, unsigned count)
{
	size_t length = (size_t)count * fb.fix.line_length;
	off_t at = (off_t)(y0 + fb.var.yoffset) * fb.fix.line_length;

	while (length) {
		ssize_t done = pwrite(fb.fd, rows, length, at);
		if (done < 0 && errno == EINTR)
			continue;
		if (done <= 0)
			return -1;
		rows += done, at += done, length -= done;
	}
	return 0;
}

/* /dev/fb0, when there is one. */
static int attach(void)
{
	int fd = openat(dev, "fb0", O_RDWR | O_CLOEXEC);

	if (fd < 0)
		return -1;
	fb.fd = fd;
	if (ioctl(fd, FBIOGET_VSCREENINFO, &fb.var) || ioctl(fd, FBIOGET_FSCREENINFO, &fb.fix) ||
	    (fb.var.bits_per_pixel != 16 && fb.var.bits_per_pixel != 24 &&
	     fb.var.bits_per_pixel != 32) || fb.var.xres < 16 || fb.var.yres < 16 ||
	    /* The rows are drawn from xoffset on, so they must fit it too. */
	    fb.fix.line_length < ((uint64_t)fb.var.xres + fb.var.xoffset) * (fb.var.bits_per_pixel / 8)) {
		forget();
		return -1;
	}
	/* The probe writes back the palette's first entry as it is. */
	fb.probe = (struct fb_cmap){ .start = 0, .len = 1, .red = &fb.probe_rgb[0],
				     .green = &fb.probe_rgb[1], .blue = &fb.probe_rgb[2] };
	if (ioctl(fd, FBIOGETCMAP, &fb.probe))
		memset(fb.probe_rgb, 0, sizeof fb.probe_rgb);
	return 0;
}

/* The screen, once no DRM master holds it: the console off it, lit, the
 * logo laid out and the rest black. */
static int take(void)
{
	console(0);
	consoled = 1;
	/* A framebuffer the display driver registers counts as blank until
	 * someone unblanks it; the console did that, and is gone. */
	ioctl(fb.fd, FBIOBLANK, FB_BLANK_UNBLANK);
	layout();

	uint8_t *black = grab((size_t)64 * fb.fix.line_length);
	int bad = 0;
	for (unsigned r = 0; r < 64; r++)
		for (unsigned x = 0; x < fb.var.xres; x++)
			memcpy(black + (size_t)r * fb.fix.line_length +
			       (size_t)(x + fb.var.xoffset) * fb.bytes, &fb.opaque, fb.bytes);
	for (unsigned y = 0; y < fb.var.yres && !bad; y += 64)
		bad = put(black, y, y + 64 <= fb.var.yres ? 64 : fb.var.yres - y);
	free(black);
	fb.taken = !bad;
	return bad;
}

/* 1 while a DRM master holds the display: a DRM framebuffer then refuses
 * its palette (EBUSY), and takes it without touching the hardware
 * otherwise. -1 once the framebuffer is gone. */
static int held(void)
{
	if (!ioctl(fb.fd, FBIOPUTCMAP, &fb.probe))
		return 0;
	return errno == EBUSY ? 1 : errno == ENODEV ? -1 : 0;
}

static int64_t now_ns(void)
{
	struct timespec ts;
	clock_gettime(CLOCK_MONOTONIC, &ts);
	return ts.tv_sec * 1000000000LL + ts.tv_nsec;
}

static void wait_until(int64_t at)
{
	struct timespec ts = { at / 1000000000LL, at % 1000000000LL };
	clock_nanosleep(CLOCK_MONOTONIC, TIMER_ABSTIME, &ts, NULL);
}

/* 1 while a DRM master holds the display, 0 while none does, -1 while
 * there is no framebuffer to ask. */
static int master(void)
{
	int h = fb.fd >= 0 || !attach() ? held() : -1;

	if (h < 0)
		forget();
	return h;
}

/* The console back, unless a DRM master holds the display or there is no
 * telling. */
static int leave(void)
{
	if (consoled && master() == 0)
		console(1);
	return 0;
}

/* /run/boot-animation, a FIFO anyone may write to to ask for the end,
 * locked while the logo shows. Open for reading and writing, it never
 * blocks and never sees end of file. */
#define REQUESTS "boot-animation"

static int showing(void)
{
	unlinkat(run, REQUESTS, 0);
	int fd = mkfifoat(run, REQUESTS, 0666) || fchmodat(run, REQUESTS, 0666, 0) ? -1 :
		openat(run, REQUESTS, O_RDWR | O_NONBLOCK | O_CLOEXEC);

	if (fd >= 0 && !flock(fd, LOCK_EX | LOCK_NB))
		return fd;
	perror("boot-animation: /run/" REQUESTS);
	if (fd >= 0)
		close(fd);
	unlinkat(run, REQUESTS, 0);
	return -1;
}

/* 1 once something asked for the end. */
static int asked(int requests)
{
	char request[64];

	return requests >= 0 && read(requests, request, sizeof request) > 0;
}

/* Off the screen: the FIFO goes, and whoever waits on the lock goes on. */
static void shown(int requests)
{
	if (requests >= 0) {
		unlinkat(run, REQUESTS, 0);
		close(requests);
	}
}

static void on_term(int sig)
{
	(void)sig;
	stop = 1;
}

int main(void)
{
	struct sigaction term = { .sa_handler = on_term };
	int64_t begun = now_ns(), first = -1, end_at = -1, held_since = -1, next = begun;
	int ending = 0, gave_up = 0, last = 0;

	sigaction(SIGTERM, &term, NULL);
	dev = open("/dev", O_RDONLY | O_DIRECTORY | O_CLOEXEC);
	run = open("/run", O_RDONLY | O_DIRECTORY | O_CLOEXEC);
	vtcon = open("/sys/class/vtconsole", O_RDONLY | O_DIRECTORY | O_CLOEXEC);
	if (dev < 0 || run < 0 || vtcon < 0)
		fail("no /dev, /run or /sys/class/vtconsole");
	parse();
	int requests = showing();

	/* The start, and the loop until the end is asked for or two minutes
	 * pass; then the end, to black. Nothing shown yet: nothing to end. */
	while (!last) {
		int64_t now = now_ns();
		if (stop) {
			shown(requests);
			return leave();
		}
		if (!ending)
			ending = asked(requests);
		if (!ending && now - begun > GIVE_UP_NS)
			ending = gave_up = 1;
		if (ending && end_at < 0)
			end_at = now;
		last = end_at >= 0 && (first < 0 || now - end_at >= (int64_t)(END_S * 1e9f));
		int h = master();
		if (h > 0) {
			/* Something that only looks at the card holds it a
			 * moment; Denial keeps it. */
			if (held_since < 0)
				held_since = now;
			if (now - held_since > 250000000) {
				shown(requests);
				return 0;
			}
		} else if (h == 0) {
			held_since = -1;
			if (first >= 0 || !last) {
				if ((!fb.taken && take()) ||
				    (render(first < 0 ? 0 : (now - first) / 1e9f,
					    end_at < 0 ? -1 : (now - end_at) / 1e9f),
				     put(fb.band, fb.y0, fb.size)))
					forget();
				else if (first < 0)
					first = now;
			}
		}
		if (fb.fd < 0)
			next = now + 50000000;
		else if ((next += FRAME_NS) < now)
			next = now + FRAME_NS;
		if (!last)
			wait_until(next);
	}

	/* Off the screen: Denial may take it now. */
	shown(requests);
	if (gave_up)
		return leave();
	for (int64_t until = now_ns() + WAIT_NS; !stop && now_ns() < until;) {
		if (master() > 0)
			return 0;
		wait_until(now_ns() + 50000000);
	}
	return leave();
}

#endif
