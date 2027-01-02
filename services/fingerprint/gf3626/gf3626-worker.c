/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* Shared UFW1/UFF1 resident worker core for Goodix GF3626 (Milan) capacitive
 * fingerprint sensors. Links against one TEE backend (gf3626-beanpod.c for
 * Microtrust Beanpod iSEE, gf3626-qsee.c for Qualcomm QSEECOM) so command
 * framing, resident socket handling, authorization, enrollment, and the
 * verification loop live in one place. */
#ifndef _GNU_SOURCE
#define _GNU_SOURCE
#endif
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <poll.h>
#include <signal.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/prctl.h>
#include <sys/resource.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <time.h>
#include <unistd.h>

#define GOODIX_NATIVE_GROUP 941003u

static volatile sig_atomic_t worker_stopping;

#include "../goodix/goodix-authorization.h"
#include "gf3626-tee.h"

#define GF_RUNTIME		"/run/phonewave-fingerprint"
#define GF_SOCKET		GF_RUNTIME "/worker.sock"
#define GF_VERIFY_RELEASE_MS	2000
#define GF_VERIFY_CAPTURE_MS	5000
#define GF_VERIFY_LIFT_MS	2500

struct gf_worker {
	const struct gf3626_tee_ops *ops;
	struct gf3626_tee *tee;
	int ctrl_fd;
	bool resident;
	FILE *records;
};

static int64_t monotonic_ms(void)
{
	struct timespec ts;
	if (clock_gettime(CLOCK_MONOTONIC, &ts) < 0)
		return 0;
	return (int64_t)ts.tv_sec * 1000 + ts.tv_nsec / 1000000;
}

static void resident_notify(const char *msg)
{
	const char *path = getenv("NOTIFY_SOCKET");
	struct sockaddr_un addr = { .sun_family = AF_UNIX };

	if (!path || !*path || strlen(path) >= sizeof(addr.sun_path))
		return;
	size_t len = strlen(path);
	memcpy(addr.sun_path, path, len + 1);
	if (path[0] == '@')
		addr.sun_path[0] = '\0';
	int fd = socket(AF_UNIX, SOCK_DGRAM | SOCK_CLOEXEC, 0);
	if (fd >= 0) {
		sendto(fd, msg, strlen(msg), MSG_NOSIGNAL,
		       (const struct sockaddr *)&addr,
		       (socklen_t)(offsetof(struct sockaddr_un, sun_path) + len +
				   (path[0] != '@')));
		close(fd);
	}
}

static void on_signal(int sig)
{
	(void)sig;
	worker_stopping = 1;
}

static void on_wake(int sig)
{
	(void)sig;
}

static int emit_line(struct gf_worker *w, const char *line)
{
	return fprintf(w->records, "%s\n", line) < 0 || fflush(w->records) ?
	       -EPIPE : 0;
}

static int read_control_line(struct gf_worker *w, char *line, size_t cap,
			     int timeout_ms)
{
	size_t used = 0;
	int64_t deadline = timeout_ms >= 0 ? monotonic_ms() + timeout_ms : INT64_MAX;

	while (used + 1 < cap) {
		if (worker_stopping)
			return -ECANCELED;
		if (w->resident)
			resident_notify("WATCHDOG=1");
		int wait = 500;
		if (timeout_ms >= 0) {
			int64_t rem = deadline - monotonic_ms();
			if (rem <= 0)
				return -ETIMEDOUT;
			if (rem < wait)
				wait = (int)rem;
		}
		struct pollfd p = { .fd = w->ctrl_fd, .events = POLLIN };
		int r = poll(&p, 1, wait);
		if (r < 0 && errno == EINTR)
			continue;
		if (r < 0)
			return -errno;
		if (!r)
			continue;
		if (p.revents & (POLLERR | POLLNVAL))
			return -EIO;
		char c;
		ssize_t n = read(w->ctrl_fd, &c, 1);
		if (n < 0 && errno == EINTR)
			continue;
		if (n <= 0)
			return -ECANCELED;
		if (c == '\n') {
			line[used] = '\0';
			return 0;
		}
		if ((unsigned char)c < ' ' || (unsigned char)c > '~')
			return -EPROTO;
		line[used++] = c;
	}
	return -EOVERFLOW;
}

static int gf_suspend_cycle(struct gf_worker *w, bool cancel_sensor)
{
	char cmd[64];

	if (cancel_sensor) {
		(void)w->ops->cancel(w->tee);
		w->ops->drain_irq(w->tee);
	}
	int rc = emit_line(w, "UFW1 suspended");
	if (rc)
		return rc;
	while (!worker_stopping) {
		rc = read_control_line(w, cmd, sizeof(cmd), -1);
		if (rc < 0)
			return -ECANCELED;
		if (!strcmp(cmd, "resume"))
			return emit_line(w, "UFW1 resumed");
	}
	return -ECANCELED;
}

/* Wait for an IRQ on fp_fd while watching ctrl_fd for cancel or suspend.
 * Returns 0 on IRQ ready, 2 after suspend/resume with sensor kept armed,
 * or < 0 on cancel/timeout/error. */
