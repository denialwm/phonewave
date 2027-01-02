/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* TEE backend interface for the shared Goodix GF3626 (Milan) fingerprint
 * worker (gf3626-worker.c). One backend is linked into each worker binary:
 * gf3626-beanpod.c for Microtrust Beanpod iSEE (/dev/tee0), gf3626-qsee.c
 * for legacy Qualcomm QSEECOM (/dev/qseecom_app). */
#ifndef GF3626_TEE_H
#define GF3626_TEE_H

#include <stdbool.h>
#include <stdint.h>
#include "gf3626-packets.h"

struct gf3626_tee;

struct gf3626_irq_event {
	bool finger_down;
	bool finger_up;
	bool reset_needed;
	enum gf_verify_outcome verify_outcome;
	uint32_t gid;
	uint32_t fid;
	bool save_update;
	bool enroll_sample;
	bool enroll_completed;
	uint32_t enroll_code;
	uint32_t enroll_remaining;
	uint32_t enroll_total;
	uint32_t status;
};

struct gf3626_tee_ops {
	const char *worker_name;
	const char *ready_status;
	bool require_firmware_arg;
	/* Keep the sensor armed in s2idle instead of cancelling on suspend. */
	bool keep_armed_in_suspend;
	/* Poll the TA actively during a touch burst (e.g. QSEE goodixfp). */
	bool active_polling;
	int active_poll_ms;
	int burst_tail_ms;
	int finger_up_tail_ms;
	/* Wait for a non-matched finger to lift before cleaning up. */
	bool wait_finger_up_after_verify;

	int (*open)(struct gf3626_tee **out, const char *firmware, bool resident);
	void (*close)(struct gf3626_tee *t);
	int (*fp_fd)(struct gf3626_tee *t);
	bool (*is_broken)(const struct gf3626_tee *t);
	int (*ensure_init)(struct gf3626_tee *t);
	void (*power_off)(struct gf3626_tee *t);
	void (*drain_irq)(struct gf3626_tee *t);
	int (*irq_level)(struct gf3626_tee *t);

	int (*enumerate)(struct gf3626_tee *t,
			 uint32_t fids[GF_MAX_TEMPLATES], uint32_t *count);
	int (*remove)(struct gf3626_tee *t, uint32_t fid);

	bool (*verify_need_release)(const struct gf3626_tee *t);
	void (*verify_mark_release)(struct gf3626_tee *t, bool needed);
	int (*verify_begin)(struct gf3626_tee *t);
	int (*verify_poll)(struct gf3626_tee *t, bool touch_down,
			   bool helper_capturing, struct gf3626_irq_event *ev);
	void (*verify_on_exit)(struct gf3626_tee *t,
			       enum gf_verify_outcome outcome,
			       bool touch_down, bool timeout_exit);

	int (*pre_enroll)(struct gf3626_tee *t, uint64_t *challenge);
	int (*enroll_start)(struct gf3626_tee *t, const uint8_t hat[GF_HAT_SIZE]);
	int (*enroll_round_begin)(struct gf3626_tee *t);
	int (*enroll_poll)(struct gf3626_tee *t, struct gf3626_irq_event *ev);
	bool (*enroll_latched)(const struct gf3626_tee *t);
	void (*enroll_finish)(struct gf3626_tee *t, bool ok);

	int (*save_template)(struct gf3626_tee *t, uint32_t gid, uint32_t fid,
			     bool enroll);
	int (*cancel)(struct gf3626_tee *t);
	int (*poll_finger_up)(struct gf3626_tee *t, bool *finger_up);
};

/* Provided by the linked TEE backend (gf3626-beanpod.c or gf3626-qsee.c). */
extern const struct gf3626_tee_ops gf3626_tee_backend;

#endif /* GF3626_TEE_H */
