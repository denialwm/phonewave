// SPDX-License-Identifier: MIT
/*
 * usb-sleep-inhibit: holds a systemd-logind "sleep" block inhibitor while a
 * USB peripheral data host is actively enumerated (any /sys/class/udc/<name>/state
 * reads "configured", or /sys/class/net/usb0/carrier reads "1").
 *
 * Purely event-driven with zero periodic polling when idle:
 *   - POLLPRI on open /sys/class/udc/<name>/state fds (sysfs_notify wakeups)
 *   - NETLINK_ROUTE (RTMGRP_LINK) for usb0 carrier and link changes
 *   - NETLINK_KOBJECT_UEVENT for udc, usb_gadget, power_supply, typec, net
 *   - sd-bus NameOwnerChanged for org.freedesktop.login1 reconnect/restart
 *   - signalfd for clean SIGTERM/SIGINT exit
 */
#define _GNU_SOURCE
#include "usb_state.h"

#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <linux/netlink.h>
#include <linux/rtnetlink.h>
#include <net/if.h>
#include <poll.h>
#include <signal.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/signalfd.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <systemd/sd-bus.h>
#include <systemd/sd-daemon.h>
#include <time.h>
#include <unistd.h>

#define MAX_UDC_WATCHES 32
#define BUS_RETRY_INITIAL_MS 500U
#define BUS_RETRY_MAX_MS 10000U
#define NETLINK_RCVBUF_BYTES (256 * 1024)

struct udc_watch {
	char name[NAME_MAX + 1];
	dev_t dev;
	ino_t ino;
	int fd;
	bool seen;
};

struct daemon_ctx {
	const char *root;
	sd_bus *bus;
	char logind_owner[128];
	bool bus_disconnected;
	bool logind_lost;
	bool logind_appeared;
	unsigned int bus_retry_ms;
	uint64_t bus_retry_deadline_ms;
	uint64_t inhibit_retry_deadline_ms;
	unsigned int usb0_ifindex;
	struct udc_watch watches[MAX_UDC_WATCHES];
	size_t watch_count;
};

static uint64_t monotonic_usec(void)
{
	struct timespec ts;

	if (clock_gettime(CLOCK_MONOTONIC, &ts) < 0)
		return 0;
	return (uint64_t)ts.tv_sec * 1000000ULL + (uint64_t)ts.tv_nsec / 1000ULL;
}

static uint64_t monotonic_ms(void)
{
	return monotonic_usec() / 1000ULL;
}

static void udc_watch_close(struct udc_watch *w)
{
	if (w->fd >= 0) {
		close(w->fd);
		w->fd = -1;
	}
}

static void udc_watches_clear(struct daemon_ctx *ctx)
{
	for (size_t i = 0; i < ctx->watch_count; i++)
		udc_watch_close(&ctx->watches[i]);
	ctx->watch_count = 0;
}

static bool udc_watch_sync_read(int fd)
{
	char buf[64];
	ssize_t n;

	if (lseek(fd, 0, SEEK_SET) < 0)
		return false;

	do {
		n = read(fd, buf, sizeof(buf) - 1);
	} while (n < 0 && errno == EINTR);

	return n > 0;
}

