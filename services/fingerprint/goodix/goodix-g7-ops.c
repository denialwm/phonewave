/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* The worker's operations for Goodix's optical G7 (Delmar) trusted app
 * (`goodixfp`), as in the Realme GT2 Pro (ferrari): the same interface as
 * goodix-worker-ops.c and goodix-sz-ops.c, with this app's packets.
 *
 * Mapped from the stock `libgf_hal_G7.so`:
 *   - 48-byte (0x30) header: {0, target, command, status, ...}; payload at 0x30.
 *   - Targets: 1000 (FingerprintCore), 1001 (DelmarAlgo), 1002 (DelmarSensor).
 *   - Synchronous optical capture under the lit circle: captureImage (1002/3)
 *     followed by readImage (1002/101), then normalEnrollImage (1001/1) or
 *     normalAuthImage (1001/2). */
#define _GNU_SOURCE
#include "goodix-worker-ops.h"
#include <errno.h>
#include <fcntl.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

/* Where this app keeps the template group: the template store's root. */
#define G7_GROUP_PATH "/data/vendor/goodix"
/* SensorDetector::detectSensor retries on 0x458 (1112). */
#define G7_ERR_RETRY_DETECT 1112
/* DelmarAlgo::enrollEnd treats 0x430 (1072) as success. */
#define G7_ERR_ENROLL_END_OK 1072
/* DelmarHalUtils::calculateCircleSensorPriority: 1-based sensor ID bitmask for
 * a single-sensor G7 module, required by captureImage/readImage/normalEnroll/Auth. */
#define G7_SINGLE_SENSOR_IDS 1ull

static void clear(void *data, size_t size)
{
    volatile uint8_t *p = data;
    while (size--) *p++ = 0;
}

/* Resolve the TA panel ID at init_cmd + 0x550 strictly from sensor.conf's
 * Project= (explicit numeric panel ID or stock CustomizedSensor panel name).
 * Never hardcode device-tree or local-file model fallbacks in the worker. */
static int panel_id_from_name(const char *project, uint32_t *panel_id)
{
    if (!project || !*project) return -EINVAL;
    char *end = NULL;
    errno = 0;
    unsigned long num = strtoul(project, &end, 0);
    if (!errno && end && end != project && *end == '\0' && num <= 0xffu) {
        *panel_id = (uint32_t)num;
        return 0;
    }
    if (!strcmp(project, "AD097_SAMSUNG")) { *panel_id = 0u; return 0; }
    if (!strcmp(project, "BD187_SAMSUNG")) { *panel_id = 2u; return 0; }
    if (!strcmp(project, "CC151_SAMSUNG")) { *panel_id = 3u; return 0; }
    if (!strcmp(project, "CC161_SAMSUNG")) { *panel_id = 4u; return 0; }
    if (!strcmp(project, "DD306_SAMSUNG")) { *panel_id = 5u; return 0; }
    if (!strcmp(project, "AE009_SAMSUNG")) { *panel_id = 6u; return 0; }
    if (!strcmp(project, "AE009_BOE"))     { *panel_id = 7u; return 0; }
    if (!strcmp(project, "AD119_SAMSUNG")) { *panel_id = 8u; return 0; }
    if (!strcmp(project, "RA352_SAMSUNG")) { *panel_id = 9u; return 0; }
    if (!strcmp(project, "AA262_SDC"))     { *panel_id = 0x0cu; return 0; }
    if (!strcmp(project, "FERRIRA_SDC"))   { *panel_id = 0x0du; return 0; }
    if (!strcmp(project, "AA437_SDC"))     { *panel_id = 0x0eu; return 0; }
    if (!strcmp(project, "AA439_SDC"))     { *panel_id = 0x0fu; return 0; }
    return -EINVAL;
}

static int resolve_panel_id(const char *project, uint32_t *panel_id)
{
    return panel_id_from_name(project, panel_id);
}

