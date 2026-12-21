// SPDX-License-Identifier: MIT
#define _GNU_SOURCE
#include "usb_state.h"

#include <errno.h>
#include <linux/netlink.h>
#include <linux/rtnetlink.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

static int failures = 0;

#define EXPECT(cond, msg)                                                      \
	do {                                                                   \
		if (!(cond)) {                                                 \
			fprintf(stderr, "FAIL %s:%d: %s\n", __FILE__,          \
				__LINE__, (msg));                              \
			failures++;                                            \
		}                                                              \
	} while (0)

static void mkdir_p(const char *path)
{
	char tmp[512];
	size_t len;

	snprintf(tmp, sizeof(tmp), "%s", path);
	len = strlen(tmp);
	for (size_t i = 1; i < len; i++) {
		if (tmp[i] == '/') {
			tmp[i] = '\0';
			(void)mkdir(tmp, 0755);
			tmp[i] = '/';
		}
	}
	(void)mkdir(tmp, 0755);
}

static void write_file(const char *path, const char *content)
{
	FILE *f = fopen(path, "w");
	EXPECT(f != NULL, "fopen for write");
	if (!f)
		return;
	fputs(content, f);
	fclose(f);
}

static void test_parsers(void)
{
	EXPECT(udc_state_is_configured("configured"), "configured plain");
	EXPECT(udc_state_is_configured("configured\n"), "configured newline");
	EXPECT(udc_state_is_configured("  configured \r\n"), "configured whitespace");
	EXPECT(!udc_state_is_configured("not attached\n"), "not attached");
	EXPECT(!udc_state_is_configured("attached\n"), "attached");
	EXPECT(!udc_state_is_configured("powered\n"), "powered");
	EXPECT(!udc_state_is_configured("default\n"), "default");
	EXPECT(!udc_state_is_configured("addressed\n"), "addressed");
	EXPECT(!udc_state_is_configured("suspended\n"), "suspended");
	EXPECT(!udc_state_is_configured(""), "empty udc state");
	EXPECT(!udc_state_is_configured(NULL), "null udc state");

	EXPECT(carrier_is_active("1"), "carrier 1 plain");
	EXPECT(carrier_is_active("1\n"), "carrier 1 newline");
	EXPECT(!carrier_is_active("0\n"), "carrier 0");
	EXPECT(!carrier_is_active(""), "empty carrier");
	EXPECT(!carrier_is_active("10\n"), "carrier 10 invalid");
	EXPECT(!carrier_is_active(NULL), "null carrier");
}

static void test_sysfs_detection(void)
{
	char tmpl[] = "/tmp/usb-sleep-inhibit-test.XXXXXX";
	char *root = mkdtemp(tmpl);
	char p1[512], p2[512], p3[512];

	EXPECT(root != NULL, "mkdtemp");
	if (!root)
		return;

	/* Empty sysfs: inactive. */
	EXPECT(!usb_data_is_active(root), "empty root inactive");

	snprintf(p1, sizeof(p1), "%s/sys/class/udc/a600000.usb", root);
	mkdir_p(p1);
	snprintf(p1, sizeof(p1), "%s/sys/class/udc/a600000.usb/state", root);

	snprintf(p2, sizeof(p2), "%s/sys/class/net/usb0", root);
	mkdir_p(p2);
	snprintf(p2, sizeof(p2), "%s/sys/class/net/usb0/carrier", root);

	/* Dumb wall charger: not attached + carrier 0 -> inactive. */
	write_file(p1, "not attached\n");
	write_file(p2, "0\n");
	EXPECT(!usb_data_is_active(root), "wall charger not attached");

	/* Suspended / powered without host enumeration -> inactive. */
	write_file(p1, "suspended\n");
	EXPECT(!usb_data_is_active(root), "wall charger suspended");
	write_file(p1, "powered\n");
	EXPECT(!usb_data_is_active(root), "wall charger powered");

	/* PC ECM connection: configured + carrier 1 -> active. */
	write_file(p1, "configured\n");
	write_file(p2, "1\n");
	EXPECT(usb_data_is_active(root), "PC ECM active");

	/* PC ADB/ACM/MTP connection without usb0 carrier -> active via UDC. */
	unlink(p2);
	EXPECT(usb_data_is_active(root), "PC ADB/ACM active without usb0");

	/* Unusual UDC state, but usb0 carrier up -> active via carrier. */
	write_file(p1, "attached\n");
	write_file(p2, "1\n");
	EXPECT(usb_data_is_active(root), "usb0 carrier fallback active");

	/* Disconnect -> inactive. */
	write_file(p1, "not attached\n");
	write_file(p2, "0\n");
	EXPECT(!usb_data_is_active(root), "disconnected inactive");

	/* Multi-UDC: second controller configured -> active. */
	snprintf(p3, sizeof(p3), "%s/sys/class/udc/a800000.usb", root);
	mkdir_p(p3);
	snprintf(p3, sizeof(p3), "%s/sys/class/udc/a800000.usb/state", root);
	write_file(p3, "configured\n");
	EXPECT(usb_data_is_active(root), "second UDC configured");

	write_file(p3, "not attached\n");
	EXPECT(!usb_data_is_active(root), "both UDCs not attached");

	/* Clean up temp tree. */
	unlink(p1);
	unlink(p2);
	unlink(p3);
	snprintf(p1, sizeof(p1), "%s/sys/class/udc/a600000.usb", root);
	rmdir(p1);
	snprintf(p3, sizeof(p3), "%s/sys/class/udc/a800000.usb", root);
	rmdir(p3);
	snprintf(p1, sizeof(p1), "%s/sys/class/udc", root);
	rmdir(p1);
	snprintf(p2, sizeof(p2), "%s/sys/class/net/usb0", root);
	rmdir(p2);
	snprintf(p2, sizeof(p2), "%s/sys/class/net", root);
	rmdir(p2);
	snprintf(p1, sizeof(p1), "%s/sys/class", root);
	rmdir(p1);
	snprintf(p1, sizeof(p1), "%s/sys", root);
	rmdir(p1);
	rmdir(root);
}