static void udc_watches_refresh(struct daemon_ctx *ctx)
{
	char dir_path[PATH_MAX];
	char state_path[PATH_MAX];
	DIR *dir;
	struct dirent *de;
	int n;

	for (size_t i = 0; i < ctx->watch_count; i++)
		ctx->watches[i].seen = false;

	n = snprintf(dir_path, sizeof(dir_path), "%s/sys/class/udc", ctx->root);
	if (n < 0 || (size_t)n >= sizeof(dir_path))
		goto prune;

	dir = opendir(dir_path);
	if (!dir)
		goto prune;

	while ((de = readdir(dir)) != NULL) {
		struct stat st;
		bool found = false;

		if (de->d_name[0] == '.' &&
		    (de->d_name[1] == '\0' ||
		     (de->d_name[1] == '.' && de->d_name[2] == '\0')))
			continue;

		n = snprintf(state_path, sizeof(state_path), "%s/%s/state",
			     dir_path, de->d_name);
		if (n < 0 || (size_t)n >= sizeof(state_path))
			continue;

		if (stat(state_path, &st) < 0)
			continue;

		for (size_t i = 0; i < ctx->watch_count; i++) {
			if (strcmp(ctx->watches[i].name, de->d_name) == 0 &&
			    ctx->watches[i].dev == st.st_dev &&
			    ctx->watches[i].ino == st.st_ino) {
				ctx->watches[i].seen = true;
				found = true;
				break;
			}
		}

		if (found || ctx->watch_count >= MAX_UDC_WATCHES)
			continue;

		int fd = open(state_path, O_RDONLY | O_CLOEXEC);
		if (fd < 0)
			continue;

		if (!udc_watch_sync_read(fd)) {
			close(fd);
			continue;
		}

		struct udc_watch *w = &ctx->watches[ctx->watch_count++];
		snprintf(w->name, sizeof(w->name), "%s", de->d_name);
		w->dev = st.st_dev;
		w->ino = st.st_ino;
		w->fd = fd;
		w->seen = true;
	}

	closedir(dir);

prune:
	{
		size_t out = 0;
		for (size_t i = 0; i < ctx->watch_count; i++) {
			if (ctx->watches[i].seen && ctx->watches[i].fd >= 0) {
				if (out != i)
					ctx->watches[out] = ctx->watches[i];
				out++;
			} else {
				udc_watch_close(&ctx->watches[i]);
			}
		}
		ctx->watch_count = out;
	}
}

static int open_netlink_socket(int protocol, uint32_t groups)
{
	struct sockaddr_nl addr;
	int fd, rcvbuf = NETLINK_RCVBUF_BYTES;

	fd = socket(AF_NETLINK, SOCK_RAW | SOCK_NONBLOCK | SOCK_CLOEXEC, protocol);
	if (fd < 0)
		return -errno;

	(void)setsockopt(fd, SOL_SOCKET, SO_RCVBUF, &rcvbuf, sizeof(rcvbuf));

	memset(&addr, 0, sizeof(addr));
	addr.nl_family = AF_NETLINK;
	addr.nl_groups = groups;

	if (bind(fd, (struct sockaddr *)&addr, sizeof(addr)) < 0) {
		int err = -errno;
		close(fd);
		return err;
	}

	return fd;
}

static void refresh_logind_owner(struct daemon_ctx *ctx)
{
	sd_bus_error error = SD_BUS_ERROR_NULL;
	sd_bus_message *reply = NULL;
	const char *owner = NULL;
	int r;

	ctx->logind_owner[0] = '\0';
	if (!ctx->bus)
		return;

	r = sd_bus_call_method(ctx->bus,
			       "org.freedesktop.DBus",
			       "/org/freedesktop/DBus",
			       "org.freedesktop.DBus",
			       "GetNameOwner",
			       &error,
			       &reply,
			       "s",
			       "org.freedesktop.login1");
	if (r >= 0 && sd_bus_message_read(reply, "s", &owner) >= 0 && owner)
		snprintf(ctx->logind_owner, sizeof(ctx->logind_owner), "%s", owner);

	sd_bus_error_free(&error);
	sd_bus_message_unref(reply);
}

static int on_name_owner_changed(sd_bus_message *m, void *userdata, sd_bus_error *ret_error)
{
	struct daemon_ctx *ctx = userdata;
	const char *name = NULL, *old_owner = NULL, *new_owner = NULL;

	(void)ret_error;
	if (sd_bus_message_read(m, "sss", &name, &old_owner, &new_owner) < 0)
		return 0;

	if (!name || strcmp(name, "org.freedesktop.login1") != 0)
		return 0;

	if (!new_owner || new_owner[0] == '\0') {
		ctx->logind_owner[0] = '\0';
		ctx->logind_lost = true;
		ctx->logind_appeared = false;
	} else if (strcmp(new_owner, ctx->logind_owner) != 0) {
		snprintf(ctx->logind_owner, sizeof(ctx->logind_owner), "%s", new_owner);
		ctx->logind_appeared = true;
		ctx->logind_lost = false;
	}

	return 0;
}

static int on_bus_disconnected(sd_bus_message *m, void *userdata, sd_bus_error *ret_error)
{
	struct daemon_ctx *ctx = userdata;

	(void)m;
	(void)ret_error;
	ctx->bus_disconnected = true;
	return 0;
}