static int gf_wait_irq(struct gf_worker *w, bool allow_suspend, int timeout_ms)
{
	int64_t deadline = timeout_ms >= 0 ? monotonic_ms() + timeout_ms : INT64_MAX;
	int fp_fd = w->ops->fp_fd(w->tee);

	if (fp_fd < 0)
		return fp_fd;
	if (w->ops->irq_level(w->tee) > 0) {
		w->ops->drain_irq(w->tee);
		return 0;
	}

	while (!worker_stopping) {
		if (w->resident)
			resident_notify("WATCHDOG=1");
		int wait = 500;
		if (timeout_ms >= 0) {
			int64_t rem = deadline - monotonic_ms();
			if (rem <= 0)
				return -ETIMEDOUT;
			if (rem < wait)
				wait = (int)rem;
		}
		struct pollfd p[2] = {
			{ .fd = w->ctrl_fd, .events = POLLIN },
			{ .fd = fp_fd, .events = POLLIN },
		};
		int r = poll(p, 2, wait);
		if (r < 0 && errno == EINTR)
			continue;
		if (r < 0)
			return -errno;
		if (!r)
			continue;

		if (p[0].revents & (POLLIN | POLLHUP | POLLERR | POLLNVAL)) {
			char cmd[64];
			int cr = read_control_line(w, cmd, sizeof(cmd), 100);
			if (cr < 0)
				return -ECANCELED;
			if (allow_suspend && !strcmp(cmd, "suspend")) {
				int sr = gf_suspend_cycle(w, !w->ops->keep_armed_in_suspend);
				if (sr < 0)
					return sr;
				return w->ops->keep_armed_in_suspend ? 2 : 1;
			}
			return -ECANCELED;
		}

		if (p[1].revents & (POLLERR | POLLNVAL))
			return -EIO;
		if (p[1].revents & POLLIN) {
			w->ops->drain_irq(w->tee);
			return 0;
		}
	}
	return -ECANCELED;
}

static int gf_wait_finger_up(struct gf_worker *w, int timeout_ms)
{
	int64_t deadline = timeout_ms >= 0 ? monotonic_ms() + timeout_ms : INT64_MAX;

	if (!w->ops->poll_finger_up)
		return 0;

	while (!worker_stopping) {
		int rem = -1;
		if (timeout_ms >= 0) {
			int64_t left = deadline - monotonic_ms();
			if (left <= 0)
				return -ETIMEDOUT;
			rem = (int)left;
		}
		int wr = gf_wait_irq(w, false, rem);
		if (wr < 0)
			return wr;
		bool lifted = false;
		int rc = w->ops->poll_finger_up(w->tee, &lifted);
		if (rc < 0)
			return rc;
		if (lifted)
			return 0;
	}
	return -ECANCELED;
}

static int gf_wait_release(struct gf_worker *w, int timeout_ms, bool *timed_out)
{
	int fp_fd = w->ops->fp_fd(w->tee);
	if (fp_fd < 0)
		return fp_fd;
	*timed_out = false;
	int64_t deadline = monotonic_ms() + timeout_ms;

	while (!worker_stopping) {
		if (w->ops->irq_level(w->tee) <= 0) {
			w->ops->drain_irq(w->tee);
			if (w->ops->verify_mark_release)
				w->ops->verify_mark_release(w->tee, false);
			return 0;
		}
		int64_t now = monotonic_ms();
		if (now >= deadline) {
			*timed_out = true;
			return 0;
		}
		if (w->resident)
			resident_notify("WATCHDOG=1");
		int64_t rem = deadline - now;
		int wait = rem > 50 ? 50 : (int)rem;
		struct pollfd p[2] = {
			{ .fd = w->ctrl_fd, .events = POLLIN },
			{ .fd = fp_fd, .events = POLLIN },
		};
		int r = poll(p, 2, wait);
		if (r < 0 && errno == EINTR)
			continue;
		if (r < 0)
			return -errno;
		if (p[0].revents) {
			char cmd[64];
			int cr = read_control_line(w, cmd, sizeof(cmd), 100);
			if (cr)
				return cr;
			if (!strcmp(cmd, "suspend")) {
				int sr = gf_suspend_cycle(w, true);
				if (sr)
					return sr;
				continue;
			}
			return -EPROTO;
		}
		if (p[1].revents & (POLLERR | POLLNVAL))
			return -EIO;
		if (p[1].revents & POLLIN)
			w->ops->drain_irq(w->tee);
	}
	return -ECANCELED;
}

