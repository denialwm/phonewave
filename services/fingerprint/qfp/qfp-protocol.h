/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* Wire protocol codec for Qualcomm 3D Sonic QFS4008 (fp_qcom_v1) over QTEE.
 * Pure C with no hardware or TEE dependencies so host unit tests verify every
 * request/response layout, HAT unpacking and finger ID boundary.
 */
#ifndef QFP_PROTOCOL_H
#define QFP_PROTOCOL_H

#include <errno.h>
#include <limits.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

#define QFP_TA_NAME "fp_qcom_v1"
#define QFP_USER_ID_NUM 941003u
#define QFP_USER_ID_STR "941003"
#define QFP_CALIBRATION_DIR "/var/lib/phonewave-fingerprint/calibration"
#define QFP_TEMPLATE_DIR "/var/lib/phonewave-fingerprint/templates"

#define QFP_MAX_FINGERS 5u
#define QFP_USER_ID_LEN 37u
#define QFP_FINGER_ID_LEN 16u
#define QFP_STORAGE_PATH_LEN 256u
#define QFP_HAT_WIRE_SIZE 69u
#define QFP_AUTH_TOKEN_SIZE 80u
#define QFP_ENCAP_KEY_MAX 1024u

/* Command IDs and versions verified against fp_qcom_v1 and libqc_hal.so. */
#define QFP_CMD_IDENTIFY_CAPTURE_VER 0x12cu
#define QFP_CMD_ENROLL_BEGIN_VER 0x12du
#define QFP_CMD_GENERATE_CHALLENGE_VER 0x135u
#define QFP_CMD_REVOKE_CHALLENGE_VER 0x136u
#define QFP_CMD_VERIFY_AUTH_TOKEN_VER 0x138u
#define QFP_CMD_ENROLL_CAPTURE_VER 0x142u
#define QFP_CMD_ENROLL_COMMIT_VER 0x143u
#define QFP_CMD_ENROLL_CANCEL_VER 0x144u
#define QFP_CMD_RETRIEVE_ENROLLEE_VER 0x145u
#define QFP_CMD_DELETE_FINGER_VER 0x147u
#define QFP_CMD_CLOSE_FRAMEWORK_VER 0x14cu
#define QFP_CMD_VERIFY_ENROLL_VER 0x152u
#define QFP_CMD_SET_ACTIVE_STORAGE_PATH_VER 0x154u
#define QFP_CMD_SET_ENCAPSULATED_KEY_VER 0x156u
#define QFP_CMD_CHECK_ASIC_STATUS_VER 0x165u
#define QFP_CMD_OPEN_FRAMEWORK_VER 0x17bu

#define QFP_VER_OPEN_FRAMEWORK 3u
#define QFP_VER_CHECK_ASIC_STATUS 2u
#define QFP_VER_SET_ACTIVE_STORAGE_PATH 2u
#define QFP_VER_SET_ENCAPSULATED_KEY 2u
#define QFP_VER_GENERATE_CHALLENGE 2u
#define QFP_VER_REVOKE_CHALLENGE 2u
#define QFP_VER_VERIFY_ENROLL 2u
#define QFP_VER_ENROLL_BEGIN 3u
#define QFP_VER_ENROLL_CAPTURE 4u
#define QFP_VER_ENROLL_COMMIT 2u
#define QFP_VER_ENROLL_CANCEL 2u
#define QFP_VER_RETRIEVE_ENROLLEE 2u
#define QFP_VER_IDENTIFY_CAPTURE 4u
#define QFP_VER_DELETE_FINGER 2u
#define QFP_VER_CLOSE_FRAMEWORK 2u