static int bus_connect(struct daemon_ctx *ctx)
{
	sd_bus *bus = NULL;
	int r;

	r = sd_bus_open_system(&bus);
	if (r < 0)
		return r;

	r = sd_bus_add_match(bus, NULL,
			     "type='signal',"
			     "sender='org.freedesktop.DBus',"
			     "path='/org/freedesktop/DBus',"
			     "interface='org.freedesktop.DBus',"
			     "member='NameOwnerChanged',"
			     "arg0='org.freedesktop.login1'",
			     on_name_owner_changed, ctx);
	if (r < 0) {
		sd_bus_unref(bus);
		return r;
	}

	r = sd_bus_add_match(bus, NULL,
			     "type='signal',"
			     "sender='org.freedesktop.DBus.Local',"
			     "path='/org/freedesktop/DBus/Local',"
			     "interface='org.freedesktop.DBus.Local',"
			     "member='Disconnected'",
			     on_bus_disconnected, ctx);
	if (r < 0) {
		sd_bus_unref(bus);
		return r;
	}

	ctx->bus = bus;
	ctx->bus_disconnected = false;
	ctx->bus_retry_ms = 0;
	ctx->bus_retry_deadline_ms = 0;
	refresh_logind_owner(ctx);
	return 0;
}

static void schedule_bus_reconnect(struct daemon_ctx *ctx)
{
	if (ctx->bus) {
		sd_bus_flush_close_unref(ctx->bus);
		ctx->bus = NULL;
	}
	ctx->bus_disconnected = false;
	ctx->logind_owner[0] = '\0';

	if (ctx->bus_retry_ms == 0)
		ctx->bus_retry_ms = BUS_RETRY_INITIAL_MS;
	else if (ctx->bus_retry_ms >= BUS_RETRY_MAX_MS / 2)
		ctx->bus_retry_ms = BUS_RETRY_MAX_MS;
	else
		ctx->bus_retry_ms *= 2;

	ctx->bus_retry_deadline_ms = monotonic_ms() + ctx->bus_retry_ms;
}

static int logind_acquire(void *userdata)
{
	struct daemon_ctx *ctx = userdata;
	sd_bus_error error = SD_BUS_ERROR_NULL;
	sd_bus_message *reply = NULL;
	int raw_fd = -1, owned_fd = -1;
	int r;

	if (!ctx->bus)
		return -ENOTCONN;

	r = sd_bus_call_method(ctx->bus,
			       "org.freedesktop.login1",
			       "/org/freedesktop/login1",
			       "org.freedesktop.login1.Manager",
			       "Inhibit",
			       &error,
			       &reply,
			       "ssss",
			       "sleep",
			       "phonewave-usb",
			       "USB data connection active",
			       "block");
	if (r < 0) {
		fprintf(stderr, "usb-sleep-inhibit: Inhibit failed: %s\n",
			error.message ? error.message : strerror(-r));
		goto out;
	}

	r = sd_bus_message_read(reply, "h", &raw_fd);
	if (r < 0 || raw_fd < 0) {
		fprintf(stderr, "usb-sleep-inhibit: invalid fd from Inhibit reply\n");
		r = r < 0 ? r : -EPROTO;
		goto out;
	}

	/*
	 * sd_bus_message_read("h") returns a borrowed fd owned by reply; dup
	 * it before unreffing reply so the inhibitor remains held.
	 */
	owned_fd = fcntl(raw_fd, F_DUPFD_CLOEXEC, 3);
	if (owned_fd < 0) {
		r = -errno;
		fprintf(stderr, "usb-sleep-inhibit: fcntl(F_DUPFD_CLOEXEC) failed: %s\n",
			strerror(-r));
		goto out;
	}

	if (ctx->logind_owner[0] == '\0')
		refresh_logind_owner(ctx);

out:
	sd_bus_error_free(&error);
	sd_bus_message_unref(reply);
	return owned_fd >= 0 ? owned_fd : r;
}

static void logind_release(void *userdata, int fd)
{
	(void)userdata;
	if (fd >= 0)
		close(fd);
}

static void apply_reconcile(struct daemon_ctx *ctx, struct inhibitor_state *st, bool usb_active)
{
	enum inhibitor_action act = inhibitor_reconcile(st, usb_active);

	switch (act) {
	case INHIBITOR_ACQUIRED:
		ctx->inhibit_retry_deadline_ms = 0;
		fprintf(stderr, "usb-sleep-inhibit: USB data active, holding sleep inhibitor\n");
		break;
	case INHIBITOR_RELEASED:
		ctx->inhibit_retry_deadline_ms = 0;
		fprintf(stderr, "usb-sleep-inhibit: USB data inactive, released sleep inhibitor\n");
		break;
	case INHIBITOR_RETRY: {
		unsigned int delay = inhibitor_next_retry_ms(st);
		ctx->inhibit_retry_deadline_ms = delay > 0 ? monotonic_ms() + delay : 0;
		break;
	}
	case INHIBITOR_NOOP:
		if (!st->acquire_pending)
			ctx->inhibit_retry_deadline_ms = 0;
		break;
	}
}