int goodix_wire_valid(const uint32_t *p, size_t size)
{
    if (size < 48 || size % 4 || p[0] || p[3]) return 0;
    if (p[1] == 1000) {
        switch (p[2]) {
        case 0: return size == 0x1b8;
        case 1: return size == 0xc8;
        case 2: case 9: return size == 0xb8;
        case 3: return size == 0x100;
        case 4: case 8: return size == 0x30;
        case 6: return size == 0x110;
        case 7: return size == 0x108;
        case 10: return size == 0x1b0;
        case 12: return size == 0x150;
        default: return 0;
        }
    }
    if (p[1] == 1001) {
        switch (p[2]) {
        case 0: case 103: case 108: return size == 0xc0;
        case 1: return size == 0x200;
        case 2: return size == 0x240;
        default: return 0;
        }
    }
    if (p[1] == 1002) {
        switch (p[2]) {
        case 1: return size == 0xc0;
        case 2: return size == 0x668;
        case 3: return size == 0x168;
        case 5: case 9: return size == 0xb8;
        case 8: return size == 0x30;
        case 101: return size == 0x200;
        default: return 0;
        }
    }
    return 0;
}

static int send_packet(struct goodix_worker *w, uint32_t *p, size_t size)
{
    if (!goodix_wire_valid(p, size)) return -EPROTO;
    int ret = w->exchange(w->context, p, size);
    if (!ret && p[1] == 1002 && p[2] == 8) w->sleeping = true;
    if (!ret && p[1] == 1002 && p[2] == 9) w->sleeping = false;
    return ret;
}

static int simple(struct goodix_worker *w, uint32_t target, uint32_t command)
{
    uint32_t packet[0x30 / 4] = {0, target, command};
    return send_packet(w, packet, sizeof(packet));
}

int goodix_worker_sleep(struct goodix_worker *w)
{
    return w->sleeping ? 0 : simple(w, 1002, 8);
}

static int wake(struct goodix_worker *w)
{
    if (!w->sleeping) return 0;
    uint32_t packet[0xb8 / 4] = {0, 1002, 9};
    return send_packet(w, packet, sizeof(packet));
}

int goodix_worker_prepare(struct goodix_worker *w)
{
    /* Stock order: wake, detectSensor (with 0x458 retry), DelmarSensor::init
     * (0x668 bytes, panel ID at +0x550), DelmarAlgo::init (0xc0 bytes), sleep. */
    w->sleeping = true;
    w->base_blocked = false;
    int ret = wake(w);
    uint32_t detect[0xc0 / 4];
    for (unsigned attempt = 0; !ret && attempt < 3; attempt++) {
        memset(detect, 0, sizeof(detect));
        detect[1] = 1002;
        detect[2] = 1;
        memcpy((uint8_t *)detect + 0x40, "normal", sizeof("normal"));
        ret = send_packet(w, detect, sizeof(detect));
        if (ret != G7_ERR_RETRY_DETECT || attempt == 2) break;
        ret = 0;
    }
    /* 16-byte gf_sensor_info at +0x30..+0x3f: all zeros means no sensor. */
    if (!ret && !(detect[12] | detect[13] | detect[14] | detect[15])) ret = -ENODEV;
    clear(detect, sizeof(detect));

    uint32_t panel_id = 0;
    if (!ret) ret = resolve_panel_id(w->project, &panel_id);
    uint32_t sensor[0x668 / 4] = {0, 1002, 2};
    sensor[0x550 / 4] = panel_id;
    if (!ret) ret = send_packet(w, sensor, sizeof(sensor));
    clear(sensor, sizeof(sensor));

    uint32_t algorithm[0xc0 / 4] = {0, 1001, 0};
    if (!ret) ret = send_packet(w, algorithm, sizeof(algorithm));
    if (!ret) w->calibration_state = 1;
    clear(algorithm, sizeof(algorithm));

    if (!ret) ret = goodix_worker_sleep(w);
    w->initialized = !ret;
    return ret;
}

static bool contains(const uint32_t *ids, uint32_t count, uint32_t id)
{
    for (uint32_t i = 0; i < count; i++) if (ids[i] == id) return true;
    return false;
}

