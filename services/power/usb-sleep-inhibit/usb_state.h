// SPDX-License-Identifier: MIT
#ifndef USB_SLEEP_INHIBIT_STATE_H
#define USB_SLEEP_INHIBIT_STATE_H

#include <stdbool.h>
#include <stddef.h>

/*
 * Check whether a /sys/class/udc/<name>/state buffer indicates a configured
 * USB peripheral data session.
 */
bool udc_state_is_configured(const char *buf);

/*
 * Check whether a /sys/class/net/usb0/carrier buffer indicates link carrier up.
 */
bool carrier_is_active(const char *buf);

/*
 * Inspect sysfs under root (pass "" for the live system root) and return true
 * when a USB peripheral data host is actively enumerated:
 *   1. Any <root>/sys/class/udc/<name>/state reads "configured", OR
 *   2. <root>/sys/class/net/usb0/carrier reads "1".
 */
bool usb_data_is_active(const char *root);

struct uevent_match {
	bool relevant;
	bool refresh_udc;
};

/*
 * Classify a NUL-delimited NETLINK_KOBJECT_UEVENT message.
 * Relevant subsystems: udc, usb_gadget, power_supply, typec, net.
 * refresh_udc is set for udc events so callers refresh UDC state watches.
 */
struct uevent_match uevent_classify(const char *buf, size_t len);

/*
 * Inspect a NETLINK_ROUTE message buffer for link events affecting usb0.
 * Updates *cached_ifindex when usb0 appears or disappears.
 */
bool rtnetlink_mentions_usb0(const void *buf, size_t len, unsigned int *cached_ifindex);

struct inhibitor_ops {
	/* Acquire a logind sleep inhibitor; return owned fd >= 0 or -errno. */
	int (*acquire)(void *ctx);
	/* Release an owned inhibitor fd. */
	void (*release)(void *ctx, int fd);
};

enum inhibitor_action {
	INHIBITOR_NOOP = 0,
	INHIBITOR_ACQUIRED,
	INHIBITOR_RELEASED,
	INHIBITOR_RETRY,
};

struct inhibitor_state {
	int fd;
	bool usb_active;
	bool acquire_pending;
	unsigned int retry_ms;
	const struct inhibitor_ops *ops;
	void *ops_ctx;
};

void inhibitor_init(struct inhibitor_state *st, const struct inhibitor_ops *ops, void *ctx);
enum inhibitor_action inhibitor_reconcile(struct inhibitor_state *st, bool usb_active);
bool inhibitor_on_logind_lost(struct inhibitor_state *st);
enum inhibitor_action inhibitor_on_logind_appeared(struct inhibitor_state *st, bool usb_active);
bool inhibitor_shutdown(struct inhibitor_state *st);
unsigned int inhibitor_next_retry_ms(const struct inhibitor_state *st);

#endif /* USB_SLEEP_INHIBIT_STATE_H */