static int gf_authorize(struct gf_worker *w, uint8_t hat_out[GF_HAT_SIZE])
{
	uint64_t challenge = 0;
	int rc = w->ops->pre_enroll(w->tee, &challenge);
	if (rc)
		return rc;
	if (!challenge)
		return -EPROTO;

	if (authorization_available()) {
		rc = worker_authorize(NULL, challenge, hat_out);
	} else {
		if (fprintf(w->records, "UFW1 challenge %llu\n",
			    (unsigned long long)challenge) < 0 ||
		    fflush(w->records))
			return -EPIPE;
		char line[16];
		rc = read_control_line(w, line, sizeof(line), 30000);
		if (!rc && strcmp(line, "hat"))
			rc = -ENOKEY;
		size_t used = 0;
		int64_t deadline = monotonic_ms() + 30000;
		while (!rc && used < GF_HAT_SIZE) {
			if (worker_stopping) {
				rc = -ECANCELED;
				break;
			}
			if (w->resident)
				resident_notify("WATCHDOG=1");
			int64_t rem = deadline - monotonic_ms();
			if (rem <= 0) {
				rc = -ETIMEDOUT;
				break;
			}
			struct pollfd p = { .fd = w->ctrl_fd, .events = POLLIN };
			int r = poll(&p, 1, rem > 500 ? 500 : (int)rem);
			if (r < 0 && errno == EINTR)
				continue;
			if (r < 0) {
				rc = -errno;
				break;
			}
			if (!r)
				continue;
			ssize_t n = read(w->ctrl_fd, hat_out + used,
					 GF_HAT_SIZE - used);
			if (n < 0 && errno == EINTR)
				continue;
			if (n <= 0)
				rc = -ENOKEY;
			else
				used += (size_t)n;
		}
	}
	if (rc)
		explicit_bzero(hat_out, GF_HAT_SIZE);
	return rc;
}

static int do_enroll(struct gf_worker *w)
{
	int rc = w->ops->ensure_init(w->tee);
	if (rc)
		return rc;
	int fp_fd = w->ops->fp_fd(w->tee);
	if (fp_fd < 0)
		return fp_fd;

	uint8_t hat[GF_HAT_SIZE] = { 0 };
	rc = gf_authorize(w, hat);
	if (rc)
		return rc;

	rc = w->ops->enroll_start(w->tee, hat);
	explicit_bzero(hat, sizeof(hat));
	if (rc) {
		w->ops->enroll_finish(w->tee, false);
		return rc;
	}

	rc = emit_line(w, "UFW1 prepared");
	if (rc)
		goto abort_enroll;

	uint32_t total = 0;
	uint32_t last_rem = 1;
	uint32_t fid = 0;
	uint32_t gid = 0;

	for (int iter = 0; iter < 120 && !worker_stopping; iter++) {
		char cmd[64];
		rc = read_control_line(w, cmd, sizeof(cmd), 120000);
		if (rc)
			goto abort_enroll;
		if (strcmp(cmd, "capture")) {
			rc = -EPROTO;
			goto abort_enroll;
		}

		if (w->ops->enroll_round_begin) {
			rc = w->ops->enroll_round_begin(w->tee);
			if (rc)
				goto abort_enroll;
		}

		bool finger_up = false;
		bool got_sample = false;
		struct gf3626_irq_event ev = { 0 };
		int64_t round_deadline = monotonic_ms() + 120000;

		while (!got_sample && !worker_stopping) {
			if (w->ops->active_polling) {
				if (w->resident)
					resident_notify("WATCHDOG=1");
				bool latched = w->ops->enroll_latched &&
					       w->ops->enroll_latched(w->tee);
				struct pollfd p[2] = {
					{ .fd = w->ctrl_fd, .events = POLLIN },
					{ .fd = fp_fd, .events = POLLIN },
				};
				int r = poll(p, 2, latched ? 120 : 500);
				if (r < 0 && errno == EINTR)
					continue;
				if (r < 0) {
					rc = -errno;
					goto abort_enroll;
				}
				if (p[0].revents) {
					rc = -ECANCELED;
					goto abort_enroll;
				}
				if (p[1].revents & (POLLERR | POLLNVAL)) {
					rc = -EIO;
					goto abort_enroll;
				}
				bool got_irq = (p[1].revents & POLLIN) != 0;
				if (got_irq)
					w->ops->drain_irq(w->tee);
				if (!latched && !got_irq &&
				    w->ops->irq_level(w->tee) <= 0)
					continue;
			} else {
				int64_t rem_ms = round_deadline - monotonic_ms();
				if (rem_ms <= 0) {
					rc = -ETIMEDOUT;
					goto abort_enroll;
				}
				rc = gf_wait_irq(w, false, (int)rem_ms);
				if (rc < 0)
					goto abort_enroll;
			}

			memset(&ev, 0, sizeof(ev));
			rc = w->ops->enroll_poll(w->tee, &ev);
			if (rc < 0)
				goto abort_enroll;
			if (ev.finger_up)
				finger_up = true;
			if (ev.enroll_sample)
				got_sample = true;
		}
		if (!got_sample) {
			rc = -ECANCELED;
			goto abort_enroll;
		}

		rc = emit_line(w, "UFW1 captured");
		if (rc)
			goto abort_enroll;

		uint32_t sample_code = ev.enroll_code;
		uint32_t rem = ev.enroll_remaining;
		if (ev.enroll_total > 0) {
			total = ev.enroll_total;
			last_rem = rem;
		} else if (sample_code == 0) {
			if (total == 0)
				total = rem + 1u;
			if (total > 100u)
				total = 100u;
			last_rem = rem;
		} else {
			if (total == 0) {
				total = 15u;
				last_rem = 15u;
			}
			rem = last_rem;
		}

		if (ev.fid) {
			fid = ev.fid;
			gid = ev.gid;
		}

		if (fprintf(w->records, "UFW1 sample %u %u %u %u\n",
			    sample_code, rem,
			    ev.enroll_completed ? fid : 0u, total) < 0 ||
		    fflush(w->records)) {
			rc = -EPIPE;
			goto abort_enroll;
		}

		rc = read_control_line(w, cmd, sizeof(cmd), 10000);
		if (rc)
			goto abort_enroll;
		if (strcmp(cmd, "finish")) {
			rc = -EPROTO;
			goto abort_enroll;
		}

		if (ev.enroll_completed || (sample_code == 0 && rem == 0)) {
			if (!fid) {
				rc = -EIO;
				goto abort_enroll;
			}
			rc = w->ops->save_template(w->tee, gid, fid, true);
			if (rc)
				goto abort_enroll;
			w->ops->enroll_finish(w->tee, true);
			if (!w->resident && w->ops->power_off)
				w->ops->power_off(w->tee);
			rc = emit_line(w, "UFW1 cleaned");
			if (rc)
				return rc;
			if (fprintf(w->records, "UFF1 result 0 %u\n", fid) < 0 ||
			    fflush(w->records))
				return -EPIPE;
			return 0;
		}

		if (!finger_up && w->ops->poll_finger_up) {
			rc = gf_wait_finger_up(w, -1);
			if (rc)
				goto abort_enroll;
		}
		rc = emit_line(w, "UFW1 idle");
		if (rc)
			goto abort_enroll;
	}
	rc = -ECANCELED;

abort_enroll:
	w->ops->enroll_finish(w->tee, false);
	return rc;
}

