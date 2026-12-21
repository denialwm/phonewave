// SPDX-License-Identifier: MIT
#define _GNU_SOURCE
#include "usb_state.h"

#include <ctype.h>
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <linux/netlink.h>
#include <linux/rtnetlink.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <unistd.h>

#define RETRY_INITIAL_MS 500U
#define RETRY_MAX_MS 10000U

static size_t trim_copy(const char *src, char *dst, size_t dst_size)
{
	size_t len;

	if (!src || dst_size == 0)
		return 0;

	while (*src && isspace((unsigned char)*src))
		src++;

	len = strlen(src);
	while (len > 0 && isspace((unsigned char)src[len - 1]))
		len--;

	if (len >= dst_size)
		len = dst_size - 1;
	memcpy(dst, src, len);
	dst[len] = '\0';
	return len;
}

bool udc_state_is_configured(const char *buf)
{
	char trimmed[64];

	if (trim_copy(buf, trimmed, sizeof(trimmed)) == 0)
		return false;
	return strcmp(trimmed, "configured") == 0;
}

bool carrier_is_active(const char *buf)
{
	char trimmed[32];

	if (trim_copy(buf, trimmed, sizeof(trimmed)) == 0)
		return false;
	return strcmp(trimmed, "1") == 0;
}

static bool read_small_file(const char *path, char *buf, size_t size)
{
	int fd;
	ssize_t n;

	if (size < 2)
		return false;

	fd = open(path, O_RDONLY | O_CLOEXEC);
	if (fd < 0)
		return false;

	do {
		n = read(fd, buf, size - 1);
	} while (n < 0 && errno == EINTR);

	close(fd);
	if (n <= 0)
		return false;

	buf[n] = '\0';
	return true;
}

static bool any_udc_configured(const char *root)
{
	char dir_path[PATH_MAX];
	char state_path[PATH_MAX];
	char buf[64];
	DIR *dir;
	struct dirent *de;
	bool active = false;
	int n;

	n = snprintf(dir_path, sizeof(dir_path), "%s/sys/class/udc", root);
	if (n < 0 || (size_t)n >= sizeof(dir_path))
		return false;

	dir = opendir(dir_path);
	if (!dir)
		return false;

	while ((de = readdir(dir)) != NULL) {
		if (de->d_name[0] == '.' &&
		    (de->d_name[1] == '\0' ||
		     (de->d_name[1] == '.' && de->d_name[2] == '\0')))
			continue;

		n = snprintf(state_path, sizeof(state_path), "%s/%s/state",
			     dir_path, de->d_name);
		if (n < 0 || (size_t)n >= sizeof(state_path))
			continue;

		if (read_small_file(state_path, buf, sizeof(buf)) &&
		    udc_state_is_configured(buf)) {
			active = true;
			break;
		}
	}

	closedir(dir);
	return active;
}

static bool usb0_carrier_up(const char *root)
{
	char path[PATH_MAX];
	char buf[32];
	int n;

	n = snprintf(path, sizeof(path), "%s/sys/class/net/usb0/carrier", root);
	if (n < 0 || (size_t)n >= sizeof(path))
		return false;

	if (!read_small_file(path, buf, sizeof(buf)))
		return false;

	return carrier_is_active(buf);
}

bool usb_data_is_active(const char *root)
{
	const char *prefix = root ? root : "";

	return any_udc_configured(prefix) || usb0_carrier_up(prefix);
}

struct uevent_match uevent_classify(const char *buf, size_t len)
{
	struct uevent_match match = { false, false };
	size_t pos = 0;

	if (!buf || len == 0)
		return match;

	while (pos < len) {
		const char *entry = buf + pos;
		size_t entry_len = strnlen(entry, len - pos);

		if (entry_len > 10 && strncmp(entry, "SUBSYSTEM=", 10) == 0) {
			const char *subsys = entry + 10;
			size_t subsys_len = entry_len - 10;

			if (subsys_len == 3 && memcmp(subsys, "udc", 3) == 0) {
				match.relevant = true;
				match.refresh_udc = true;
			} else if ((subsys_len == 10 && memcmp(subsys, "usb_gadget", 10) == 0) ||
				   (subsys_len == 12 && memcmp(subsys, "power_supply", 12) == 0) ||
				   (subsys_len == 5 && memcmp(subsys, "typec", 5) == 0) ||
				   (subsys_len == 3 && memcmp(subsys, "net", 3) == 0)) {
				match.relevant = true;
			}
			break;
		}

		pos += entry_len + 1;
	}

	return match;
}