static void test_uevent_classify(void)
{
	const char udc_ev[] = "change@/devices/udc/a600000.usb\0ACTION=change\0SUBSYSTEM=udc\0";
	struct uevent_match m = uevent_classify(udc_ev, sizeof(udc_ev));
	EXPECT(m.relevant && m.refresh_udc, "udc uevent");

	const char gadget_ev[] = "change@/devices/gadget\0SUBSYSTEM=usb_gadget\0";
	m = uevent_classify(gadget_ev, sizeof(gadget_ev));
	EXPECT(m.relevant && !m.refresh_udc, "usb_gadget uevent");

	const char ps_ev[] = "change@/devices/ps\0SUBSYSTEM=power_supply\0";
	m = uevent_classify(ps_ev, sizeof(ps_ev));
	EXPECT(m.relevant && !m.refresh_udc, "power_supply uevent");

	const char typec_ev[] = "change@/devices/typec\0SUBSYSTEM=typec\0";
	m = uevent_classify(typec_ev, sizeof(typec_ev));
	EXPECT(m.relevant && !m.refresh_udc, "typec uevent");

	const char net_ev[] = "add@/devices/net/usb0\0SUBSYSTEM=net\0INTERFACE=usb0\0";
	m = uevent_classify(net_ev, sizeof(net_ev));
	EXPECT(m.relevant && !m.refresh_udc, "net uevent");

	const char drm_ev[] = "change@/devices/drm/card0\0SUBSYSTEM=drm\0";
	m = uevent_classify(drm_ev, sizeof(drm_ev));
	EXPECT(!m.relevant && !m.refresh_udc, "drm uevent ignored");

	const char input_ev[] = "add@/devices/input/event0\0SUBSYSTEM=input\0";
	m = uevent_classify(input_ev, sizeof(input_ev));
	EXPECT(!m.relevant && !m.refresh_udc, "input uevent ignored");

	m = uevent_classify("", 0);
	EXPECT(!m.relevant && !m.refresh_udc, "empty uevent ignored");
}

static size_t build_rtm_link(char *buf, size_t cap, uint16_t type, int ifindex, const char *ifname)
{
	struct nlmsghdr *nlh = (struct nlmsghdr *)buf;
	struct ifinfomsg *ifi;
	size_t len = NLMSG_LENGTH(sizeof(*ifi));

	memset(buf, 0, cap);
	nlh->nlmsg_type = type;
	ifi = (struct ifinfomsg *)NLMSG_DATA(nlh);
	ifi->ifi_index = ifindex;

	if (ifname) {
		size_t name_len = strlen(ifname) + 1;
		size_t rta_len = RTA_LENGTH(name_len);
		struct rtattr *rta = (struct rtattr *)((char *)nlh + NLMSG_ALIGN(len));

		rta->rta_type = IFLA_IFNAME;
		rta->rta_len = (unsigned short)rta_len;
		memcpy(RTA_DATA(rta), ifname, name_len);
		len = NLMSG_ALIGN(len) + RTA_ALIGN(rta_len);
	}

	nlh->nlmsg_len = (uint32_t)len;
	return len;
}