static int verify_handshake_down(struct gf_worker *w, bool *helper_capturing)
{
	char cmd[64];
	int rc = emit_line(w, "UFW1 down");
	if (rc)
		return rc;
	while (!*helper_capturing) {
		rc = read_control_line(w, cmd, sizeof(cmd), 15000);
		if (rc)
			return rc;
		if (!strcmp(cmd, "suspend")) {
			rc = emit_line(w, "UFW1 suspend-busy");
			if (rc)
				return rc;
			continue;
		}
		if (strcmp(cmd, "capture"))
			return -EPROTO;
		*helper_capturing = true;
	}
	return 0;
}

/* Shared verification loop for all GF3626 TEE backends.
 * Unknown / sensor errors (GF_VERIFY_ERROR) fail the operation without
 * emitting a wrong-finger sample, so Denial does not count them toward
 * the five-attempt PIN lockout. */
static int do_verify(struct gf_worker *w)
{
	int rc = w->ops->ensure_init(w->tee);
	if (rc)
		return rc;
	int fp_fd = w->ops->fp_fd(w->tee);
	if (fp_fd < 0)
		return fp_fd;

	if (w->ops->verify_need_release && w->ops->verify_need_release(w->tee)) {
		bool timed_out = false;
		rc = gf_wait_release(w, GF_VERIFY_RELEASE_MS, &timed_out);
		if (rc)
			return rc;
		if (timed_out)
			fprintf(stderr,
				"%s: finger still held before verify after %d ms\n",
				w->ops->worker_name, GF_VERIFY_RELEASE_MS);
	}

	rc = w->ops->verify_begin(w->tee);
	if (rc)
		return rc;
	rc = emit_line(w, "UFW1 standby");
	if (rc)
		goto abort_verify;

	enum gf_verify_outcome outcome = GF_VERIFY_PENDING;
	uint32_t matched_fid = 0;
	uint32_t matched_gid = 0;
	uint32_t last_status = 0;
	bool save_update = false;
	bool finger_up = false;
	bool touch_down = false;
	bool helper_capturing = false;
	bool captured = false;
	bool timeout_exit = false;
	int64_t burst_until = 0;
	int64_t tail_deadline = 0;
	int64_t next_poll = 0;
	int64_t capture_deadline = INT64_MAX;
	char cmd[64];

	while (!worker_stopping && !rc && outcome == GF_VERIFY_PENDING) {
		if (w->ops->active_polling) {
			int64_t now = monotonic_ms();
			if (!touch_down && tail_deadline && now >= tail_deadline) {
				outcome = GF_VERIFY_RETRY;
				timeout_exit = true;
				break;
			}
			if (w->resident)
				resident_notify("WATCHDOG=1");

			bool active_hint = touch_down || helper_capturing ||
					   tail_deadline || burst_until > now;
			int wait_ms = 1000;
			if (active_hint) {
				if (next_poll <= now) {
					wait_ms = 0;
				} else {
					int64_t rem = next_poll - now;
					wait_ms = rem > 1000 ? 1000 : (int)rem;
				}
			}
			struct pollfd p[2] = {
				{ .fd = w->ctrl_fd, .events = POLLIN },
				{ .fd = fp_fd, .events = POLLIN },
			};
			int r = poll(p, 2, wait_ms);
			if (r < 0 && errno == EINTR)
				continue;
			if (r < 0) {
				rc = -errno;
				break;
			}
			if (p[0].revents) {
				int cr = read_control_line(w, cmd, sizeof(cmd), 100);
				if (cr < 0) {
					rc = -ECANCELED;
					break;
				}
				if (!strcmp(cmd, "suspend")) {
					if (touch_down || helper_capturing) {
						rc = emit_line(w, "UFW1 suspend-busy");
						continue;
					}
					rc = gf_suspend_cycle(w, !w->ops->keep_armed_in_suspend);
					if (rc)
						break;
					tail_deadline = 0;
					burst_until = 0;
					next_poll = 0;
					if (!w->ops->keep_armed_in_suspend) {
						rc = w->ops->verify_begin(w->tee);
						if (rc)
							break;
					}
					continue;
				}
				rc = -ECANCELED;
				break;
			}
			if (p[1].revents & (POLLERR | POLLNVAL)) {
				rc = -EIO;
				break;
			}
			bool irq_event = false;
			if (p[1].revents & POLLIN) {
				w->ops->drain_irq(w->tee);
				irq_event = true;
			}
			now = monotonic_ms();
			if (irq_event) {
				burst_until = now + w->ops->burst_tail_ms;
				if (!active_hint)
					next_poll = now;
			}
			int level = w->ops->irq_level(w->tee);
			if (level > 0) {
				burst_until = now + w->ops->burst_tail_ms;
				if (!active_hint)
					next_poll = now;
			}
			bool active = touch_down || helper_capturing ||
				      tail_deadline || burst_until > now ||
				      level > 0;
			if (!active) {
				next_poll = 0;
				continue;
			}
			if (next_poll > now)
				continue;
			next_poll = now + w->ops->active_poll_ms;
		} else {
			int timeout = -1;
			if (helper_capturing) {
				int64_t rem = capture_deadline - monotonic_ms();
				if (rem <= 0) {
					outcome = GF_VERIFY_RETRY;
					timeout_exit = true;
					break;
				}
				timeout = (int)rem;
			}
			int wr = gf_wait_irq(w, !helper_capturing, timeout);
			if (wr < 0) {
				if (helper_capturing && wr == -ETIMEDOUT) {
					outcome = GF_VERIFY_RETRY;
					timeout_exit = true;
					break;
				}
				rc = wr;
				break;
			}
			if (wr == 1) {
				rc = w->ops->verify_begin(w->tee);
				if (rc)
					break;
				continue;
			}
			if (wr == 2)
				continue;
		}

		struct gf3626_irq_event ev = { 0 };
		rc = w->ops->verify_poll(w->tee, touch_down, helper_capturing, &ev);
		if (rc < 0)
			break;
		last_status = ev.status;

		if (w->ops->active_polling) {
			int64_t now = monotonic_ms();
			if (ev.finger_down || ev.finger_up)
				burst_until = now + w->ops->burst_tail_ms;
			if (ev.finger_down)
				tail_deadline = 0;
		}

		if (ev.verify_outcome == GF_VERIFY_ERROR) {
			outcome = GF_VERIFY_ERROR;
			break;
		}

		if (((ev.finger_down) && !touch_down) ||
		    (ev.verify_outcome != GF_VERIFY_PENDING && !helper_capturing)) {
			touch_down = true;
			tail_deadline = 0;
			if (!helper_capturing) {
				rc = verify_handshake_down(w, &helper_capturing);
				if (rc)
					break;
				capture_deadline = monotonic_ms() + GF_VERIFY_CAPTURE_MS;
			}
			if (w->ops->active_polling && !captured) {
				rc = emit_line(w, "UFW1 captured");
				if (rc)
					break;
				captured = true;
			}
		}

		if (ev.finger_up) {
			finger_up = true;
			touch_down = false;
			if (w->ops->active_polling) {
				if (w->ops->verify_mark_release &&
				    w->ops->irq_level(w->tee) <= 0)
					w->ops->verify_mark_release(w->tee, false);
				if (helper_capturing && !tail_deadline)
					tail_deadline = monotonic_ms() +
							w->ops->finger_up_tail_ms;
			}
		}

		if (ev.verify_outcome != GF_VERIFY_PENDING) {
			outcome = ev.verify_outcome;
			matched_fid = ev.fid;
			matched_gid = ev.gid;
			save_update = ev.save_update;
			break;
		}

		if (ev.reset_needed && !helper_capturing) {
			rc = w->ops->verify_begin(w->tee);
			if (rc)
				break;
		}
	}

	if (!rc && worker_stopping)
		rc = -ECANCELED;
	if (!rc && w->ops->verify_on_exit)
		w->ops->verify_on_exit(w->tee, outcome, touch_down, timeout_exit);

	if (!rc && outcome == GF_VERIFY_ERROR) {
		fprintf(stderr, "%s: verify sensor error (status=%u)\n",
			w->ops->worker_name, last_status);
		rc = -EIO;
	}
	if (!rc && !helper_capturing)
		rc = -ECANCELED;
	if (rc)
		goto abort_verify;

	uint32_t code = 1u;
	uint32_t fid = 0u;
	switch (outcome) {
	case GF_VERIFY_MATCH:
		code = 0u;
		fid = matched_fid;
		if (save_update && w->ops->save_template)
			(void)w->ops->save_template(w->tee, matched_gid, fid, false);
		break;
	case GF_VERIFY_NO_MATCH:
		code = 1u;
		break;
	case GF_VERIFY_RETRY:
		code = 3u;
		break;
	default:
		rc = -EIO;
		goto abort_verify;
	}

	if (!captured) {
		rc = emit_line(w, "UFW1 captured");
		if (rc)
			goto abort_verify;
	}
	if (fprintf(w->records, "UFW1 sample %u 0 %u 0\n", code, fid) < 0 ||
	    fflush(w->records)) {
		rc = -EPIPE;
		goto abort_verify;
	}

	rc = read_control_line(w, cmd, sizeof(cmd), 10000);
	if (rc)
		goto abort_verify;
	if (strcmp(cmd, "finish")) {
		rc = -EPROTO;
		goto abort_verify;
	}

	if (w->ops->wait_finger_up_after_verify && code != 0u &&
	    !finger_up && !worker_stopping)
		(void)gf_wait_finger_up(w, GF_VERIFY_LIFT_MS);

	(void)w->ops->cancel(w->tee);
	if (!w->resident && w->ops->power_off)
		w->ops->power_off(w->tee);

	rc = emit_line(w, "UFW1 cleaned");
	if (rc)
		return rc;
	if (fprintf(w->records, "UFF1 result %u %u\n", code, fid) < 0 ||
	    fflush(w->records))
		return -EPIPE;
	return 0;

abort_verify:
	if (!w->ops->is_broken(w->tee))
		(void)w->ops->cancel(w->tee);
	if (!w->resident && w->ops->power_off)
		w->ops->power_off(w->tee);
	return rc;
}

