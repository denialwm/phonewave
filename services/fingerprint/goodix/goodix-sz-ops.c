/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* The worker's operations for Goodix's optical "SZ" trusted app, as in the
 * Motorola Edge 40 Pro (rtwo): the same interface as goodix-worker-ops.c,
 * with this app's packets. The header is 28 bytes (status at 0xc, payload
 * at 0x1c); targets are 1000 (biometrics), 1001 (algorithm), 1002 (sensor).
 * Mapped from Motorola's libgf_hal.so. The capture is synchronous: the
 * image is taken under the lit circle while the finger is down, then the
 * algorithm takes it; no interrupt is involved. */
#define _GNU_SOURCE
#include "goodix-worker-ops.h"
#include <errno.h>
#include <string.h>

/* Where this app keeps the template group: the template store's root. */
#define SZ_GROUP_PATH "/data/vendor/goodix"

static void clear(void *data, size_t size)
{
    volatile uint8_t *p = data;
    while (size--) *p++ = 0;
}

int goodix_wire_valid(const uint32_t *p, size_t size)
{
    if (size < 28 || size % 4 || p[0] || p[3]) return 0;
    if (p[1] == 1000) {
        switch (p[2]) {
        case 0: return size == 288;
        case 1: case 12: case 17: return size == 48;
        case 2: case 14: case 15: return size == 40;
        case 3: return size == 108;
        case 4: case 8: case 13: return size == 28;
        case 6: return size == 120;
        case 7: return size == 112;
        case 9: return size == 36;
        case 10: return size == 284;
        default: return 0;
        }
    }
    if (p[1] == 1001) {
        switch (p[2]) {
        case 0: return size == 180;
        case 1: return size == 48;
        case 2: return size == 160;
        default: return 0;
        }
    }
    if (p[1] == 1002) {
        switch (p[2]) {
        case 0: case 8: case 11: case 14: return size == 28;
        case 1: return size == 44;
        case 2: return size == 760;
        case 3: return size == 40;
        case 5: case 9: return size == 32;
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
    uint32_t packet[7] = {0, target, command};
    return send_packet(w, packet, sizeof(packet));
}

int goodix_worker_sleep(struct goodix_worker *w)
{
    return w->sleeping ? 0 : simple(w, 1002, 8);
}

static int wake(struct goodix_worker *w)
{
    if (!w->sleeping) return 0;
    uint32_t packet[8] = {0, 1002, 9};
    return send_packet(w, packet, sizeof(packet));
}

int goodix_worker_prepare(struct goodix_worker *w)
{
    /* Stock order: wake, pre-detect, detect, sensor init, algorithm init. */
    w->sleeping = true;
    w->base_blocked = false;
    int ret = wake(w);
    if (!ret) ret = simple(w, 1002, 0);
    uint32_t detect[11] = {0, 1002, 1};
    if (!ret) ret = send_packet(w, detect, sizeof(detect));
    /* The sensor's chip and image geometry: nothing there, no sensor. */
    if (!ret && !(detect[8] | detect[9] | detect[10])) ret = -ENODEV;
    uint32_t sensor[190] = {0, 1002, 2};
    ((uint8_t *)sensor)[0x2f4] = 1;
    if (!ret) ret = send_packet(w, sensor, sizeof(sensor));
    clear(sensor, sizeof(sensor));
    uint32_t algorithm[45] = {0, 1001, 0};
    algorithm[0x24 / 4] = 1;
    if (!ret) ret = send_packet(w, algorithm, sizeof(algorithm));
    /* The app refuses to initialize without its factory calibration
     * (1094); reaching here means it has it. */
    if (!ret) w->calibration_state = 1;
    clear(algorithm, sizeof(algorithm));
    if (!ret) ret = simple(w, 1000, 13);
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
    uint32_t group[72] = {0, 1000, 0};
    group[7] = GOODIX_NATIVE_GROUP;
    memcpy((uint8_t *)group + 0x20, SZ_GROUP_PATH, sizeof(SZ_GROUP_PATH));
    int ret = send_packet(w, group, sizeof(group));
    clear(group, sizeof(group));
    /* Up to ten group IDs at 0x20, their print IDs at 0x48; zero is empty. */
    uint32_t list[28] = {0, 1000, 7};
    if (!ret) ret = send_packet(w, list, sizeof(list));
    uint32_t ids[GOODIX_MAX_PRINTS] = {0}, count = 0;
    for (uint32_t i = 0; !ret && i < 10; i++) {
        uint32_t gid = list[0x20 / 4 + i], id = list[0x48 / 4 + i];
        if (!id) continue;
        if (gid != GOODIX_NATIVE_GROUP || contains(ids, count, id) || count >= GOODIX_MAX_PRINTS) { ret = -EPROTO; break; }
        ids[count++] = id;
    }
    if (!ret) { w->count = count; memcpy(w->ids, ids, sizeof(ids)); }
    w->loaded = !ret;
    clear(list, sizeof(list));
    return ret;
}

/* 1002/3: the image for enrollment (mode 1) or verification (2). */
static int sensor_capture(struct goodix_worker *w, uint32_t mode)
{
    int ret = wake(w);
    uint32_t packet[10] = {0, 1002, 3};
    packet[8] = mode;
    if (!ret) ret = send_packet(w, packet, sizeof(packet));
    return ret;
}

/* No interrupt is part of a capture. One that arrives is read, so the line
 * is released, and otherwise left alone. */
int goodix_worker_irq(struct goodix_worker *w)
{
    bool restore_sleep = w->sleeping && !w->active;
    int ret = wake(w);
    uint32_t query[8] = {0, 1002, 5};
    if (!ret) ret = send_packet(w, query, sizeof(query));
    if (!ret) fprintf(stderr, "Goodix interrupt type %d\n", (int32_t)query[7]);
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

/* Pre-enroll's challenge, the Gatekeeper token for it, then enroll. */
static int enroll_begin(struct goodix_worker *w, bool *challenged)
{
    uint32_t challenge[10] = {0, 1000, 2};
    int ret = send_packet(w, challenge, sizeof(challenge));
    uint64_t value;
    memcpy(&value, (uint8_t *)challenge + 0x20, 8);
    clear(challenge, sizeof(challenge));
    if (ret || !value) return ret ? ret : -EPROTO;
    *challenged = true;
    uint8_t token[GOODIX_HAT_SIZE] = {0};
    if (w->authorize) ret = w->authorize(w->context, value, token);
    else {
        if (fprintf(w->records, "UFW1 challenge %llu\n", (unsigned long long)value) < 0 || fflush(w->records)) return -EPIPE;
        ret = w->hat ? w->hat(w->context, token) : -ENOKEY;
    }
    uint32_t start[27] = {0, 1000, 3};
    start[7] = GOODIX_NATIVE_GROUP;
    if (!ret) {
        memcpy((uint8_t *)start + 0x21, token, sizeof(token));
        ret = send_packet(w, start, sizeof(start));
    }
    clear(token, sizeof(token));
    clear(start, sizeof(start));
    return ret;
}

/* Errors no further touch can mend: the enrollment's challenge and token
 * (1058 invalid challenge, 1059 untrusted token, 1142 token timeout). */
static bool enrollment_fatal(int status)
{
    return status == 1058 || status == 1059 || status == 1142 || status == 1182;
}

/* 1001/1: group at 0x1c, print ID at 0x20, samples still needed at 0x28. */
static int add_image(struct goodix_worker *w, uint32_t *remaining, uint32_t *id)
{
    uint32_t packet[12] = {0, 1001, 1};
    int ret = send_packet(w, packet, sizeof(packet));
    if (!ret) {
        uint16_t left;
        memcpy(&left, (uint8_t *)packet + 0x28, 2);
        if (left > 100 || !packet[8]) ret = -EPROTO;
        else { *remaining = left; *id = packet[8]; }
    }
    clear(packet, sizeof(packet));
    return ret;
}

/* 1001/2: a match leaves the group and print ID in the reply. */
static int compare(struct goodix_worker *w, uint32_t *id, uint32_t *code)
{
    uint32_t packet[40] = {0, 1001, 2};
    int ret = send_packet(w, packet, sizeof(packet));
    if (ret == 1008) { *id = 0; *code = 1; ret = 0; }
    else if (ret == 1011 || ret == 1013 || ret == 1014 || ret == 1104 || ret == 1112) { *id = 0; *code = 3; ret = 0; }
    else if (!ret) {
        uint32_t found = 0;
        for (unsigned i = 7; i < 40 && !found; i++) if (contains(w->ids, w->count, packet[i])) found = packet[i];
        if (!found) ret = -EPROTO;
        else { *id = found; *code = 0; }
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
        uint32_t old = w->count, remove[30] = {0, 1000, 6};
        remove[7] = GOODIX_NATIVE_GROUP; remove[8] = identifier;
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
    uint32_t old_ids[GOODIX_MAX_PRINTS]; memcpy(old_ids, w->ids, sizeof(old_ids));
    uint32_t old_count = w->count;
    if (enroll || check) {
        ret = enroll_begin(w, &challenged);
        active = !ret;
        if (ret || check) goto cleanup;
    } else {
        uint32_t session[12] = {0, 1000, 1};
        session[7] = GOODIX_NATIVE_GROUP;
        ret = send_packet(w, session, sizeof(session));
        active = !ret;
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
        ret = sensor_capture(w, enroll ? 1 : 2);
        if (!ret) ret = record(w, "UFW1 captured");
        if (!ret && enroll) {
            /* The touchscreen reports a finger as it lands, before it lies
             * flat: an image rejected as unreadable or partial is taken
             * again, twice at most, while the finger settles. */
            for (unsigned take = 0;; take++) {
                ret = add_image(w, &remaining, &id);
                if ((ret != 1011 && ret != 1013 && ret != 1104) || take == 2) break;
                int again = sensor_capture(w, 1);
                fprintf(stderr, "Goodix enrollment image %d taken again: %d\n", ret, again);
                if (again) break;
            }
            if (!ret) code = 0;
            /* A rejected image (partial, quality, duplicate area 1047)
             * asks for another touch; only the authorization ends it. */
            else if (ret > 0 && !enrollment_fatal(ret)) ret = 0;
        } else if (!ret) ret = compare(w, &id, &code);
        if (ret || remaining > last_remaining) { if (!ret) ret = -EPROTO; break; }
        if (enroll && !code && !w->total) w->total = remaining + 1;
        if (fprintf(w->records, "UFW1 sample %u %u %u %u\n", code, remaining, id, w->total) < 0 || fflush(w->records)) { ret = -EPIPE; break; }
        if (verify && !code) {
            uint32_t finish[12] = {0, 1000, 12};
            finish[7] = GOODIX_NATIVE_GROUP; finish[8] = id;
            ret = send_packet(w, finish, sizeof(finish));
            clear(finish, sizeof(finish));
            if (ret) break;
        }
        ret = control(w, "finish", verify && code);
        if (ret) break;
        if (!enroll) { w->code = code; w->identifier = id; break; }
        if (!code && !remaining) {
            if (!id || contains(old_ids, old_count, id)) { ret = -EPROTO; break; }
            uint32_t save[9] = {0, 1000, 9};
            save[7] = GOODIX_NATIVE_GROUP; save[8] = id;
            ret = send_packet(w, save, sizeof(save));
            if (!ret) ret = goodix_worker_database(w);
            if (!ret && (w->count != old_count + 1 || !contains(w->ids, w->count, id))) ret = -EPROTO;
            for (uint32_t i = 0; !ret && i < old_count; i++) if (!contains(w->ids, w->count, old_ids[i])) ret = -EPROTO;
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
    if (active && verify) { int r = simple(w, 1002, 11); if (r) ret = r; }
    if (active) { int r = simple(w, 1000, 8); if (r) ret = r; }
    if (challenged) { int r = simple(w, 1000, 4); if (r) ret = r; }
    { int r = goodix_worker_sleep(w); if (r) ret = r; }
    return ret;
}