static void drain_rtnetlink(int fd, struct daemon_ctx *ctx, bool *need_recheck)
{
	char buf[8192];

	for (;;) {
		ssize_t n = recv(fd, buf, sizeof(buf), 0);
		if (n < 0) {
			if (errno == EINTR)
				continue;
			if (errno == EAGAIN || errno == EWOULDBLOCK)
				break;
			if (errno == ENOBUFS) {
				*need_recheck = true;
				continue;
			}
			fprintf(stderr, "usb-sleep-inhibit: rtnetlink recv error: %s\n",
				strerror(errno));
			break;
		}
		if (n == 0)
			break;

		if (rtnetlink_mentions_usb0(buf, (size_t)n, &ctx->usb0_ifindex))
			*need_recheck = true;
	}
}

static void drain_uevents(int fd, bool *need_recheck, bool *need_udc_refresh, size_t watch_count)
{
	char buf[8192];

	for (;;) {
		ssize_t n = recv(fd, buf, sizeof(buf), 0);
		if (n < 0) {
			if (errno == EINTR)
				continue;
			if (errno == EAGAIN || errno == EWOULDBLOCK)
				break;
			if (errno == ENOBUFS) {
				*need_recheck = true;
				*need_udc_refresh = true;
				continue;
			}
			fprintf(stderr, "usb-sleep-inhibit: uevent recv error: %s\n",
				strerror(errno));
			break;
		}
		if (n == 0)
			break;

		struct uevent_match m = uevent_classify(buf, (size_t)n);
		if (m.relevant) {
			*need_recheck = true;
			if (m.refresh_udc || watch_count == 0)
				*need_udc_refresh = true;
		}
	}
}

static int compute_poll_timeout_ms(struct daemon_ctx *ctx)
{
	int timeout_ms = -1;
	uint64_t now_ms = 0;

	if (ctx->bus) {
		uint64_t bus_timeout_usec = UINT64_MAX;
		if (sd_bus_get_timeout(ctx->bus, &bus_timeout_usec) >= 0 &&
		    bus_timeout_usec != UINT64_MAX) {
			uint64_t now_usec = monotonic_usec();
			uint64_t diff_ms = bus_timeout_usec > now_usec
				? (bus_timeout_usec - now_usec + 999ULL) / 1000ULL
				: 0ULL;
			timeout_ms = diff_ms > (uint64_t)INT_MAX ? INT_MAX : (int)diff_ms;
		}
	}

	if (ctx->bus_retry_deadline_ms != 0 || ctx->inhibit_retry_deadline_ms != 0)
		now_ms = monotonic_ms();

	if (ctx->bus_retry_deadline_ms != 0) {
		uint64_t diff = ctx->bus_retry_deadline_ms > now_ms
			? ctx->bus_retry_deadline_ms - now_ms : 0;
		int d = diff > (uint64_t)INT_MAX ? INT_MAX : (int)diff;
		if (timeout_ms < 0 || d < timeout_ms)
			timeout_ms = d;
	}

	if (ctx->inhibit_retry_deadline_ms != 0) {
		uint64_t diff = ctx->inhibit_retry_deadline_ms > now_ms
			? ctx->inhibit_retry_deadline_ms - now_ms : 0;
		int d = diff > (uint64_t)INT_MAX ? INT_MAX : (int)diff;
		if (timeout_ms < 0 || d < timeout_ms)
			timeout_ms = d;
	}

	return timeout_ms;
}

static void usage(FILE *out)
{
	fprintf(out,
		"usage: usb-sleep-inhibit [--root DIR] [--check]\n"
		"  --root DIR  read sysfs under DIR instead of /\n"
		"  --check     print active or inactive once and exit\n");
}