#define QFP_OPEN_FRAMEWORK_REQ_SIZE 0x410u
#define QFP_OPEN_FRAMEWORK_RSP_SIZE 0xa4u
#define QFP_CHECK_ASIC_REQ_SIZE 0x10u
#define QFP_CHECK_ASIC_RSP_SIZE 0x10u
#define QFP_SET_STORAGE_REQ_SIZE 0x138u
#define QFP_SET_STORAGE_RSP_SIZE 0x0cu
#define QFP_SET_KEY_REQ_SIZE 0x418u
#define QFP_SET_KEY_RSP_SIZE 0x0cu
#define QFP_GEN_CHALLENGE_REQ_SIZE 0x10u
#define QFP_GEN_CHALLENGE_RSP_SIZE 0x18u
#define QFP_REVOKE_CHALLENGE_REQ_SIZE 0x18u
#define QFP_REVOKE_CHALLENGE_RSP_SIZE 0x0cu
#define QFP_VERIFY_ENROLL_REQ_SIZE 0x60u
#define QFP_VERIFY_ENROLL_RSP_SIZE 0x0cu
#define QFP_ENROLL_BEGIN_REQ_SIZE 0x90u
#define QFP_ENROLL_BEGIN_RSP_SIZE 0x64u
#define QFP_ENROLL_CAPTURE_REQ_SIZE 0x48u
#define QFP_ENROLL_CAPTURE_RSP_SIZE 0x118u
#define QFP_ENROLL_COMMIT_REQ_SIZE 0x18u
#define QFP_ENROLL_COMMIT_RSP_SIZE 0x0cu
#define QFP_ENROLL_CANCEL_REQ_SIZE 0x10u
#define QFP_ENROLL_CANCEL_RSP_SIZE 0x0cu
#define QFP_RETRIEVE_ENROLLEE_REQ_SIZE 0x38u
#define QFP_RETRIEVE_ENROLLEE_RSP_SIZE 0xa8u
#define QFP_IDENTIFY_CAPTURE_REQ_SIZE 0xe8u
#define QFP_IDENTIFY_CAPTURE_RSP_SIZE 0x410u
#define QFP_DELETE_FINGER_REQ_SIZE 0x48u
#define QFP_DELETE_FINGER_RSP_SIZE 0x0cu
#define QFP_CLOSE_FRAMEWORK_REQ_SIZE 0x10u
#define QFP_CLOSE_FRAMEWORK_RSP_SIZE 0x0cu

/* Non-fatal QFP status codes observed on read-only persist / fresh store. */
#define QFP_STATUS_OK 0
#define QFP_STATUS_PERSIST_WRITE_FAILED 5
#define QFP_STATUS_EMPTY_STORE (-300)

enum qfp_enroll_outcome {
    QFP_ENROLL_RETRY = 0,
    QFP_ENROLL_CONTINUE = 1,
    QFP_ENROLL_COMPLETE = 2,
};

enum qfp_identify_outcome {
    QFP_IDENTIFY_RETRY = 0,
    QFP_IDENTIFY_NO_MATCH = 1,
    QFP_IDENTIFY_MATCH = 2,
};

static inline uint32_t qfp_get_le32(const void *p)
{
    const uint8_t *b = p;
    return (uint32_t)b[0] | ((uint32_t)b[1] << 8) |
           ((uint32_t)b[2] << 16) | ((uint32_t)b[3] << 24);
}

static inline int32_t qfp_get_le32s(const void *p)
{
    uint32_t v = qfp_get_le32(p);
    int32_t s;
    memcpy(&s, &v, sizeof(s));
    return s;
}

static inline uint64_t qfp_get_le64(const void *p)
{
    const uint8_t *b = p;
    uint64_t v = 0;
    for (unsigned i = 0; i < 8; i++)
        v |= (uint64_t)b[i] << (8u * i);
    return v;
}

static inline void qfp_put_le32(void *p, uint32_t v)
{
    uint8_t *b = p;
    b[0] = (uint8_t)(v & 0xffu);
    b[1] = (uint8_t)((v >> 8) & 0xffu);
    b[2] = (uint8_t)((v >> 16) & 0xffu);
    b[3] = (uint8_t)((v >> 24) & 0xffu);
}