int goodix_worker_database(struct goodix_worker *w)
{
    /* FingerprintCore::setActiveGroup: 1000/0, 0x1b8 bytes, gid at +0x30,
     * store path at +0x34. */
    uint32_t group[0x1b8 / 4] = {0, 1000, 0};
    group[0x30 / 4] = GOODIX_NATIVE_GROUP;
    memcpy((uint8_t *)group + 0x34, G7_GROUP_PATH, sizeof(G7_GROUP_PATH));
    int ret = send_packet(w, group, sizeof(group));
    clear(group, sizeof(group));

    /* FingerprintCore::enumerate: 1000/7, 0x108 bytes; count at +0x30,
     * up to ten group IDs at +0x34 and template IDs at +0x5c. */
    uint32_t list[0x108 / 4] = {0, 1000, 7};
    if (!ret) ret = send_packet(w, list, sizeof(list));
    if (!ret && list[0x30 / 4] > GOODIX_MAX_PRINTS) ret = -EPROTO;
    uint32_t ids[GOODIX_MAX_PRINTS] = {0};
    if (!ret) {
        for (uint32_t i = 0; i < list[0x30 / 4]; i++) {
            uint32_t gid = list[0x34 / 4 + i], id = list[0x5c / 4 + i];
            if (gid != GOODIX_NATIVE_GROUP || !id || contains(ids, i, id)) {
                ret = -EPROTO;
                break;
            }
            ids[i] = id;
        }
    }
    if (!ret) {
        w->count = list[0x30 / 4];
        memcpy(w->ids, ids, sizeof(ids));
    }
    w->loaded = !ret;
    clear(list, sizeof(list));
    return ret;
}

/* DelmarSensor::captureImage (1002/3, 0x168 bytes, u64 sensor_ids at +0xc0)
 * followed by DelmarSensor::readImage (1002/101, 0x200 bytes, u64 sensor_ids
 * at +0x30) for enrollment (mode 1) or verification (mode 2). */
static int sensor_capture(struct goodix_worker *w, uint32_t mode)
{
    int ret = wake(w);
    uint64_t sensor_ids = G7_SINGLE_SENSOR_IDS;
    uint32_t capture[0x168 / 4] = {0, 1002, 3};
    capture[0x30 / 4] = 0;
    capture[0x34 / 4] = mode;
    memcpy((uint8_t *)capture + 0xc0, &sensor_ids, sizeof(sensor_ids));
    if (!ret) ret = send_packet(w, capture, sizeof(capture));
    clear(capture, sizeof(capture));
    if (!ret) {
        uint32_t read_img[0x200 / 4] = {0, 1002, 101};
        memcpy((uint8_t *)read_img + 0x30, &sensor_ids, sizeof(sensor_ids));
        ret = send_packet(w, read_img, sizeof(read_img));
        clear(read_img, sizeof(read_img));
    }
    return ret;
}

/* Optical capture is synchronous; an unexpected IRQ is acknowledged via
 * DelmarSensor::getIrqEventType (1002/5, 0xb8 bytes) so the line releases. */
int goodix_worker_irq(struct goodix_worker *w)
{
    bool restore_sleep = w->sleeping && !w->active;
    int ret = wake(w);
    uint32_t query[0xb8 / 4] = {0, 1002, 5};
    if (!ret) ret = send_packet(w, query, sizeof(query));
    if (!ret) fprintf(stderr, "Goodix G7 interrupt type %d\n", (int32_t)query[0x30 / 4]);
    int parked = restore_sleep ? goodix_worker_sleep(w) : 0;
    return ret ? ret : parked;
}

static int control(struct goodix_worker *w, const char *expected, bool restable)
{
    char input[16];
    int ret = w->control(w->context, input, sizeof(input), 120000);
    if (ret) return ret;
    if (restable && !strcmp(input, "rest")) w->resting = true;
    return strcmp(input, expected) ? -ECANCELED : 0;
}

