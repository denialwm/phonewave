/* SPDX-License-Identifier: LGPL-2.1-or-later */
#include "goodix-worker-ops.h"
#include <assert.h>
#include <errno.h>
#include <string.h>

struct fake {
    uint32_t ids[10], count;
    const char *controls[8];
    unsigned control_index;
    unsigned detect, sensor_init, algo_init, capture, read_img, add, finish_enroll, enroll_end;
    unsigned auth, post_auth, save, post_enroll, cancel, hat, start, group, sleeps, wakes, irq;
    unsigned wakes_before_capture;
    unsigned fail_target, fail_command;
    int failure;
    uint32_t expected_panel_id;
    bool foreign, duplicate, bad_count, missing_hat, reject_hat, unknown_match;
    bool detect_retry, enroll_end_1072, use_finish_flag;
    bool post_auth_updated;
    int post_auth_fail;
    unsigned add_retry, auth_retry;
};

static int exchange(void *opaque, uint32_t *p, size_t size)
{
    struct fake *f = opaque;
    assert(goodix_wire_valid(p, size));
    if (p[1] == f->fail_target && p[2] == f->fail_command) return f->failure;

    if (p[1] == 1002 && p[2] == 8) { f->sleeps++; return 0; }
    if (p[1] == 1002 && p[2] == 9) { f->wakes++; return 0; }
    if (p[1] == 1002 && p[2] == 1) {
        f->detect++;
        assert(!strcmp((char *)p + 0x40, "normal"));
        if (f->detect_retry && f->detect == 1) return 1112;
        p[12] = 0x5610; p[13] = 1; p[14] = 0x4c; p[15] = 0x50;
        return 0;
    }
    if (p[1] == 1002 && p[2] == 2) {
        f->sensor_init++;
        assert(size == 0x668 && p[0x550 / 4] == (f->expected_panel_id ? f->expected_panel_id : 0x0du));
        return 0;
    }
    if (p[1] == 1001 && p[2] == 0) { f->algo_init++; return 0; }
    if (p[1] == 1002 && p[2] == 5) { f->irq++; p[12] = 0; return 0; }

    if (p[1] == 1000 && p[2] == 0) {
        f->group++;
        assert(p[12] == GOODIX_NATIVE_GROUP);
        assert(!strcmp((char *)p + 0x34, "/data/vendor/goodix"));
        return 0;
    }
    if (p[1] == 1000 && p[2] == 7) {
        p[12] = f->bad_count ? 11 : f->count;
        for (unsigned i = 0; i < f->count; i++) {
            p[0x34 / 4 + i] = f->foreign ? 0 : GOODIX_NATIVE_GROUP;
            p[0x5c / 4 + i] = f->duplicate ? f->ids[0] : f->ids[i];
        }
        return 0;
    }
    if (p[1] == 1000 && p[2] == 6) {
        assert(p[12] == GOODIX_NATIVE_GROUP && p[13] != 0);
        bool found = false;
        for (unsigned i = 0; i < f->count; i++) {
            if (f->ids[i] == p[13]) {
                memmove(f->ids + i, f->ids + i + 1, (f->count - i - 1) * 4);
                f->count--;
                found = true;
                break;
            }
        }
        assert(found);
        return 0;
    }
    if (p[1] == 1000 && p[2] == 2) {
        uint64_t v = 1234;
        memcpy((char *)p + 0x30, &v, 8);
        return 0;
    }
    if (p[1] == 1000 && p[2] == 3) {
        f->start++;
        assert(p[12] == GOODIX_NATIVE_GROUP && ((uint8_t *)p)[0x34] == 0);
        for (unsigned i = 0; i < GOODIX_HAT_SIZE; i++)
            assert(((uint8_t *)p)[0x35 + i] == 0xaa);
        return f->reject_hat ? 1059 : 0;
    }
    if (p[1] == 1000 && p[2] == 1) {
        assert(p[12] == GOODIX_NATIVE_GROUP);
        return 0;
    }
    if (p[1] == 1002 && p[2] == 3) {
        uint64_t sensor_ids = 0;
        memcpy(&sensor_ids, (uint8_t *)p + 0xc0, sizeof(sensor_ids));
        f->capture++;
        assert(p[12] == 0 && (p[13] == 1 || p[13] == 2) && sensor_ids == 1ull);
        return 0;
    }
    if (p[1] == 1002 && p[2] == 101) {
        uint64_t sensor_ids = 0;
        memcpy(&sensor_ids, (uint8_t *)p + 0x30, sizeof(sensor_ids));
        f->read_img++;
        assert(f->read_img == f->capture && sensor_ids == 1ull);
        return 0;
    }
    if (p[1] == 1001 && p[2] == 1) {
        uint64_t sensor_ids = 0;
        memcpy(&sensor_ids, (uint8_t *)p + 0xc0, sizeof(sensor_ids));
        assert(sensor_ids == 1ull && ((uint8_t *)p)[0xc8] == 1u);
        f->add++;
        if (f->add_retry && f->add == 1) return f->add_retry;
        p[12] = GOODIX_NATIVE_GROUP;
        p[13] = 77;
        uint16_t remaining = f->use_finish_flag ? 1u : 0u;
        memcpy((char *)p + 0x3c, &remaining, 2);
        ((uint8_t *)p)[0x158] = f->use_finish_flag ? 1u : 0u;
        return 0;
    }
    if (p[1] == 1001 && p[2] == 103) {
        uint16_t samples = 0;
        memcpy(&samples, (char *)p + 0x38, 2);
        f->finish_enroll++;
        assert(p[12] == GOODIX_NATIVE_GROUP && p[13] == 77 && samples == 1u);
        return 0;
    }
    if (p[1] == 1001 && p[2] == 108) {
        f->enroll_end++;
        assert(p[12] == GOODIX_NATIVE_GROUP && p[13] == 77);
        return f->enroll_end_1072 ? 1072 : 0;
    }
    if (p[1] == 1001 && p[2] == 2) {
        uint64_t sensor_ids = 0;
        memcpy(&sensor_ids, (uint8_t *)p + 0x120, sizeof(sensor_ids));
        assert(sensor_ids == 1ull && ((uint8_t *)p)[0x128] == 1u);
        f->auth++;
        if (f->auth_retry && f->auth == 1) return (int)f->auth_retry;
        p[0x30 / 4] = 0x1234u;
        p[0x3c / 4] = 0x5678u;
        p[0x40 / 4] = GOODIX_NATIVE_GROUP;
        p[0x44 / 4] = f->unknown_match ? 999 : f->ids[0];
        memset((char *)p + 0x50, 0xbb, GOODIX_HAT_SIZE);
        return 0;
    }
    if (p[1] == 1000 && p[2] == 12) {
        f->post_auth++;
        assert(size == 0x150 && !f->cancel);
        assert(p[0x30 / 4] == 0x1234u && p[0x34 / 4] == 0x5678u);
        assert(p[0x38 / 4] == GOODIX_NATIVE_GROUP && p[0x3c / 4] == f->ids[0]);
        assert(((uint8_t *)p)[0xc8] == 3u && ((uint8_t *)p)[0xc9] == 0u);
        if (f->post_auth_fail) return f->post_auth_fail;
        ((uint8_t *)p)[0x40] = f->post_auth_updated ? 1u : 0u;
        return 0;
    }
    if (p[1] == 1000 && p[2] == 9) {
        f->save++;
        assert(!f->cancel);
        if (f->enroll_end == 1) {
            assert(p[12] == GOODIX_NATIVE_GROUP && p[13] == 77);
            f->ids[f->count++] = 77;
        } else {
            assert(f->post_auth == 1 && p[12] == GOODIX_NATIVE_GROUP && p[13] == f->ids[0]);
        }
        return 0;
    }
    if (p[1] == 1000 && p[2] == 8) { f->cancel++; return 0; }
    if (p[1] == 1000 && p[2] == 4) { f->post_enroll++; return 0; }
    return 0;
}