static int gf_operate(struct gf_worker *w, const char *op, uint32_t id)
{
	int rc = 0;

	if (!strcmp(op, "probe") || !strcmp(op, "open")) {
		rc = w->ops->ensure_init(w->tee);
		if (!w->resident && w->ops->power_off)
			w->ops->power_off(w->tee);
		if (!rc)
			rc = emit_line(w, "UFF1 result 0 0");
	} else if (!strcmp(op, "list")) {
		rc = w->ops->ensure_init(w->tee);
		if (!rc) {
			uint32_t fids[GF_MAX_TEMPLATES] = { 0 };
			uint32_t cnt = 0;
			rc = w->ops->enumerate(w->tee, fids, &cnt);
			for (uint32_t i = 0; !rc && i < cnt; i++) {
				if (fprintf(w->records, "UFF1 item %u\n",
					    fids[i]) < 0)
					rc = -EPIPE;
			}
		}
		if (!w->resident && w->ops->power_off)
			w->ops->power_off(w->tee);
		if (!rc)
			rc = emit_line(w, "UFF1 result 0 0");
	} else if (!strcmp(op, "delete")) {
		if (!id)
			return -EINVAL;
		rc = w->ops->ensure_init(w->tee);
		if (!rc)
			rc = w->ops->remove(w->tee, id);
		if (!w->resident && w->ops->power_off)
			w->ops->power_off(w->tee);
		if (!rc)
			rc = emit_line(w, "UFF1 result 0 0");
	} else if (!strcmp(op, "enroll")) {
		rc = do_enroll(w);
	} else if (!strcmp(op, "verify")) {
		rc = do_verify(w);
	} else {
		fprintf(stderr, "%s: unknown operation '%s'\n",
			w->ops->worker_name, op);
		rc = -EINVAL;
	}
	return rc;
}