static int record(struct goodix_worker *w, const char *message)
{
    return fprintf(w->records, "%s\n", message) < 0 || fflush(w->records) ? -EPIPE : 0;
}

/* FingerprintCore::preEnroll (1000/2, 0xb8 bytes, challenge u64 at +0x30),
 * Gatekeeper HAT acquisition, then FingerprintCore::enroll (1000/3, 0x100
 * bytes, gid at +0x30, 0 at +0x34, 69-byte HAT at +0x35). */
static int enroll_begin(struct goodix_worker *w, bool *challenged)
{
    uint32_t challenge[0xb8 / 4] = {0, 1000, 2};
    int ret = send_packet(w, challenge, sizeof(challenge));
    uint64_t value = 0;
    memcpy(&value, (uint8_t *)challenge + 0x30, 8);
    clear(challenge, sizeof(challenge));
    if (ret || !value) return ret ? ret : -EPROTO;
    *challenged = true;

    uint8_t token[GOODIX_HAT_SIZE] = {0};
    if (w->authorize) ret = w->authorize(w->context, value, token);
    else {
        if (fprintf(w->records, "UFW1 challenge %llu\n", (unsigned long long)value) < 0 ||
            fflush(w->records))
            return -EPIPE;
        ret = w->hat ? w->hat(w->context, token) : -ENOKEY;
    }

    uint32_t start[0x100 / 4] = {0, 1000, 3};
    start[0x30 / 4] = GOODIX_NATIVE_GROUP;
    if (!ret) {
        ((uint8_t *)start)[0x34] = 0;
        memcpy((uint8_t *)start + 0x35, token, sizeof(token));
        ret = send_packet(w, start, sizeof(start));
    }
    clear(token, sizeof(token));
    clear(start, sizeof(start));
    return ret;
}

/* Authorization errors that cannot be resolved by another touch. */
static bool enrollment_fatal(int status)
{
    return status == 1058 || status == 1059 || status == 1142 || status == 1182;
}

/* GF_DELMAR_CMD_ALGO_FINISH_ENROLL (1001/103, 0xc0 bytes):
 * On G7 (g_algo_config[+0x15e] == 2), normalEnrollImage rewrites remaining
 * from 0 back to 1 and sets reply[+0x158] = 1 when the template reaches its
 * final sample. Stock DelmarFingerprintCore::onAfterEnrollAlgo then invokes
 * 1001/103 with gid at +0x30, fid at +0x34, and non-zero remaining at +0x38
 * so the TA calls gf_fingerlist_add_finger and commits the new finger. */
static int finish_enroll(struct goodix_worker *w, uint32_t gid, uint32_t id, uint16_t left)
{
    uint32_t packet[0xc0 / 4] = {0, 1001, 103};
    uint16_t samples = left ? left : 1u;
    packet[0x30 / 4] = gid;
    packet[0x34 / 4] = id;
    memcpy((uint8_t *)packet + 0x38, &samples, sizeof(samples));
    int ret = send_packet(w, packet, sizeof(packet));
    clear(packet, sizeof(packet));
    return ret;
}

/* DelmarAlgo::normalEnrollImage (1001/1, 0x200 bytes):
 * req has u64 sensor_ids at +0xc0 and u8 reset flag at +0xc8;
 * reply has gid at +0x30, fid at +0x34, remaining samples u16 at +0x3c,
 * and finish-enroll flag u8 at +0x158. */