static int control(void *opaque, char *line, size_t capacity, int timeout)
{
    struct fake *f = opaque;
    (void)timeout;
    assert(f->control_index < 8);
    const char *command = f->controls[f->control_index++];
    if (command && !strcmp(command, "capture"))
        f->wakes_before_capture = f->wakes;
    if (!command) return -ECANCELED;
    assert(strlen(command) < capacity);
    strcpy(line, command);
    return 0;
}

static int hat(void *opaque, uint8_t token[GOODIX_HAT_SIZE])
{
    struct fake *f = opaque;
    f->hat++;
    if (f->missing_hat) return -ENOKEY;
    memset(token, 0xaa, GOODIX_HAT_SIZE);
    return 0;
}

static struct goodix_worker worker(struct fake *f, FILE *records)
{
    return (struct goodix_worker){
        .context = f,
        .exchange = exchange,
        .control = control,
        .hat = hat,
        .records = records,
        .project = "FERRIRA_SDC",
    };
}

int main(void)
{
    FILE *records = tmpfile();
    assert(records);

    struct fake f = {.detect_retry = true};
    struct goodix_worker w = worker(&f, records);
    assert(!goodix_worker_prepare(&w) && w.initialized && w.sleeping && w.calibration_state == 1);
    assert(f.detect == 2 && f.sensor_init == 1 && f.algo_init == 1 && f.wakes == 1 && f.sleeps == 1);

    f = (struct fake){.fail_target = 1002, .fail_command = 1, .failure = 1004};
    w = worker(&f, records);
    assert(goodix_worker_prepare(&w) == 1004 && !w.initialized);

    f = (struct fake){.expected_panel_id = 0x0cu};
    w = worker(&f, records);
    w.project = "AA262_SDC";
    assert(!goodix_worker_prepare(&w) && f.sensor_init == 1);

    f = (struct fake){.expected_panel_id = 0x0du};
    w = worker(&f, records);
    w.project = "0x0d";
    assert(!goodix_worker_prepare(&w) && f.sensor_init == 1);

    f = (struct fake){0};
    w = worker(&f, records);
    w.project = "UNKNOWN_PANEL";
    assert(goodix_worker_prepare(&w) == -EINVAL && !w.initialized);

    f = (struct fake){0};
    w = worker(&f, records);
    w.project = NULL;
    assert(goodix_worker_prepare(&w) == -EINVAL && !w.initialized);
    puts("PASS: G7 prepare, 0x458 detect retry, and strict Project= panel ID resolution");

    f = (struct fake){.ids = {11, 12}, .count = 2};
    w = worker(&f, records);
    assert(!goodix_worker_operate(&w, "list", 0) && w.count == 2);
    assert(!goodix_worker_operate(&w, "delete", 11) && w.count == 1 && w.ids[0] == 12);
    assert(goodix_worker_operate(&w, "delete", 0) == -ENOENT);
    assert(goodix_worker_operate(&w, "delete", 999) == -ENOENT);
    for (unsigned bad = 0; bad < 3; bad++) {
        f = (struct fake){.ids = {11, 12}, .count = 2};
        f.foreign = bad == 0;
        f.duplicate = bad == 1;
        f.bad_count = bad == 2;
        w = worker(&f, records);
        assert(goodix_worker_database(&w) == -EPROTO);
    }
    puts("PASS: G7 database, enumeration validation, and template deletion");

    f = (struct fake){.missing_hat = true};
    w = worker(&f, records);
    assert(goodix_worker_operate(&w, "enroll", 0) == -ENOKEY && !f.start && !f.capture && !f.save && f.post_enroll == 1);

    f = (struct fake){.reject_hat = true};
    w = worker(&f, records);
    assert(goodix_worker_operate(&w, "enroll", 0) == 1059 && f.start == 1 && !f.capture && !f.save && f.post_enroll == 1);

    f = (struct fake){0};
    w = worker(&f, records);
    assert(!goodix_worker_operate(&w, "check-enroll", 0) && f.start == 1 && !f.capture && !f.save && f.cancel == 1 && f.post_enroll == 1);
    puts("PASS: G7 HAT authorization and check-enroll");

    FILE *rec_enroll = tmpfile();
    assert(rec_enroll);
    f = (struct fake){.controls = {"capture", "finish"}, .add_retry = 1013, .enroll_end_1072 = true};
    w = worker(&f, rec_enroll);
    assert(!goodix_worker_operate(&w, "enroll", 0) && w.identifier == 77 && f.capture == 2 && f.read_img == 2 && f.add == 2 && f.enroll_end == 1 && f.save == 1 && f.cancel == 1 && f.post_enroll == 1 && w.sleeping);
    rewind(rec_enroll);
    char rec_buf[512] = {0};
    size_t rec_len = fread(rec_buf, 1, sizeof(rec_buf) - 1, rec_enroll);
    assert(rec_len > 0);
    const char *pos_cap = strstr(rec_buf, "UFW1 captured\n");
    const char *pos_smp = strstr(rec_buf, "UFW1 sample 0 0 77 1\n");
    assert(pos_cap && pos_smp && pos_cap < pos_smp);
    assert(!strstr(pos_cap + 1, "UFW1 captured\n"));
    fclose(rec_enroll);
    puts("PASS: G7 enrollment sensor_ids/flag, settle retry under lit spot, enrollEnd(1072), and save");

    FILE *rec_finish = tmpfile();
    assert(rec_finish);
    f = (struct fake){.controls = {"capture", "finish"}, .use_finish_flag = true, .enroll_end_1072 = true};
    w = worker(&f, rec_finish);
    assert(!goodix_worker_operate(&w, "enroll", 0) && w.identifier == 77 && f.finish_enroll == 1 && f.enroll_end == 1 && f.save == 1 && f.cancel == 1 && f.post_enroll == 1 && w.sleeping);
    rewind(rec_finish);
    char fin_buf[512] = {0};
    assert(fread(fin_buf, 1, sizeof(fin_buf) - 1, rec_finish) > 0);
    assert(strstr(fin_buf, "UFW1 sample 0 0 77 1\n") != NULL);
    fclose(rec_finish);
    puts("PASS: G7 reply[+0x158] triggers 1001/103 finish_enroll and clears remaining to 0");

    f = (struct fake){.count = 1, .ids = {11}, .controls = {"capture", "finish"}};
    w = worker(&f, records);
    assert(!goodix_worker_operate(&w, "verify", 0) && w.identifier == 11 && !w.code && f.capture == 1 && f.read_img == 1 && f.post_auth == 1 && f.save == 0 && f.cancel == 1 && w.sleeping);

    /* Post-auth self-learning updates template (reply[+0x40]=1) -> persists via 1000/9. */
    f = (struct fake){.count = 1, .ids = {11}, .post_auth_updated = true, .controls = {"capture", "finish"}};
    w = worker(&f, records);
    assert(!goodix_worker_operate(&w, "verify", 0) && w.identifier == 11 && !w.code && f.post_auth == 1 && f.save == 1 && f.cancel == 1 && w.sleeping);

    /* Post-auth self-learning error (e.g. no-need-force-study) must not fail valid unlock. */
    f = (struct fake){.count = 1, .ids = {11}, .post_auth_fail = 1141, .post_auth_updated = true, .controls = {"capture", "finish"}};
    w = worker(&f, records);
    assert(!goodix_worker_operate(&w, "verify", 0) && w.identifier == 11 && !w.code && f.post_auth == 1 && f.save == 0 && f.cancel == 1 && w.sleeping);

    /* Verify retries under lit HBM spot on initial 1008 miss, emitting UFW1 captured once. */
    FILE *rec_vretry = tmpfile();
    assert(rec_vretry);
    f = (struct fake){.count = 1, .ids = {11}, .auth_retry = 1008, .post_auth_updated = true, .controls = {"capture", "finish"}};
    w = worker(&f, rec_vretry);
    assert(!goodix_worker_operate(&w, "verify", 0) && w.identifier == 11 && !w.code &&
           f.capture == 2 && f.read_img == 2 && f.auth == 2 && f.post_auth == 1 && f.save == 1 && w.sleeping);
    rewind(rec_vretry);
    char vr_buf[512] = {0};
    assert(fread(vr_buf, 1, sizeof(vr_buf) - 1, rec_vretry) > 0);
    const char *vcap = strstr(vr_buf, "UFW1 captured\n");
    assert(vcap && !strstr(vcap + 1, "UFW1 captured\n") && strstr(vcap, "UFW1 sample 0 100 11 0\n"));
    fclose(rec_vretry);
    puts("PASS: G7 post-auth self-learning (1000/12 + 1000/9) and illuminated 1008 verify retry");

    f = (struct fake){.count = 1, .ids = {11}, .unknown_match = true, .controls = {"capture", "finish"}};
    w = worker(&f, records);
    assert(goodix_worker_operate(&w, "verify", 0) == -EPROTO && !w.identifier && f.post_auth == 0);

    f = (struct fake){.count = 1, .ids = {11}, .fail_target = 1001, .fail_command = 2, .failure = 1008, .controls = {"capture", "rest"}};
    w = worker(&f, records);
    assert(goodix_worker_operate(&w, "verify", 0) == -ECANCELED && w.resting && f.capture == 3 && f.post_auth == 0 && f.cancel == 1 && w.sleeping && !w.code);

    /* Resident verify starts from sleeping=true: verify 1002/9 wakeup runs
     * before "capture" (overlapped with HBM settle) and is not repeated. */
    f = (struct fake){.count = 1, .ids = {11}, .controls = {"capture", "finish"}};
    w = worker(&f, records);
    w.sleeping = true;
    assert(!goodix_worker_operate(&w, "verify", 0) && w.identifier == 11 && !w.code &&
           f.wakes_before_capture == 1 && f.wakes == 1 && f.capture == 1 &&
           f.sleeps == 1 && w.sleeping);

    /* Early lift before "capture" still returns the woken sensor to sleep. */
    f = (struct fake){.count = 1, .ids = {11}, .controls = {NULL}};
    w = worker(&f, records);
    w.sleeping = true;
    assert(goodix_worker_operate(&w, "verify", 0) == -ECANCELED &&
           f.wakes == 1 && f.capture == 0 && f.cancel == 1 &&
           f.sleeps == 1 && w.sleeping);
    puts("PASS: G7 verification match, wakeup overlap, early cancel, unknown-ID rejection, and restable miss");

    f = (struct fake){0};
    w = worker(&f, records);
    w.initialized = w.sleeping = true;
    assert(!goodix_worker_irq(&w) && f.irq == 1 && w.sleeping);

    uint32_t unsafe[12] = {0, 1010, 1};
    assert(!goodix_wire_valid(unsafe, sizeof(unsafe)));
    uint32_t short_pkt[8] = {0, 1000, 8};
    assert(!goodix_wire_valid(short_pkt, sizeof(short_pkt)));
    uint32_t auth_pkt[0x1b0 / 4] = {0, 1000, 10};
    assert(goodix_wire_valid(auth_pkt, sizeof(auth_pkt)));
    assert(!goodix_wire_valid(auth_pkt, 0x130));
    uint32_t post_pkt[0x150 / 4] = {0, 1000, 12};
    assert(goodix_wire_valid(post_pkt, sizeof(post_pkt)));
    assert(!goodix_wire_valid(post_pkt, 0x140));
    puts("PASS: G7 IRQ handling and wire validation");

    fclose(records);
    return 0;
}