static void test_rtnetlink(void)
{
	char msg[256];
	unsigned int cached = 0;
	size_t len;

	len = build_rtm_link(msg, sizeof(msg), RTM_NEWLINK, 3, "wlan0");
	EXPECT(!rtnetlink_mentions_usb0(msg, len, &cached), "wlan0 ignored");
	EXPECT(cached == 0, "wlan0 does not set cache");

	len = build_rtm_link(msg, sizeof(msg), RTM_NEWLINK, 7, "usb0");
	EXPECT(rtnetlink_mentions_usb0(msg, len, &cached), "usb0 matched");
	EXPECT(cached == 7, "usb0 cached ifindex");

	/* Match by cached ifindex even without IFLA_IFNAME. */
	len = build_rtm_link(msg, sizeof(msg), RTM_NEWLINK, 7, NULL);
	EXPECT(rtnetlink_mentions_usb0(msg, len, &cached), "usb0 matched by ifindex");

	/* Unrelated interface does not disturb cached ifindex. */
	len = build_rtm_link(msg, sizeof(msg), RTM_NEWLINK, 4, "rmnet0");
	EXPECT(!rtnetlink_mentions_usb0(msg, len, &cached), "rmnet0 ignored");
	EXPECT(cached == 7, "usb0 cached ifindex preserved");

	/* DELLINK clears cached ifindex. */
	len = build_rtm_link(msg, sizeof(msg), RTM_DELLINK, 7, "usb0");
	EXPECT(rtnetlink_mentions_usb0(msg, len, &cached), "usb0 dellink matched");
	EXPECT(cached == 0, "usb0 dellink clears cache");

	len = build_rtm_link(msg, sizeof(msg), RTM_NEWLINK, 7, "wlan1");
	EXPECT(!rtnetlink_mentions_usb0(msg, len, &cached), "reused ifindex for wlan1 ignored");
}

struct mock_inhibitor {
	int next_fd;
	int fail_next;
	int acquire_calls;
	int release_calls;
	int last_released_fd;
};

static int mock_acquire(void *ctx)
{
	struct mock_inhibitor *m = ctx;
	m->acquire_calls++;
	if (m->fail_next > 0) {
		m->fail_next--;
		return -EAGAIN;
	}
	return m->next_fd++;
}

static void mock_release(void *ctx, int fd)
{
	struct mock_inhibitor *m = ctx;
	m->release_calls++;
	m->last_released_fd = fd;
}