static int add_image(struct goodix_worker *w, uint32_t *remaining, uint32_t *id)
{
    uint64_t sensor_ids = G7_SINGLE_SENSOR_IDS;
    uint32_t packet[0x200 / 4] = {0, 1001, 1};
    memcpy((uint8_t *)packet + 0xc0, &sensor_ids, sizeof(sensor_ids));
    ((uint8_t *)packet)[0xc8] = 1u;
    int ret = send_packet(w, packet, sizeof(packet));
    uint32_t gid = 0, fid = 0;
    uint16_t left = 0;
    uint8_t finish_ready = 0;
    if (!ret) {
        gid = packet[0x30 / 4];
        fid = packet[0x34 / 4];
        memcpy(&left, (uint8_t *)packet + 0x3c, 2);
        finish_ready = ((uint8_t *)packet)[0x158];
        if (gid != GOODIX_NATIVE_GROUP || left > 100 || !fid) ret = -EPROTO;
    }
    clear(packet, sizeof(packet));
    if (!ret) {
        fprintf(stderr, "Goodix G7 enroll sample remaining=%u finish=%u\n",
                (unsigned)left, (unsigned)finish_ready);
        if (finish_ready) {
            ret = finish_enroll(w, gid, fid, left);
            if (!ret) {
                *remaining = 0;
                *id = fid;
            }
        } else {
            *remaining = left;
            *id = fid;
        }
    }
    return ret;
}

/* DelmarAlgo::enrollEnd (1001/108, 0xc0 bytes): treats 0x430 (1072) as OK. */
static int enroll_end(struct goodix_worker *w, uint32_t id)
{
    uint32_t packet[0xc0 / 4] = {0, 1001, 108};
    packet[0x30 / 4] = GOODIX_NATIVE_GROUP;
    packet[0x34 / 4] = id;
    int ret = send_packet(w, packet, sizeof(packet));
    clear(packet, sizeof(packet));
    return ret == G7_ERR_ENROLL_END_OK ? 0 : ret;
}

/* Context carried from normalAuthImage (1001/2) into splitPostAuthFlow (1000/12). */
struct g7_post_auth {
    bool valid;
    uint32_t auth_id;
    uint32_t study_param;
    uint32_t gid;
    uint32_t fid;
};

/* Stock DelmarFingerprintCore::needRetryByResult + optical settle errors
 * where re-taking under the still-lit HBM circle recovers initial finger-down
 * or shifted-angle misses. */
static bool verify_retryable(int status)
{
    switch (status) {
    case 1008: /* GF_ERROR_NOT_MATCH (often initial finger-down blur/angle) */
    case 1011:
    case 1013:
    case 1014:
    case 1104:
    case 1112:
    case 1136: /* 0x470 */
    case 1137: /* 0x471 */
    case 1147: /* 0x47b */
    case 1164: /* 0x48c */
        return true;
    default:
        return false;
    }
}

/* DelmarFingerprintCore::splitPostAuthFlow (1000/12, 0x150 bytes):
 * feeds a matched capture into the TA's self-learning algorithm (step=3) so
 * templates gradually adapt to different finger angles and skin conditions.
 * When reply[+0x40] is non-zero, persist via saveTemplates (1000/9). */
static void post_auth_study(struct goodix_worker *w, const struct g7_post_auth *p)
{
    if (!p || !p->valid) return;
    uint32_t packet[0x150 / 4] = {0, 1000, 12};
    packet[0x30 / 4] = p->auth_id;
    packet[0x34 / 4] = p->study_param;
    packet[0x38 / 4] = p->gid;
    packet[0x3c / 4] = p->fid;
    ((uint8_t *)packet)[0xc8] = 3u;
    ((uint8_t *)packet)[0xc9] = 0u;
    int ret = send_packet(w, packet, sizeof(packet));
    uint8_t updated = !ret ? ((uint8_t *)packet)[0x40] : 0u;
    clear(packet, sizeof(packet));
    fprintf(stderr, "Goodix G7 post-auth study fid=%u ret=%d updated=%u\n",
            p->fid, ret, (unsigned)updated);
    if (!ret && updated) {
        uint32_t save[0xb8 / 4] = {0, 1000, 9};
        save[0x30 / 4] = p->gid;
        save[0x34 / 4] = p->fid;
        int sret = send_packet(w, save, sizeof(save));
        clear(save, sizeof(save));
        fprintf(stderr, "Goodix G7 post-auth save fid=%u ret=%d\n", p->fid, sret);
    }
}