static inline void qfp_put_le64(void *p, uint64_t v)
{
    uint8_t *b = p;
    for (unsigned i = 0; i < 8; i++)
        b[i] = (uint8_t)((v >> (8u * i)) & 0xffu);
}

static inline bool qfp_cstr_bounded(const char *s, size_t cap, size_t *len_out)
{
    const void *nul = memchr(s, 0, cap);
    if (!nul) return false;
    if (len_out) *len_out = (size_t)((const char *)nul - s);
    return true;
}

/* Parse a strictly positive decimal ASCII finger ID (1..UINT32_MAX, no leading zero). */
static inline int qfp_parse_finger_id(const char *s, size_t cap, uint32_t *out_id)
{
    size_t len = 0;
    if (!s || !out_id || !qfp_cstr_bounded(s, cap, &len) || len == 0 || len > 10 || s[0] == '0')
        return -EPROTO;
    uint64_t value = 0;
    for (size_t i = 0; i < len; i++) {
        if (s[i] < '0' || s[i] > '9') return -EPROTO;
        value = value * 10u + (uint64_t)(s[i] - '0');
        if (value > UINT32_MAX) return -EPROTO;
    }
    if (value == 0) return -EPROTO;
    *out_id = (uint32_t)value;
    return 0;
}

/* Unpack 69-byte packed wire hw_auth_token_t into Qualcomm's naturally-aligned
 * 80-byte struct auth_token expected by verifyEnrollVer / verifyAuthTokenVer. */
static inline void qfp_unpack_auth_token(const uint8_t hat[QFP_HAT_WIRE_SIZE],
                                         uint8_t out[QFP_AUTH_TOKEN_SIZE])
{
    memset(out, 0, QFP_AUTH_TOKEN_SIZE);
    out[0] = hat[0];                    /* version (+ 7 zero pad bytes) */
    memcpy(out + 8, hat + 1, 16);       /* challenge (8), user_id (8) */
    memcpy(out + 24, hat + 17, 8);      /* authenticator_id (8) */
    memcpy(out + 32, hat + 25, 4);      /* authenticator_type (4 BE + 4 zero pad) */
    memcpy(out + 40, hat + 29, 8);      /* timestamp (8 BE) */
    memcpy(out + 48, hat + 37, 32);     /* hmac[32] */
}

/* --- Request builders --- */

static inline void qfp_build_open_framework(uint8_t req[QFP_OPEN_FRAMEWORK_REQ_SIZE],
                                            uint32_t ver, uint32_t stage,
                                            uint32_t retry_in, uint64_t req_id)
{
    memset(req, 0, QFP_OPEN_FRAMEWORK_REQ_SIZE);
    qfp_put_le32(req + 0x00, QFP_CMD_OPEN_FRAMEWORK_VER);
    qfp_put_le32(req + 0x04, ver);
    qfp_put_le32(req + 0x08, stage);
    qfp_put_le32(req + 0x18, retry_in);
    qfp_put_le64(req + 0x20, req_id);
}

static inline void qfp_build_check_asic(uint8_t req[QFP_CHECK_ASIC_REQ_SIZE],
                                        uint32_t ver, uint64_t req_id)
{
    memset(req, 0, QFP_CHECK_ASIC_REQ_SIZE);
    qfp_put_le32(req + 0x00, QFP_CMD_CHECK_ASIC_STATUS_VER);
    qfp_put_le32(req + 0x04, ver);
    qfp_put_le64(req + 0x08, req_id);
}