int main(int argc, char **argv)
{
	const char *root = "";
	bool check_only = false;
	struct daemon_ctx ctx;
	struct inhibitor_state st;
	const struct inhibitor_ops ops = {
		.acquire = logind_acquire,
		.release = logind_release,
	};
	int sig_fd = -1, rtnl_fd = -1, uevent_fd = -1;
	int exit_code = 0;

	setvbuf(stderr, NULL, _IOLBF, 0);

	for (int i = 1; i < argc; i++) {
		if (strcmp(argv[i], "--root") == 0 && i + 1 < argc) {
			root = argv[++i];
		} else if (strcmp(argv[i], "--check") == 0) {
			check_only = true;
		} else if (strcmp(argv[i], "-h") == 0 || strcmp(argv[i], "--help") == 0) {
			usage(stdout);
			return 0;
		} else {
			usage(stderr);
			return 2;
		}
	}

	if (check_only) {
		puts(usb_data_is_active(root) ? "active" : "inactive");
		return 0;
	}

	signal(SIGPIPE, SIG_IGN);

	sigset_t mask;
	sigemptyset(&mask);
	sigaddset(&mask, SIGTERM);
	sigaddset(&mask, SIGINT);
	if (sigprocmask(SIG_BLOCK, &mask, NULL) < 0) {
		fprintf(stderr, "usb-sleep-inhibit: sigprocmask failed: %s\n", strerror(errno));
		return 1;
	}

	sig_fd = signalfd(-1, &mask, SFD_NONBLOCK | SFD_CLOEXEC);
	if (sig_fd < 0) {
		fprintf(stderr, "usb-sleep-inhibit: signalfd failed: %s\n", strerror(errno));
		return 1;
	}

	/*
	 * Bind event sockets and open UDC sysfs watches before reading initial
	 * state so transitions during startup are never missed.
	 */
	rtnl_fd = open_netlink_socket(NETLINK_ROUTE, RTMGRP_LINK);
	if (rtnl_fd < 0) {
		fprintf(stderr, "usb-sleep-inhibit: NETLINK_ROUTE bind failed: %s\n",
			strerror(-rtnl_fd));
		exit_code = 1;
		goto cleanup;
	}

	uevent_fd = open_netlink_socket(NETLINK_KOBJECT_UEVENT, 1U);
	if (uevent_fd < 0) {
		fprintf(stderr, "usb-sleep-inhibit: NETLINK_KOBJECT_UEVENT bind failed: %s\n",
			strerror(-uevent_fd));
		exit_code = 1;
		goto cleanup;
	}

	memset(&ctx, 0, sizeof(ctx));
	ctx.root = root;
	ctx.usb0_ifindex = if_nametoindex("usb0");
	inhibitor_init(&st, &ops, &ctx);

	udc_watches_refresh(&ctx);

	int r = bus_connect(&ctx);
	if (r < 0) {
		fprintf(stderr, "usb-sleep-inhibit: D-Bus connect failed, will retry: %s\n",
			strerror(-r));
		schedule_bus_reconnect(&ctx);
	}

	apply_reconcile(&ctx, &st, usb_data_is_active(ctx.root));
	(void)sd_notify(0, "READY=1");

	for (;;) {
		bool need_recheck = false;
		bool need_udc_refresh = false;

		if (ctx.bus) {
			while ((r = sd_bus_process(ctx.bus, NULL)) > 0)
				;
			if (r < 0 || ctx.bus_disconnected) {
				fprintf(stderr, "usb-sleep-inhibit: D-Bus disconnected, reconnecting\n");
				schedule_bus_reconnect(&ctx);
			}
		}

		if (ctx.logind_lost) {
			ctx.logind_lost = false;
			ctx.inhibit_retry_deadline_ms = 0;
			if (inhibitor_on_logind_lost(&st))
				fprintf(stderr, "usb-sleep-inhibit: logind stopped, cleared sleep inhibitor\n");
		}

		if (ctx.logind_appeared) {
			ctx.logind_appeared = false;
			enum inhibitor_action act =
				inhibitor_on_logind_appeared(&st, usb_data_is_active(ctx.root));
			if (act == INHIBITOR_ACQUIRED) {
				ctx.inhibit_retry_deadline_ms = 0;
				fprintf(stderr, "usb-sleep-inhibit: logind ready, re-acquired sleep inhibitor\n");
			} else if (act == INHIBITOR_RETRY) {
				unsigned int delay = inhibitor_next_retry_ms(&st);
				ctx.inhibit_retry_deadline_ms = delay > 0 ? monotonic_ms() + delay : 0;
			} else {
				ctx.inhibit_retry_deadline_ms = 0;
			}
		}

		struct pollfd pfds[4 + MAX_UDC_WATCHES];
		nfds_t nfds = 0;
		int idx_sig = -1, idx_rtnl = -1, idx_uevent = -1, idx_bus = -1;
		int idx_udc_base = -1;

		idx_sig = (int)nfds;
		pfds[nfds++] = (struct pollfd){ .fd = sig_fd, .events = POLLIN };

		idx_rtnl = (int)nfds;
		pfds[nfds++] = (struct pollfd){ .fd = rtnl_fd, .events = POLLIN };

		idx_uevent = (int)nfds;
		pfds[nfds++] = (struct pollfd){ .fd = uevent_fd, .events = POLLIN };

		if (ctx.bus) {
			int bus_fd = sd_bus_get_fd(ctx.bus);
			int bus_ev = sd_bus_get_events(ctx.bus);
			if (bus_fd >= 0 && bus_ev >= 0) {
				idx_bus = (int)nfds;
				pfds[nfds++] = (struct pollfd){
					.fd = bus_fd,
					.events = (short)bus_ev,
				};
			} else {
				schedule_bus_reconnect(&ctx);
			}
		}

		idx_udc_base = (int)nfds;
		for (size_t i = 0; i < ctx.watch_count; i++) {
			pfds[nfds++] = (struct pollfd){
				.fd = ctx.watches[i].fd,
				.events = POLLPRI,
			};
		}

		int timeout_ms = compute_poll_timeout_ms(&ctx);
		int pr = poll(pfds, nfds, timeout_ms);
		if (pr < 0) {
			if (errno == EINTR)
				continue;
			fprintf(stderr, "usb-sleep-inhibit: poll failed: %s\n", strerror(errno));
			exit_code = 1;
			break;
		}

		if (pfds[idx_sig].revents & POLLIN) {
			struct signalfd_siginfo info;
			while (read(sig_fd, &info, sizeof(info)) > 0)
				;
			break;
		}

		if (pfds[idx_rtnl].revents & (POLLIN | POLLERR))
			drain_rtnetlink(rtnl_fd, &ctx, &need_recheck);

		if (pfds[idx_uevent].revents & (POLLIN | POLLERR))
			drain_uevents(uevent_fd, &need_recheck, &need_udc_refresh, ctx.watch_count);

		if (idx_bus >= 0 && (pfds[idx_bus].revents & (POLLHUP | POLLERR)))
			ctx.bus_disconnected = true;

		for (size_t i = 0; i < ctx.watch_count; i++) {
			short rev = pfds[idx_udc_base + (int)i].revents;
			if (!rev)
				continue;
			need_recheck = true;
			if ((rev & (POLLHUP | POLLNVAL)) ||
			    !udc_watch_sync_read(ctx.watches[i].fd)) {
				udc_watch_close(&ctx.watches[i]);
				need_udc_refresh = true;
			}
		}

		if (ctx.bus_retry_deadline_ms != 0 && monotonic_ms() >= ctx.bus_retry_deadline_ms) {
			r = bus_connect(&ctx);
			if (r == 0) {
				fprintf(stderr, "usb-sleep-inhibit: reconnected to D-Bus\n");
				need_recheck = true;
			} else {
				schedule_bus_reconnect(&ctx);
			}
		}

		if (ctx.inhibit_retry_deadline_ms != 0 &&
		    monotonic_ms() >= ctx.inhibit_retry_deadline_ms) {
			ctx.inhibit_retry_deadline_ms = 0;
			need_recheck = true;
		}

		if (need_udc_refresh)
			udc_watches_refresh(&ctx);

		if (need_recheck)
			apply_reconcile(&ctx, &st, usb_data_is_active(ctx.root));
	}

	(void)sd_notify(0, "STOPPING=1");
	if (inhibitor_shutdown(&st))
		fprintf(stderr, "usb-sleep-inhibit: shutdown, released sleep inhibitor\n");

	udc_watches_clear(&ctx);
	if (ctx.bus)
		sd_bus_flush_close_unref(ctx.bus);

cleanup:
	if (uevent_fd >= 0)
		close(uevent_fd);
	if (rtnl_fd >= 0)
		close(rtnl_fd);
	if (sig_fd >= 0)
		close(sig_fd);
	return exit_code;
}
