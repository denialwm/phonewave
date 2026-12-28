/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* Host unit tests for Qualcomm QFS4008 (fp_qcom_v1) wire protocol codecs. */
#include "qfp-protocol.h"
#include <assert.h>
#include <stdio.h>
#include <string.h>

static void test_finger_id_parsing(void)
{
    uint32_t id = 0;
    assert(qfp_parse_finger_id("61143875", 16, &id) == 0 && id == 61143875u);
    assert(qfp_parse_finger_id("1", 16, &id) == 0 && id == 1u);
    assert(qfp_parse_finger_id("4294967295", 16, &id) == 0 && id == UINT32_MAX);

    assert(qfp_parse_finger_id("", 16, &id) < 0);
    assert(qfp_parse_finger_id("0", 16, &id) < 0);
    assert(qfp_parse_finger_id("0123", 16, &id) < 0);
    assert(qfp_parse_finger_id("4294967296", 16, &id) < 0);
    assert(qfp_parse_finger_id("12345678901", 16, &id) < 0);
    assert(qfp_parse_finger_id("123a", 16, &id) < 0);
    assert(qfp_parse_finger_id("-1", 16, &id) < 0);

    char unterminated[4] = {'1', '2', '3', '4'};
    assert(qfp_parse_finger_id(unterminated, sizeof(unterminated), &id) < 0);
}

static void test_hat_unpacking(void)
{
    uint8_t hat[QFP_HAT_WIRE_SIZE];
    for (size_t i = 0; i < sizeof(hat); i++) hat[i] = (uint8_t)(i + 1);

    uint8_t out[QFP_AUTH_TOKEN_SIZE];
    memset(out, 0xaa, sizeof(out));
    qfp_unpack_auth_token(hat, out);

    assert(out[0] == hat[0]);
    for (size_t i = 1; i < 8; i++) assert(out[i] == 0);
    assert(memcmp(out + 8, hat + 1, 16) == 0);
    assert(memcmp(out + 24, hat + 17, 8) == 0);
    assert(memcmp(out + 32, hat + 25, 4) == 0);
    for (size_t i = 36; i < 40; i++) assert(out[i] == 0);
    assert(memcmp(out + 40, hat + 29, 8) == 0);
    assert(memcmp(out + 48, hat + 37, 32) == 0);
}

static void test_request_builders(void)
{
    uint8_t open_req[QFP_OPEN_FRAMEWORK_REQ_SIZE];
    qfp_build_open_framework(open_req, 3, 2, 7, 0x1122334455667788ULL);
    assert(qfp_get_le32(open_req + 0x00) == QFP_CMD_OPEN_FRAMEWORK_VER);
    assert(qfp_get_le32(open_req + 0x04) == 3);
    assert(qfp_get_le32(open_req + 0x08) == 2);
    assert(qfp_get_le32(open_req + 0x18) == 7);
    assert(qfp_get_le64(open_req + 0x20) == 0x1122334455667788ULL);

    uint8_t st_req[QFP_SET_STORAGE_REQ_SIZE];
    assert(qfp_build_set_storage(st_req, 2, QFP_USER_ID_STR, QFP_TEMPLATE_DIR, 42) == 0);
    assert(qfp_get_le32(st_req + 0x00) == QFP_CMD_SET_ACTIVE_STORAGE_PATH_VER);
    assert(strcmp((char *)st_req + 0x08, QFP_USER_ID_STR) == 0);
    assert(strcmp((char *)st_req + 0x2d, QFP_TEMPLATE_DIR) == 0);
    assert(qfp_get_le64(st_req + 0x130) == 42);
    assert(qfp_build_set_storage(st_req, 2, "", QFP_TEMPLATE_DIR, 42) < 0);

    uint8_t key_req[QFP_SET_KEY_REQ_SIZE];
    uint8_t key[32];
    memset(key, 0x5a, sizeof(key));
    assert(qfp_build_set_encap_key(key_req, 2, key, sizeof(key), 99) == 0);
    assert(qfp_get_le32(key_req + 0x00) == QFP_CMD_SET_ENCAPSULATED_KEY_VER);
    assert(qfp_get_le32(key_req + 0x08) == sizeof(key));
    assert(memcmp(key_req + 0x0c, key, sizeof(key)) == 0);
    assert(qfp_get_le64(key_req + 0x410) == 99);
    assert(qfp_build_set_encap_key(key_req, 2, key, 0, 99) < 0);
    assert(qfp_build_set_encap_key(key_req, 2, key, QFP_ENCAP_KEY_MAX + 1, 99) < 0);

    uint8_t del_req[QFP_DELETE_FINGER_REQ_SIZE];
    assert(qfp_build_delete_finger(del_req, 2, QFP_USER_ID_STR, 61143875u, 7) == 0);
    assert(qfp_get_le32(del_req + 0x00) == QFP_CMD_DELETE_FINGER_VER);
    assert(strcmp((char *)del_req + 0x08, QFP_USER_ID_STR) == 0);
    assert(strcmp((char *)del_req + 0x2d, "61143875") == 0);
    assert(qfp_get_le64(del_req + 0x40) == 7);
    assert(qfp_build_delete_finger(del_req, 2, QFP_USER_ID_STR, 0, 7) < 0);

    uint8_t rev_req[QFP_REVOKE_CHALLENGE_REQ_SIZE];
    qfp_build_revoke_challenge(rev_req, 2, 0xdeadbeefcafebabeULL, 123);
    assert(qfp_get_le32(rev_req + 0x00) == QFP_CMD_REVOKE_CHALLENGE_VER);
    assert(qfp_get_le64(rev_req + 0x08) == 0xdeadbeefcafebabeULL);
    assert(qfp_get_le64(rev_req + 0x10) == 123);
}