/* DelmarAlgo::normalAuthImage (1001/2, 0x240 bytes):
 * req has u64 sensor_ids at +0x120 and u8 flag at +0x128;
 * match reply has auth_id at +0x30, study_param at +0x3c, gid at +0x40,
 * fid at +0x44, returned HAT at +0x50. */
static int compare(struct goodix_worker *w, uint32_t *id, uint32_t *code,
                   int *raw_status, struct g7_post_auth *post)
{
    uint64_t sensor_ids = G7_SINGLE_SENSOR_IDS;
    uint32_t packet[0x240 / 4] = {0, 1001, 2};
    memcpy((uint8_t *)packet + 0x120, &sensor_ids, sizeof(sensor_ids));
    ((uint8_t *)packet)[0x128] = 1u;
    if (post) memset(post, 0, sizeof(*post));
    int ret = send_packet(w, packet, sizeof(packet));
    if (raw_status) *raw_status = ret;
    if (ret == 1008) { *id = 0; *code = 1; ret = 0; }
    else if (ret == 1011 || ret == 1013 || ret == 1014 || ret == 1104 ||
             ret == 1112 || ret == 1136 || ret == 1137 || ret == 1147 ||
             ret == 1164) {
        *id = 0; *code = 3; ret = 0;
    } else if (!ret) {
        uint32_t gid = packet[0x40 / 4];
        uint32_t fid = packet[0x44 / 4];
        if (gid != GOODIX_NATIVE_GROUP || !contains(w->ids, w->count, fid)) ret = -EPROTO;
        else {
            *id = fid;
            *code = 0;
            if (post) {
                post->valid = true;
                post->auth_id = packet[0x30 / 4];
                post->study_param = packet[0x3c / 4];
                post->gid = gid;
                post->fid = fid;
            }
        }
    }
    clear(packet, sizeof(packet)); /* Includes the returned authentication token. */
    return ret;
}