static inline int qfp_build_set_storage(uint8_t req[QFP_SET_STORAGE_REQ_SIZE],
                                        uint32_t ver, const char *user_id,
                                        const char *path, uint64_t req_id)
{
    if (!user_id || !path) return -EINVAL;
    size_t ulen = strlen(user_id), plen = strlen(path);
    if (!ulen || ulen >= QFP_USER_ID_LEN || !plen || plen >= QFP_STORAGE_PATH_LEN)
        return -EINVAL;
    memset(req, 0, QFP_SET_STORAGE_REQ_SIZE);
    qfp_put_le32(req + 0x00, QFP_CMD_SET_ACTIVE_STORAGE_PATH_VER);
    qfp_put_le32(req + 0x04, ver);
    memcpy(req + 0x08, user_id, ulen + 1);
    memcpy(req + 0x2d, path, plen + 1);
    qfp_put_le64(req + 0x130, req_id);
    return 0;
}

static inline int qfp_build_set_encap_key(uint8_t req[QFP_SET_KEY_REQ_SIZE],
                                          uint32_t ver, const uint8_t *key,
                                          uint32_t key_len, uint64_t req_id)
{
    if (!key || !key_len || key_len > QFP_ENCAP_KEY_MAX) return -EINVAL;
    memset(req, 0, QFP_SET_KEY_REQ_SIZE);
    qfp_put_le32(req + 0x00, QFP_CMD_SET_ENCAPSULATED_KEY_VER);
    qfp_put_le32(req + 0x04, ver);
    qfp_put_le32(req + 0x08, key_len);
    memcpy(req + 0x0c, key, key_len);
    qfp_put_le64(req + 0x410, req_id);
    return 0;
}

static inline void qfp_build_generate_challenge(uint8_t req[QFP_GEN_CHALLENGE_REQ_SIZE],
                                                uint32_t ver, uint64_t req_id)
{
    memset(req, 0, QFP_GEN_CHALLENGE_REQ_SIZE);
    qfp_put_le32(req + 0x00, QFP_CMD_GENERATE_CHALLENGE_VER);
    qfp_put_le32(req + 0x04, ver);
    qfp_put_le64(req + 0x08, req_id);
}

static inline void qfp_build_revoke_challenge(uint8_t req[QFP_REVOKE_CHALLENGE_REQ_SIZE],
                                              uint32_t ver, uint64_t challenge,
                                              uint64_t req_id)
{
    memset(req, 0, QFP_REVOKE_CHALLENGE_REQ_SIZE);
    qfp_put_le32(req + 0x00, QFP_CMD_REVOKE_CHALLENGE_VER);
    qfp_put_le32(req + 0x04, ver);
    qfp_put_le64(req + 0x08, challenge);
    qfp_put_le64(req + 0x10, req_id);
}

static inline void qfp_build_verify_enroll(uint8_t req[QFP_VERIFY_ENROLL_REQ_SIZE],
                                           uint32_t ver,
                                           const uint8_t auth_token[QFP_AUTH_TOKEN_SIZE],
                                           uint64_t req_id)
{
    memset(req, 0, QFP_VERIFY_ENROLL_REQ_SIZE);
    qfp_put_le32(req + 0x00, QFP_CMD_VERIFY_ENROLL_VER);
    qfp_put_le32(req + 0x04, ver);
    memcpy(req + 0x08, auth_token, QFP_AUTH_TOKEN_SIZE);
    qfp_put_le64(req + 0x58, req_id);
}

static inline int qfp_build_enroll_begin(uint8_t req[QFP_ENROLL_BEGIN_REQ_SIZE],
                                         uint32_t ver, const char *user_id,
                                         uint64_t req_id)
{
    if (!user_id) return -EINVAL;
    size_t ulen = strlen(user_id);
    if (!ulen || ulen >= QFP_USER_ID_LEN) return -EINVAL;
    memset(req, 0, QFP_ENROLL_BEGIN_REQ_SIZE);
    qfp_put_le32(req + 0x00, QFP_CMD_ENROLL_BEGIN_VER);
    qfp_put_le32(req + 0x04, ver);
    memcpy(req + 0x10, user_id, ulen + 1);
    qfp_put_le64(req + 0x88, req_id);
    return 0;
}