bool rtnetlink_mentions_usb0(const void *buf, size_t len, unsigned int *cached_ifindex)
{
	const struct nlmsghdr *nlh;
	size_t rem = len;
	bool matched = false;

	if (!buf || len == 0)
		return false;

	for (nlh = (const struct nlmsghdr *)buf;
	     NLMSG_OK(nlh, rem);
	     nlh = NLMSG_NEXT(nlh, rem)) {
		const struct ifinfomsg *ifi;
		const struct rtattr *rta;
		int rta_len;
		bool is_usb0 = false;

		if (nlh->nlmsg_type == NLMSG_DONE)
			break;
		if (nlh->nlmsg_type != RTM_NEWLINK && nlh->nlmsg_type != RTM_DELLINK)
			continue;
		if (nlh->nlmsg_len < NLMSG_LENGTH(sizeof(*ifi)))
			continue;

		ifi = (const struct ifinfomsg *)NLMSG_DATA(nlh);
		rta = IFLA_RTA(ifi);
		rta_len = (int)IFLA_PAYLOAD(nlh);

		for (; RTA_OK(rta, rta_len); rta = RTA_NEXT(rta, rta_len)) {
			if (rta->rta_type == IFLA_IFNAME) {
				const char *ifname = (const char *)RTA_DATA(rta);
				size_t max_len = RTA_PAYLOAD(rta);

				if (max_len > 0 &&
				    strnlen(ifname, max_len) == 4 &&
				    memcmp(ifname, "usb0", 4) == 0) {
					is_usb0 = true;
				}
				break;
			}
		}

		if (is_usb0) {
			matched = true;
			if (cached_ifindex) {
				if (nlh->nlmsg_type == RTM_DELLINK)
					*cached_ifindex = 0;
				else if (ifi->ifi_index > 0)
					*cached_ifindex = (unsigned int)ifi->ifi_index;
			}
		} else if (cached_ifindex && *cached_ifindex != 0 &&
			   ifi->ifi_index > 0 &&
			   (unsigned int)ifi->ifi_index == *cached_ifindex) {
			matched = true;
			if (nlh->nlmsg_type == RTM_DELLINK)
				*cached_ifindex = 0;
		}
	}

	return matched;
}

void inhibitor_init(struct inhibitor_state *st, const struct inhibitor_ops *ops, void *ctx)
{
	st->fd = -1;
	st->usb_active = false;
	st->acquire_pending = false;
	st->retry_ms = 0;
	st->ops = ops;
	st->ops_ctx = ctx;
}

static unsigned int next_backoff_ms(unsigned int current_ms)
{
	if (current_ms == 0)
		return RETRY_INITIAL_MS;
	if (current_ms >= RETRY_MAX_MS / 2)
		return RETRY_MAX_MS;
	return current_ms * 2;
}

enum inhibitor_action inhibitor_reconcile(struct inhibitor_state *st, bool usb_active)
{
	st->usb_active = usb_active;

	if (usb_active) {
		if (st->fd >= 0) {
			st->acquire_pending = false;
			st->retry_ms = 0;
			return INHIBITOR_NOOP;
		}

		int fd = st->ops->acquire(st->ops_ctx);
		if (fd >= 0) {
			st->fd = fd;
			st->acquire_pending = false;
			st->retry_ms = 0;
			return INHIBITOR_ACQUIRED;
		}

		st->acquire_pending = true;
		st->retry_ms = next_backoff_ms(st->retry_ms);
		return INHIBITOR_RETRY;
	}

	st->acquire_pending = false;
	st->retry_ms = 0;
	if (st->fd >= 0) {
		int old_fd = st->fd;
		st->fd = -1;
		st->ops->release(st->ops_ctx, old_fd);
		return INHIBITOR_RELEASED;
	}

	return INHIBITOR_NOOP;
}

bool inhibitor_on_logind_lost(struct inhibitor_state *st)
{
	st->acquire_pending = false;
	st->retry_ms = 0;
	if (st->fd >= 0) {
		int old_fd = st->fd;
		st->fd = -1;
		st->ops->release(st->ops_ctx, old_fd);
		return true;
	}
	return false;
}

enum inhibitor_action inhibitor_on_logind_appeared(struct inhibitor_state *st, bool usb_active)
{
	if (st->fd >= 0) {
		int old_fd = st->fd;
		st->fd = -1;
		st->ops->release(st->ops_ctx, old_fd);
	}
	st->retry_ms = 0;
	return inhibitor_reconcile(st, usb_active);
}

bool inhibitor_shutdown(struct inhibitor_state *st)
{
	st->acquire_pending = false;
	st->retry_ms = 0;
	st->usb_active = false;
	if (st->fd >= 0) {
		int old_fd = st->fd;
		st->fd = -1;
		st->ops->release(st->ops_ctx, old_fd);
		return true;
	}
	return false;
}

unsigned int inhibitor_next_retry_ms(const struct inhibitor_state *st)
{
	return st->acquire_pending ? st->retry_ms : 0;
}