int goodix_worker_operate(struct goodix_worker *w, const char *operation, uint32_t identifier)
{
    w->identifier = w->code = w->total = w->attempt = 0;
    w->resting = false;
    int ret = w->loaded && !strcmp(operation, "verify") ? 0 : goodix_worker_database(w);
    if (ret || !strcmp(operation, "list")) return ret;

    if (!strcmp(operation, "delete")) {
        if (!identifier || !contains(w->ids, w->count, identifier)) return -ENOENT;
        uint32_t old = w->count;
        uint32_t remove[0x110 / 4] = {0, 1000, 6};
        remove[0x30 / 4] = GOODIX_NATIVE_GROUP;
        remove[0x34 / 4] = identifier;
        ret = send_packet(w, remove, sizeof(remove));
        clear(remove, sizeof(remove));
        if (!ret) ret = goodix_worker_database(w);
        if (!ret && (w->count + 1 != old || contains(w->ids, w->count, identifier))) ret = -EPROTO;
        return ret;
    }

    bool enroll = !strcmp(operation, "enroll"), check = !strcmp(operation, "check-enroll");
    bool verify = !strcmp(operation, "verify"), challenged = false, active = false;
    if (!enroll && !check && !verify) return -EINVAL;
    if ((enroll && w->count >= GOODIX_MAX_PRINTS) || (verify && !w->count)) return -ENODATA;
    uint32_t old_ids[GOODIX_MAX_PRINTS];
    memcpy(old_ids, w->ids, sizeof(old_ids));
    uint32_t old_count = w->count;

    if (enroll || check) {
        ret = enroll_begin(w, &challenged);
        active = !ret;
        if (ret || check) goto cleanup;
    } else {
        /* FingerprintCore::authenticate: 1000/1, 0xc8 bytes, gid at +0x30. */
        uint32_t session[0xc8 / 4] = {0, 1000, 1};
        session[0x30 / 4] = GOODIX_NATIVE_GROUP;
        ret = send_packet(w, session, sizeof(session));
        clear(session, sizeof(session));
        active = !ret;
        if (ret) goto cleanup;
        /* Overlap sensor wakeup (1002/9) with panel HBM illumination settle so
         * captureImage starts immediately when "capture" arrives. cleanup:
         * always returns the sensor to sleep (1002/8) on cancel or exit. */
        ret = wake(w);
        if (ret) goto cleanup;
    }

    w->active = active;
    ret = record(w, "UFW1 prepared");
    uint32_t last_remaining = 100;
    for (unsigned attempt = 0; !ret && attempt < 100; attempt++) {
        w->waiting = true;
        ret = control(w, "capture", verify);
        w->waiting = false;
        if (ret) break;
        uint32_t remaining = last_remaining, id = 0, code = 3;
        struct g7_post_auth post = {0};
        ret = sensor_capture(w, enroll ? 1u : 2u);
        if (!ret && enroll) {
            /* Keep HBM and the optical spot lit across settle re-takes; emit
             * UFW1 captured only after no further sensor_capture() will run. */
            for (unsigned take = 0;; take++) {
                ret = add_image(w, &remaining, &id);
                if ((ret != 1011 && ret != 1013 && ret != 1104) || take == 2) break;
                int again = sensor_capture(w, 1u);
                fprintf(stderr, "Goodix G7 enrollment image %d taken again: %d\n", ret, again);
                if (again) break;
            }
            if (!ret) code = 0;
            else if (ret > 0 && !enrollment_fatal(ret)) ret = 0;
            if (!ret) ret = record(w, "UFW1 captured");
        } else if (!ret) {
            /* Keep HBM illumination lit across up to two quick settle re-takes
             * when initial finger-down or shifted-angle capture returns 1008 or
             * a transient optical image error. */
            for (unsigned take = 0;; take++) {
                int raw_status = 0;
                ret = compare(w, &id, &code, &raw_status, &post);
                if (ret || !code || !verify_retryable(raw_status) || take == 2) break;
                int again = sensor_capture(w, 2u);
                fprintf(stderr, "Goodix G7 verify image %d taken again: %d\n",
                        raw_status, again);
                if (again) break;
            }
            if (!ret) ret = record(w, "UFW1 captured");
        }
        if (ret || remaining > last_remaining) { if (!ret) ret = -EPROTO; break; }
        if (enroll && !code && !w->total) w->total = remaining + 1;
        if (fprintf(w->records, "UFW1 sample %u %u %u %u\n", code, remaining, id, w->total) < 0 ||
            fflush(w->records)) {
            ret = -EPIPE;
            break;
        }
        ret = control(w, "finish", verify && code);
        if (ret) break;
        if (!enroll) {
            w->code = code;
            w->identifier = id;
            if (!code && post.valid) post_auth_study(w, &post);
            break;
        }
        if (!code && !remaining) {
            if (!id || contains(old_ids, old_count, id)) { ret = -EPROTO; break; }
            ret = enroll_end(w, id);
            if (!ret) {
                uint32_t save[0xb8 / 4] = {0, 1000, 9};
                save[0x30 / 4] = GOODIX_NATIVE_GROUP;
                save[0x34 / 4] = id;
                ret = send_packet(w, save, sizeof(save));
                clear(save, sizeof(save));
            }
            if (!ret) ret = goodix_worker_database(w);
            if (!ret && (w->count != old_count + 1 || !contains(w->ids, w->count, id)))
                ret = -EPROTO;
            for (uint32_t i = 0; !ret && i < old_count; i++)
                if (!contains(w->ids, w->count, old_ids[i])) ret = -EPROTO;
            if (!ret) w->identifier = id;
            break;
        }
        last_remaining = remaining;
        w->attempt++;
        if (!ret) ret = record(w, "UFW1 idle");
        if (!ret && attempt == 99) ret = -ETIMEDOUT;
    }

cleanup:
    w->active = false;
    if (active) { int r = simple(w, 1000, 8); if (r) ret = r; }
    if (challenged) { int r = simple(w, 1000, 4); if (r) ret = r; }
    { int r = goodix_worker_sleep(w); if (r) ret = r; }
    return ret;
}