static inline void qfp_build_enroll_capture(uint8_t req[QFP_ENROLL_CAPTURE_REQ_SIZE],
                                            uint32_t ver, uint64_t req_id)
{
    memset(req, 0, QFP_ENROLL_CAPTURE_REQ_SIZE);
    qfp_put_le32(req + 0x00, QFP_CMD_ENROLL_CAPTURE_VER);
    qfp_put_le32(req + 0x04, ver);
    qfp_put_le64(req + 0x38, req_id);
}

static inline void qfp_build_enroll_commit(uint8_t req[QFP_ENROLL_COMMIT_REQ_SIZE],
                                           uint32_t ver, uint64_t req_id)
{
    memset(req, 0, QFP_ENROLL_COMMIT_REQ_SIZE);
    qfp_put_le32(req + 0x00, QFP_CMD_ENROLL_COMMIT_VER);
    qfp_put_le32(req + 0x04, ver);
    qfp_put_le64(req + 0x10, req_id);
}

static inline void qfp_build_enroll_cancel(uint8_t req[QFP_ENROLL_CANCEL_REQ_SIZE],
                                           uint32_t ver, uint64_t req_id)
{
    memset(req, 0, QFP_ENROLL_CANCEL_REQ_SIZE);
    qfp_put_le32(req + 0x00, QFP_CMD_ENROLL_CANCEL_VER);
    qfp_put_le32(req + 0x04, ver);
    qfp_put_le64(req + 0x08, req_id);
}

static inline int qfp_build_retrieve_enrollee(uint8_t req[QFP_RETRIEVE_ENROLLEE_REQ_SIZE],
                                              uint32_t ver, const char *user_id,
                                              uint64_t req_id)
{
    if (!user_id) return -EINVAL;
    size_t ulen = strlen(user_id);
    if (!ulen || ulen >= QFP_USER_ID_LEN) return -EINVAL;
    memset(req, 0, QFP_RETRIEVE_ENROLLEE_REQ_SIZE);
    qfp_put_le32(req + 0x00, QFP_CMD_RETRIEVE_ENROLLEE_VER);
    qfp_put_le32(req + 0x04, ver);
    memcpy(req + 0x08, user_id, ulen + 1);
    qfp_put_le64(req + 0x30, req_id);
    return 0;
}

static inline int qfp_build_identify_capture(uint8_t req[QFP_IDENTIFY_CAPTURE_REQ_SIZE],
                                             uint32_t ver, const char *user_id,
                                             uint64_t req_id)
{
    if (!user_id) return -EINVAL;
    size_t ulen = strlen(user_id);
    if (!ulen || ulen >= QFP_USER_ID_LEN) return -EINVAL;
    memset(req, 0, QFP_IDENTIFY_CAPTURE_REQ_SIZE);
    qfp_put_le32(req + 0x00, QFP_CMD_IDENTIFY_CAPTURE_VER);
    qfp_put_le32(req + 0x04, ver);
    memcpy(req + 0x50, user_id, ulen + 1);
    qfp_put_le64(req + 0xe0, req_id);
    return 0;
}

static inline int qfp_build_delete_finger(uint8_t req[QFP_DELETE_FINGER_REQ_SIZE],
                                          uint32_t ver, const char *user_id,
                                          uint32_t finger_id, uint64_t req_id)
{
    if (!user_id || !finger_id) return -EINVAL;
    size_t ulen = strlen(user_id);
    if (!ulen || ulen >= QFP_USER_ID_LEN) return -EINVAL;
    memset(req, 0, QFP_DELETE_FINGER_REQ_SIZE);
    qfp_put_le32(req + 0x00, QFP_CMD_DELETE_FINGER_VER);
    qfp_put_le32(req + 0x04, ver);
    memcpy(req + 0x08, user_id, ulen + 1);
    int n = snprintf((char *)req + 0x2d, QFP_FINGER_ID_LEN, "%u", finger_id);
    if (n <= 0 || (size_t)n >= QFP_FINGER_ID_LEN) return -EINVAL;
    qfp_put_le64(req + 0x40, req_id);
    return 0;
}