static bool runtime_private(void)
{
	struct stat d;
	return !lstat(GF_RUNTIME, &d) && S_ISDIR(d.st_mode) &&
	       !d.st_uid && !(d.st_mode & 077);
}

static int resident_write(int fd, const void *data, size_t size)
{
	const uint8_t *p = data;
	while (size) {
		ssize_t n = send(fd, p, size, MSG_NOSIGNAL);
		if (n < 0 && errno == EINTR)
			continue;
		if (n <= 0)
			return -EPIPE;
		p += (size_t)n;
		size -= (size_t)n;
	}
	return 0;
}

static int parse_template_id(const char *s, uint32_t *id_out)
{
	if (!s || s[0] < '0' || s[0] > '9')
		return -EINVAL;
	errno = 0;
	char *end = NULL;
	unsigned long v = strtoul(s, &end, 10);
	if (errno || !end || *end || !v || v > UINT32_MAX)
		return -EINVAL;
	*id_out = (uint32_t)v;
	return 0;
}

static int resident_parse_request(const char *line, char op_out[16],
				  uint32_t *id_out)
{
	*id_out = 0;
	if (strncmp(line, "UFFC1 ", 6))
		return -EPROTO;
	const char *p = line + 6;
	const char *sp = strchr(p, ' ');
	size_t olen = sp ? (size_t)(sp - p) : strlen(p);
	if (!olen || olen >= 16)
		return -EPROTO;
	memcpy(op_out, p, olen);
	op_out[olen] = '\0';
	if (sp) {
		if (strcmp(op_out, "delete") || parse_template_id(sp + 1, id_out))
			return -EPROTO;
	}
	return 0;
}