static void test_state_machine(void)
{
	struct mock_inhibitor mock = { .next_fd = 100, .last_released_fd = -1 };
	const struct inhibitor_ops ops = {
		.acquire = mock_acquire,
		.release = mock_release,
	};
	struct inhibitor_state st;

	inhibitor_init(&st, &ops, &mock);

	/* Startup inactive: no-op, zero retry timer. */
	EXPECT(inhibitor_reconcile(&st, false) == INHIBITOR_NOOP, "init inactive");
	EXPECT(mock.acquire_calls == 0 && st.fd == -1, "no acquire on inactive");
	EXPECT(inhibitor_next_retry_ms(&st) == 0, "idle has zero retry timer");

	/* USB host connects -> acquire once. */
	EXPECT(inhibitor_reconcile(&st, true) == INHIBITOR_ACQUIRED, "connect acquires");
	EXPECT(mock.acquire_calls == 1 && st.fd == 100, "fd 100 held");
	EXPECT(inhibitor_next_retry_ms(&st) == 0, "held has zero retry timer");

	/* Duplicate event while active -> no-op. */
	EXPECT(inhibitor_reconcile(&st, true) == INHIBITOR_NOOP, "duplicate active noop");
	EXPECT(mock.acquire_calls == 1 && st.fd == 100, "still fd 100");

	/* USB unplug -> release immediately. */
	EXPECT(inhibitor_reconcile(&st, false) == INHIBITOR_RELEASED, "disconnect releases");
	EXPECT(mock.release_calls == 1 && mock.last_released_fd == 100 && st.fd == -1,
	       "fd 100 released");

	/* Duplicate inactive -> no-op. */
	EXPECT(inhibitor_reconcile(&st, false) == INHIBITOR_NOOP, "duplicate inactive noop");
	EXPECT(mock.release_calls == 1, "no extra release");

	/* Transient acquire failure -> exponential backoff capped at 10s. */
	mock.fail_next = 6;
	EXPECT(inhibitor_reconcile(&st, true) == INHIBITOR_RETRY, "retry 1");
	EXPECT(inhibitor_next_retry_ms(&st) == 500, "backoff 500");
	EXPECT(inhibitor_reconcile(&st, true) == INHIBITOR_RETRY, "retry 2");
	EXPECT(inhibitor_next_retry_ms(&st) == 1000, "backoff 1000");
	EXPECT(inhibitor_reconcile(&st, true) == INHIBITOR_RETRY, "retry 3");
	EXPECT(inhibitor_next_retry_ms(&st) == 2000, "backoff 2000");
	EXPECT(inhibitor_reconcile(&st, true) == INHIBITOR_RETRY, "retry 4");
	EXPECT(inhibitor_next_retry_ms(&st) == 4000, "backoff 4000");
	EXPECT(inhibitor_reconcile(&st, true) == INHIBITOR_RETRY, "retry 5");
	EXPECT(inhibitor_next_retry_ms(&st) == 8000, "backoff 8000");
	EXPECT(inhibitor_reconcile(&st, true) == INHIBITOR_RETRY, "retry 6");
	EXPECT(inhibitor_next_retry_ms(&st) == 10000, "backoff cap 10000");

	/* Retry succeeds -> clears retry timer. */
	EXPECT(inhibitor_reconcile(&st, true) == INHIBITOR_ACQUIRED, "retry succeeds");
	EXPECT(st.fd == 101 && inhibitor_next_retry_ms(&st) == 0, "fd 101 held, no timer");

	/* logind restarts directly (new owner replaces old) while USB active. */
	EXPECT(inhibitor_on_logind_appeared(&st, true) == INHIBITOR_ACQUIRED,
	       "logind restart re-acquires");
	EXPECT(mock.last_released_fd == 101 && st.fd == 102, "old fd 101 closed, fd 102 held");

	/* logind stops then starts while USB active. */
	EXPECT(inhibitor_on_logind_lost(&st), "logind lost closes fd");
	EXPECT(mock.last_released_fd == 102 && st.fd == -1, "fd 102 closed on logind stop");
	EXPECT(inhibitor_next_retry_ms(&st) == 0, "no spin while logind stopped");
	EXPECT(inhibitor_on_logind_appeared(&st, true) == INHIBITOR_ACQUIRED,
	       "logind start re-acquires");
	EXPECT(st.fd == 103, "fd 103 held after logind start");

	/* logind restarts after USB was unplugged -> stays uninhibited. */
	EXPECT(inhibitor_on_logind_appeared(&st, false) == INHIBITOR_NOOP,
	       "logind restart while inactive stays uninhibited");
	EXPECT(mock.last_released_fd == 103 && st.fd == -1, "fd 103 closed");

	/* Unplug cancels pending retry. */
	mock.fail_next = 1;
	EXPECT(inhibitor_reconcile(&st, true) == INHIBITOR_RETRY, "pending retry");
	EXPECT(inhibitor_next_retry_ms(&st) == 500, "retry scheduled");
	EXPECT(inhibitor_reconcile(&st, false) == INHIBITOR_NOOP, "unplug cancels retry");
	EXPECT(inhibitor_next_retry_ms(&st) == 0, "retry cleared on unplug");

	/* Clean shutdown while inhibited releases fd. */
	EXPECT(inhibitor_reconcile(&st, true) == INHIBITOR_ACQUIRED, "acquire before shutdown");
	EXPECT(st.fd == 104, "fd 104 held");
	EXPECT(inhibitor_shutdown(&st), "shutdown releases fd");
	EXPECT(mock.last_released_fd == 104 && st.fd == -1, "fd 104 closed on shutdown");
	EXPECT(!inhibitor_shutdown(&st), "second shutdown is no-op");
}

int main(void)
{
	test_parsers();
	test_sysfs_detection();
	test_uevent_classify();
	test_rtnetlink();
	test_state_machine();

	if (failures == 0) {
		puts("usb-sleep-inhibit unit tests: all passed");
		return 0;
	}
	fprintf(stderr, "usb-sleep-inhibit unit tests: %d failure(s)\n", failures);
	return 1;
}