static inline void qfp_build_close_framework(uint8_t req[QFP_CLOSE_FRAMEWORK_REQ_SIZE],
                                             uint32_t ver, uint64_t req_id)
{
    memset(req, 0, QFP_CLOSE_FRAMEWORK_REQ_SIZE);
    qfp_put_le32(req + 0x00, QFP_CMD_CLOSE_FRAMEWORK_VER);
    qfp_put_le32(req + 0x04, ver);
    qfp_put_le64(req + 0x08, req_id);
}

/* --- Response parsers --- */

struct qfp_open_rsp {
    int32_t status;
    uint32_t version;
    uint32_t next_stage;
    uint32_t retry_count;
};

static inline int qfp_parse_open_framework_rsp(const uint8_t *rsp, size_t len,
                                               struct qfp_open_rsp *out)
{
    if (!rsp || !out || len < QFP_OPEN_FRAMEWORK_RSP_SIZE) return -EPROTO;
    out->status = qfp_get_le32s(rsp + 0x00);
    out->version = qfp_get_le32(rsp + 0x04);
    out->next_stage = qfp_get_le32(rsp + 0x94);
    out->retry_count = qfp_get_le32(rsp + 0x98);
    return 0;
}

static inline int qfp_parse_check_asic_rsp(const uint8_t *rsp, size_t len,
                                           int32_t *status_out, int32_t *asic_out)
{
    if (!rsp || !status_out || !asic_out || len < QFP_CHECK_ASIC_RSP_SIZE) return -EPROTO;
    *status_out = qfp_get_le32s(rsp + 0x00);
    *asic_out = qfp_get_le32s(rsp + 0x08);
    return 0;
}

static inline bool qfp_storage_status_ok(int32_t status)
{
    return status == QFP_STATUS_OK || status == QFP_STATUS_PERSIST_WRITE_FAILED ||
           status == QFP_STATUS_EMPTY_STORE;
}

static inline bool qfp_commit_status_ok(int32_t status)
{
    return status == QFP_STATUS_OK || status == QFP_STATUS_PERSIST_WRITE_FAILED;
}

static inline int qfp_parse_generate_challenge_rsp(const uint8_t *rsp, size_t len,
                                                   uint64_t *challenge_out)
{
    if (!rsp || !challenge_out || len < QFP_GEN_CHALLENGE_RSP_SIZE) return -EPROTO;
    int32_t status = qfp_get_le32s(rsp + 0x00);
    if (status != QFP_STATUS_OK) return -EIO;
    uint64_t ch = qfp_get_le64(rsp + 0x08);
    if (!ch) return -EPROTO;
    *challenge_out = ch;
    return 0;
}

static inline int qfp_parse_enroll_begin_rsp(const uint8_t *rsp, size_t len,
                                             uint32_t *finger_id_out)
{
    if (!rsp || !finger_id_out || len < QFP_ENROLL_BEGIN_RSP_SIZE) return -EPROTO;
    int32_t status = qfp_get_le32s(rsp + 0x00);
    if (status != QFP_STATUS_OK) return -EIO;
    uint32_t num = qfp_get_le32(rsp + 0x08);
    if (num != 1) return -EPROTO;
    return qfp_parse_finger_id((const char *)rsp + 0x0c, QFP_FINGER_ID_LEN, finger_id_out);
}

struct qfp_enroll_capture_rsp {
    int32_t status;
    int8_t result;
    int8_t info;
    uint8_t progress;
    uint8_t coverage;
    uint8_t remaining;
    int32_t retry;
    enum qfp_enroll_outcome outcome;
};