static int resident_serve(const struct gf3626_tee_ops *ops,
			  const char *firmware)
{
	if (!runtime_private()) {
		fprintf(stderr, "%s: %s is missing or not root-only\n",
			ops->worker_name, GF_RUNTIME);
		return 1;
	}

	int64_t t0 = monotonic_ms();
	struct gf_worker w = {
		.ops = ops,
		.ctrl_fd = -1,
		.resident = true,
	};

	if (ops->open(&w.tee, firmware, true) < 0)
		return 1;
	if (ops->ensure_init(w.tee) < 0) {
		fprintf(stderr, "%s: resident init failed\n", ops->worker_name);
		ops->close(w.tee);
		return 1;
	}

	int listener = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0);
	if (listener < 0) {
		ops->close(w.tee);
		return 1;
	}

	struct sockaddr_un addr = { .sun_family = AF_UNIX };
	memcpy(addr.sun_path, GF_SOCKET, sizeof(GF_SOCKET));
	struct stat owned;
	bool bound = false;
	int ret = 1;

	unlink(GF_SOCKET);
	if (bind(listener, (struct sockaddr *)&addr, sizeof(addr)) ||
	    lstat(GF_SOCKET, &owned))
		goto done;
	bound = true;
	if (chmod(GF_SOCKET, 0600) || listen(listener, 4))
		goto done;

	fprintf(stderr, "%s: resident session ready after %lld ms\n",
		ops->worker_name, (long long)(monotonic_ms() - t0));
	char notify[160];
	snprintf(notify, sizeof(notify), "READY=1\nSTATUS=%s",
		 ops->ready_status);
	resident_notify(notify);

	while (!worker_stopping) {
		resident_notify("WATCHDOG=1");
		struct pollfd p = { .fd = listener, .events = POLLIN };
		int ready = poll(&p, 1, 1000);
		if (ready < 0 && errno == EINTR)
			continue;
		if (ready < 0 || (p.revents & (POLLERR | POLLHUP | POLLNVAL)))
			goto done;
		if (!ready)
			continue;

		int client = accept4(listener, NULL, NULL, SOCK_CLOEXEC);
		if (client < 0) {
			if (errno == EINTR)
				continue;
			goto done;
		}
		struct ucred peer;
		socklen_t psz = sizeof(peer);
		if (getsockopt(client, SOL_SOCKET, SO_PEERCRED, &peer, &psz) ||
		    psz != sizeof(peer) || peer.uid) {
			close(client);
			continue;
		}

		w.ctrl_fd = client;
		char line[80];
		char op[16];
		uint32_t id = 0;
		if (read_control_line(&w, line, sizeof(line), 2000) ||
		    resident_parse_request(line, op, &id)) {
			close(client);
			w.ctrl_fd = -1;
			continue;
		}
		int dup_fd = dup(client);
		if (dup_fd < 0) {
			close(client);
			w.ctrl_fd = -1;
			continue;
		}
		FILE *records = fdopen(dup_fd, "w");
		if (!records) {
			close(dup_fd);
			close(client);
			w.ctrl_fd = -1;
			continue;
		}
		w.records = records;
		(void)gf_operate(&w, op, id);
		fclose(records);
		w.records = NULL;
		close(client);
		w.ctrl_fd = -1;

		if (ops->is_broken(w.tee) && !worker_stopping) {
			fprintf(stderr, "%s: TEE session broken, reopening\n",
				ops->worker_name);
			ops->close(w.tee);
			w.tee = NULL;
			if (ops->open(&w.tee, firmware, true) < 0 ||
			    ops->ensure_init(w.tee) < 0) {
				fprintf(stderr, "%s: reopen failed, exiting\n",
					ops->worker_name);
				goto done;
			}
		}
	}
	ret = 0;

done:
	close(listener);
	if (bound) {
		struct stat cur;
		if (!lstat(GF_SOCKET, &cur) && cur.st_dev == owned.st_dev &&
		    cur.st_ino == owned.st_ino)
			unlink(GF_SOCKET);
	}
	if (w.tee)
		ops->close(w.tee);
	return ret;
}

static int resident_connect(void)
{
	struct stat node, self, server;
	if (!runtime_private() || lstat(GF_SOCKET, &node) ||
	    !S_ISSOCK(node.st_mode) || node.st_uid || (node.st_mode & 077))
		return -1;
	int fd = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0);
	if (fd < 0)
		return -1;
	struct sockaddr_un addr = { .sun_family = AF_UNIX };
	memcpy(addr.sun_path, GF_SOCKET, sizeof(GF_SOCKET));
	struct ucred peer;
	socklen_t psz = sizeof(peer);
	char exe[80];
	if (connect(fd, (struct sockaddr *)&addr, sizeof(addr)) ||
	    getsockopt(fd, SOL_SOCKET, SO_PEERCRED, &peer, &psz) ||
	    psz != sizeof(peer) || peer.uid || peer.pid <= 1)
		goto fail;
	snprintf(exe, sizeof(exe), "/proc/%d/exe", peer.pid);
	if (stat("/proc/self/exe", &self) || stat(exe, &server) ||
	    self.st_dev != server.st_dev || self.st_ino != server.st_ino)
		goto fail;
	return fd;
fail:
	close(fd);
	return -1;
}