static void test_response_parsers(void)
{
    /* openFrameworkVer */
    uint8_t open_rsp[QFP_OPEN_FRAMEWORK_RSP_SIZE] = {0};
    qfp_put_le32(open_rsp + 0x04, 3);
    qfp_put_le32(open_rsp + 0x94, 5);
    qfp_put_le32(open_rsp + 0x98, 2);
    struct qfp_open_rsp op = {0};
    assert(qfp_parse_open_framework_rsp(open_rsp, sizeof(open_rsp), &op) == 0);
    assert(op.status == 0 && op.version == 3 && op.next_stage == 5 && op.retry_count == 2);
    assert(qfp_parse_open_framework_rsp(open_rsp, sizeof(open_rsp) - 1, &op) < 0);

    /* storage & commit status rules */
    assert(qfp_storage_status_ok(0));
    assert(qfp_storage_status_ok(5));
    assert(qfp_storage_status_ok(-300));
    assert(!qfp_storage_status_ok(-1));
    assert(qfp_commit_status_ok(0));
    assert(qfp_commit_status_ok(5));
    assert(!qfp_commit_status_ok(-300));

    /* generateChallengeVer */
    uint8_t ch_rsp[QFP_GEN_CHALLENGE_RSP_SIZE] = {0};
    uint64_t ch = 0;
    assert(qfp_parse_generate_challenge_rsp(ch_rsp, sizeof(ch_rsp), &ch) < 0);
    qfp_put_le64(ch_rsp + 0x08, 0x0102030405060708ULL);
    assert(qfp_parse_generate_challenge_rsp(ch_rsp, sizeof(ch_rsp), &ch) == 0 &&
           ch == 0x0102030405060708ULL);

    /* enrollBeginVer */
    uint8_t eb_rsp[QFP_ENROLL_BEGIN_RSP_SIZE] = {0};
    uint32_t fid = 0;
    qfp_put_le32(eb_rsp + 0x08, 1);
    strcpy((char *)eb_rsp + 0x0c, "61143875");
    assert(qfp_parse_enroll_begin_rsp(eb_rsp, sizeof(eb_rsp), &fid) == 0 && fid == 61143875u);
    qfp_put_le32(eb_rsp + 0x08, 0);
    assert(qfp_parse_enroll_begin_rsp(eb_rsp, sizeof(eb_rsp), &fid) < 0);

    /* enrollCaptureVer */
    uint8_t ec_rsp[QFP_ENROLL_CAPTURE_RSP_SIZE] = {0};
    struct qfp_enroll_capture_rsp ec = {0};
    ec_rsp[0x08] = (uint8_t)(int8_t)-2;
    ec_rsp[0x09] = (uint8_t)(int8_t)-16;
    assert(qfp_parse_enroll_capture_rsp(ec_rsp, sizeof(ec_rsp), &ec) == 0 &&
           ec.outcome == QFP_ENROLL_RETRY);
    ec_rsp[0x08] = 2;
    ec_rsp[0x0c] = 15;
    assert(qfp_parse_enroll_capture_rsp(ec_rsp, sizeof(ec_rsp), &ec) == 0 &&
           ec.outcome == QFP_ENROLL_CONTINUE && ec.remaining == 15);
    ec_rsp[0x0c] = 101;
    assert(qfp_parse_enroll_capture_rsp(ec_rsp, sizeof(ec_rsp), &ec) < 0);
    ec_rsp[0x08] = 1;
    ec_rsp[0x0c] = 0;
    assert(qfp_parse_enroll_capture_rsp(ec_rsp, sizeof(ec_rsp), &ec) == 0 &&
           ec.outcome == QFP_ENROLL_COMPLETE);
    ec_rsp[0x0c] = 1;
    assert(qfp_parse_enroll_capture_rsp(ec_rsp, sizeof(ec_rsp), &ec) < 0);

    /* retrieveEnrolleeVer */
    uint8_t re_rsp[QFP_RETRIEVE_ENROLLEE_RSP_SIZE] = {0};
    uint32_t ids[QFP_MAX_FINGERS] = {0}, count = 99;
    assert(qfp_parse_retrieve_enrollee_rsp(re_rsp, sizeof(re_rsp), ids, &count) == 0 && count == 0);
    re_rsp[0x88] = 2;
    strcpy((char *)re_rsp + 0x38, "1001");
    strcpy((char *)re_rsp + 0x48, "2002");
    assert(qfp_parse_retrieve_enrollee_rsp(re_rsp, sizeof(re_rsp), ids, &count) == 0 &&
           count == 2 && ids[0] == 1001u && ids[1] == 2002u);
    /* Duplicate rejected */
    strcpy((char *)re_rsp + 0x48, "1001");
    assert(qfp_parse_retrieve_enrollee_rsp(re_rsp, sizeof(re_rsp), ids, &count) < 0);
    /* Over-limit count rejected */
    re_rsp[0x88] = 6;
    assert(qfp_parse_retrieve_enrollee_rsp(re_rsp, sizeof(re_rsp), ids, &count) < 0);

    /* identifyCaptureVer */
    uint8_t id_rsp[QFP_IDENTIFY_CAPTURE_RSP_SIZE] = {0};
    struct qfp_identify_rsp ir = {0};
    qfp_put_le32(id_rsp + 0x08, (uint32_t)-16);
    assert(qfp_parse_identify_capture_rsp(id_rsp, sizeof(id_rsp), QFP_USER_ID_STR, &ir) == 0 &&
           ir.outcome == QFP_IDENTIFY_RETRY);
    qfp_put_le32(id_rsp + 0x08, (uint32_t)-1);
    assert(qfp_parse_identify_capture_rsp(id_rsp, sizeof(id_rsp), QFP_USER_ID_STR, &ir) == 0 &&
           ir.outcome == QFP_IDENTIFY_NO_MATCH);
    qfp_put_le32(id_rsp + 0x08, (uint32_t)-12);
    assert(qfp_parse_identify_capture_rsp(id_rsp, sizeof(id_rsp), QFP_USER_ID_STR, &ir) == 0 &&
           ir.outcome == QFP_IDENTIFY_NO_MATCH);
    qfp_put_le32(id_rsp + 0x08, 1);
    strcpy((char *)id_rsp + 0x0c, QFP_USER_ID_STR);
    strcpy((char *)id_rsp + 0x31, "61143875");
    assert(qfp_parse_identify_capture_rsp(id_rsp, sizeof(id_rsp), QFP_USER_ID_STR, &ir) == 0 &&
           ir.outcome == QFP_IDENTIFY_MATCH && ir.finger_id == 61143875u);
    /* Wrong user rejected */
    strcpy((char *)id_rsp + 0x0c, "0");
    assert(qfp_parse_identify_capture_rsp(id_rsp, sizeof(id_rsp), QFP_USER_ID_STR, &ir) < 0);
}

int main(void)
{
    test_finger_id_parsing();
    test_hat_unpacking();
    test_request_builders();
    test_response_parsers();
    puts("QFP protocol tests passed.");
    return 0;
}