static inline int qfp_parse_enroll_capture_rsp(const uint8_t *rsp, size_t len,
                                               struct qfp_enroll_capture_rsp *out)
{
    if (!rsp || !out || len < QFP_ENROLL_CAPTURE_RSP_SIZE) return -EPROTO;
    memset(out, 0, sizeof(*out));
    out->status = qfp_get_le32s(rsp + 0x00);
    if (out->status != QFP_STATUS_OK) return -EIO;
    out->result = (int8_t)rsp[0x08];
    out->info = (int8_t)rsp[0x09];
    out->progress = rsp[0x0a];
    out->coverage = rsp[0x0b];
    out->remaining = rsp[0x0c];
    out->retry = qfp_get_le32s(rsp + 0x10);
    if (out->result == 1) {
        if (out->remaining != 0) return -EPROTO;
        out->outcome = QFP_ENROLL_COMPLETE;
    } else if (out->result == 2) {
        if (out->remaining > 100) return -EPROTO;
        out->outcome = out->remaining == 0 ? QFP_ENROLL_COMPLETE : QFP_ENROLL_CONTINUE;
    } else {
        out->outcome = QFP_ENROLL_RETRY;
    }
    return 0;
}

static inline int qfp_parse_retrieve_enrollee_rsp(const uint8_t *rsp, size_t len,
                                                  uint32_t ids[QFP_MAX_FINGERS],
                                                  uint32_t *count_out)
{
    if (!rsp || !ids || !count_out || len < QFP_RETRIEVE_ENROLLEE_RSP_SIZE) return -EPROTO;
    int32_t status = qfp_get_le32s(rsp + 0x00);
    if (status != QFP_STATUS_OK) return -EIO;
    uint8_t num = rsp[0x88];
    if (num > QFP_MAX_FINGERS) return -EPROTO;
    uint32_t parsed[QFP_MAX_FINGERS] = {0};
    for (uint32_t i = 0; i < num; i++) {
        uint32_t id = 0;
        if (qfp_parse_finger_id((const char *)rsp + 0x38 + i * QFP_FINGER_ID_LEN,
                                QFP_FINGER_ID_LEN, &id))
            return -EPROTO;
        for (uint32_t j = 0; j < i; j++)
            if (parsed[j] == id) return -EPROTO;
        parsed[i] = id;
    }
    memcpy(ids, parsed, sizeof(parsed));
    *count_out = num;
    return 0;
}

struct qfp_identify_rsp {
    int32_t status;
    int32_t match_result;
    int32_t retry;
    uint32_t finger_id;
    enum qfp_identify_outcome outcome;
};

static inline int qfp_parse_identify_capture_rsp(const uint8_t *rsp, size_t len,
                                                 const char *expected_user,
                                                 struct qfp_identify_rsp *out)
{
    if (!rsp || !expected_user || !out || len < QFP_IDENTIFY_CAPTURE_RSP_SIZE) return -EPROTO;
    memset(out, 0, sizeof(*out));
    out->status = qfp_get_le32s(rsp + 0x00);
    if (out->status != QFP_STATUS_OK) return -EIO;
    out->match_result = qfp_get_le32s(rsp + 0x08);
    out->retry = qfp_get_le32s(rsp + 0x44);
    if (out->match_result == 1) {
        size_t ulen = 0;
        if (!qfp_cstr_bounded((const char *)rsp + 0x0c, QFP_USER_ID_LEN, &ulen) ||
            strcmp((const char *)rsp + 0x0c, expected_user) != 0)
            return -EPROTO;
        if (qfp_parse_finger_id((const char *)rsp + 0x31, QFP_FINGER_ID_LEN, &out->finger_id))
            return -EPROTO;
        out->outcome = QFP_IDENTIFY_MATCH;
    } else if (out->match_result == -1 || out->match_result == -12) {
        out->outcome = QFP_IDENTIFY_NO_MATCH;
    } else {
        out->outcome = QFP_IDENTIFY_RETRY;
    }
    return 0;
}

#endif
