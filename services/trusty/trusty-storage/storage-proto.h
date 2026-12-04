/* SPDX-License-Identifier: Apache-2.0 */
/* The Trusty secure storage proxy protocol, after the Android Open Source
 * Project's trusty/lib interface/storage/storage.h (Copyright 2015-2016 The
 * Android Open Source Project, Apache License 2.0). Only what the proxy
 * serves is here. */
#ifndef TRUSTY_STORAGE_PROTO_H
#define TRUSTY_STORAGE_PROTO_H
#include <stdint.h>

#define STORAGE_DISK_PROXY_PORT "com.android.trusty.storage.proxy"

enum storage_cmd {
    STORAGE_RESP_BIT = 1,
    STORAGE_FILE_DELETE = 1 << 1,
    STORAGE_FILE_OPEN = 2 << 1,
    STORAGE_FILE_CLOSE = 3 << 1,
    STORAGE_FILE_READ = 4 << 1,
    STORAGE_FILE_WRITE = 5 << 1,
    STORAGE_FILE_GET_SIZE = 6 << 1,
    STORAGE_FILE_SET_SIZE = 7 << 1,
    STORAGE_RPMB_SEND = 8 << 1,
    STORAGE_END_TRANSACTION = 9 << 1,
    STORAGE_FILE_MOVE = 10 << 1,
    STORAGE_FILE_LIST = 11 << 1,
    STORAGE_FILE_GET_MAX_SIZE = 12 << 1,
};

enum storage_err {
    STORAGE_NO_ERROR = 0,
    STORAGE_ERR_GENERIC = 1,
    STORAGE_ERR_NOT_VALID = 2,
    STORAGE_ERR_UNIMPLEMENTED = 3,
    STORAGE_ERR_ACCESS = 4,
    STORAGE_ERR_NOT_FOUND = 5,
    STORAGE_ERR_EXIST = 6,
    STORAGE_ERR_TRANSACT = 7,
    STORAGE_ERR_SYNC_FAILURE = 8,
    STORAGE_ERR_NOT_ALLOWED = 9,
    STORAGE_ERR_CORRUPTED = 10,
    STORAGE_ERR_FS_REPAIRED = 11,
};

#define STORAGE_FILE_OPEN_CREATE (1U << 0)
#define STORAGE_FILE_OPEN_CREATE_EXCLUSIVE (1U << 1)
#define STORAGE_FILE_OPEN_TRUNCATE (1U << 2)
#define STORAGE_FILE_OPEN_MASK 7U

enum storage_msg_flag {
    STORAGE_MSG_FLAG_BATCH = 0x1,
    STORAGE_MSG_FLAG_PRE_COMMIT = 0x2,
    STORAGE_MSG_FLAG_POST_COMMIT = 0x4,
    STORAGE_MSG_FLAG_PRE_COMMIT_CHECKPOINT = 0x8,
    STORAGE_MSG_FLAG_TRANSACT_CHECKPOINT = 0x10,
    STORAGE_MSG_FLAG_FS_REPAIRED_ACK = 0x20,
};

struct storage_msg {
    uint32_t cmd;
    uint32_t op_id;
    uint32_t flags;
    uint32_t size;
    int32_t result;
    uint32_t reserved;
} __attribute__((packed));

struct storage_file_delete_req { uint32_t flags; } __attribute__((packed));
struct storage_file_open_req { uint32_t flags; } __attribute__((packed));
struct storage_file_open_resp { uint32_t handle; } __attribute__((packed));
struct storage_file_close_req { uint32_t handle; } __attribute__((packed));
struct storage_file_read_req {
    uint32_t handle;
    uint32_t size;
    uint64_t offset;
} __attribute__((packed));
struct storage_file_write_req {
    uint64_t offset;
    uint32_t handle;
    uint32_t reserved;
} __attribute__((packed));
struct storage_file_get_size_req { uint32_t handle; } __attribute__((packed));
struct storage_file_get_size_resp { uint64_t size; } __attribute__((packed));
struct storage_file_set_size_req {
    uint64_t size;
    uint32_t handle;
} __attribute__((packed));
struct storage_file_get_max_size_req { uint32_t handle; } __attribute__((packed));
struct storage_file_get_max_size_resp { uint64_t max_size; } __attribute__((packed));
struct storage_rpmb_send_req {
    uint32_t reliable_write_size;
    uint32_t write_size;
    uint32_t read_size;
    uint32_t reserved;
} __attribute__((packed));
#endif