static int resident_client(int fd, const char *op, const char *id_str,
			   FILE *records)
{
	char req[80];
	int ret = 1;
	int n = snprintf(req, sizeof(req), "UFFC1 %s%s%s\n", op,
			 id_str ? " " : "", id_str ? id_str : "");
	if (n <= 0 || n >= (int)sizeof(req) || resident_write(fd, req, (size_t)n))
		goto done;

	char received[16385] = { 0 };
	size_t total = 0;
	bool cancelled = false;
	bool interactive = !strcmp(op, "verify") || !strcmp(op, "enroll");
	int64_t deadline = INT64_MAX;

	for (;;) {
		if (worker_stopping && !cancelled) {
			shutdown(fd, SHUT_WR);
			cancelled = true;
			deadline = monotonic_ms() + 15000;
		}
		if (monotonic_ms() >= deadline)
			break;
		struct pollfd p[2] = {
			{ .fd = fd, .events = POLLIN },
			{ .fd = cancelled || !interactive ? -1 : STDIN_FILENO,
			  .events = POLLIN },
		};
		int ready = poll(p, 2, 100);
		if (ready < 0 && errno == EINTR)
			continue;
		if (ready < 0 || (p[0].revents & (POLLERR | POLLNVAL)))
			break;
		if (p[0].revents & (POLLIN | POLLHUP)) {
			char buf[1024];
			ssize_t cnt = read(fd, buf, sizeof(buf));
			if (cnt == 0) {
				if (!cancelled && (!strncmp(received, "UFF1 result ", 12) ||
						   strstr(received, "\nUFF1 result ")))
					ret = 0;
				break;
			}
			if (cnt < 0) {
				if (errno == EINTR)
					continue;
				break;
			}
			if ((size_t)cnt > sizeof(received) - 1 - total)
				break;
			memcpy(received + total, buf, (size_t)cnt);
			total += (size_t)cnt;
			if (fwrite(buf, 1, (size_t)cnt, records) != (size_t)cnt ||
			    fflush(records))
				break;
		}
		if (p[1].revents & (POLLIN | POLLHUP)) {
			uint8_t buf[256];
			ssize_t cnt = read(STDIN_FILENO, buf, sizeof(buf));
			if (cnt < 0 && errno == EINTR)
				continue;
			if (cnt <= 0) {
				shutdown(fd, SHUT_WR);
				cancelled = true;
				deadline = monotonic_ms() + 15000;
			} else {
				int failed = resident_write(fd, buf, (size_t)cnt);
				explicit_bzero(buf, sizeof(buf));
				if (failed)
					break;
			}
		}
	}
done:
	shutdown(fd, SHUT_RDWR);
	close(fd);
	return ret;
}

#ifndef GF3626_TEST_WORKER
int main(int argc, char **argv)
{
	const struct gf3626_tee_ops *ops = &gf3626_tee_backend;
	int min_argc = ops->require_firmware_arg ? 3 : 2;

	if (argc < min_argc) {
		fprintf(stderr,
			"usage: %s <probe|open|list|delete|enroll|verify|serve> %s [id]\n",
			ops->worker_name,
			ops->require_firmware_arg ? "<app.mdt|->" : "[firmware]");
		return 1;
	}
	const char *op = argv[1];
	const char *firmware = argc >= 3 ? argv[2] : "-";
	const struct rlimit none = { 0, 0 };
	(void)prctl(PR_SET_DUMPABLE, 0);
	(void)setrlimit(RLIMIT_CORE, &none);

	struct sigaction sa = { 0 };
	sa.sa_handler = on_signal;
	sigaction(SIGTERM, &sa, NULL);
	sigaction(SIGINT, &sa, NULL);
	sigaction(SIGHUP, &sa, NULL);
	sa.sa_handler = on_wake;
	sigaction(SIGUSR1, &sa, NULL);
	signal(SIGPIPE, SIG_IGN);

	if (!strcmp(op, "serve"))
		return resident_serve(ops, firmware);

	int rec_fd = fcntl(STDOUT_FILENO, F_DUPFD_CLOEXEC, 4);
	if (rec_fd < 0 || dup2(STDERR_FILENO, STDOUT_FILENO) < 0)
		return 2;
	FILE *records = fdopen(rec_fd, "w");
	if (!records) {
		close(rec_fd);
		return 2;
	}

	int resident = resident_connect();
	if (resident >= 0) {
		const char *id_str = (!strcmp(op, "delete") && argc >= 4) ?
				     argv[3] : NULL;
		int status = resident_client(resident, op, id_str, records);
		if (fclose(records))
			status = 1;
		return status ? 1 : 0;
	}

	struct gf_worker w = {
		.ops = ops,
		.ctrl_fd = STDIN_FILENO,
		.records = records,
	};

	int rc = ops->open(&w.tee, firmware, false);
	if (!rc) {
		uint32_t id = 0;
		if (!strcmp(op, "delete") &&
		    (argc < 4 || parse_template_id(argv[3], &id)))
			rc = -EINVAL;
		if (!rc)
			rc = gf_operate(&w, op, id);
		ops->close(w.tee);
	}
	if (fclose(records))
		rc = -EPIPE;

	return rc ? 1 : 0;
}
#endif
