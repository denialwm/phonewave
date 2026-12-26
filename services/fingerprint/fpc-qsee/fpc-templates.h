// SPDX-License-Identifier: LGPL-2.1-or-later
/* The trusted application's biometric and template API, and the database
 * commands that go through the file service. Response offsets follow the
 * command catalogue verified on the phone: a status at +8 everywhere, the
 * enrol countdown at +12, identifiers and the challenge at +16, and the
 * string commands' length at +12 with the text at +16. */
#ifndef FPC_TEMPLATES_H
#define FPC_TEMPLATES_H

#include <stddef.h>
#include <stdint.h>

#include "fpc-tac.h"

#define FPC_TEMPLATE_LIMIT 5
/* The application only accepts its database under the Android vendor_de
 * user directory; the file service roots that under the storage directory. */
#define FPC_DB_PATH "/data/vendor_de/0/fpdata/user.db"

/* The enrol statuses the HAL distinguishes: 1 and 5 accepted a sample,
 * 6 the same area again, 0 the enrollment is complete. */
int fpc_sample_code(int32_t status);

int fpc_challenge(struct fpc_tac *t, uint64_t *challenge);
int fpc_token(struct fpc_tac *t, const uint8_t *token, size_t len);
/* keymaster64's token key, wrapped for this application, which it unwraps
 * and then checks tokens with. */
int fpc_token_key(struct fpc_tac *t, const uint8_t *key, size_t len);
int fpc_db_load(struct fpc_tac *t, const char *path);
int fpc_db_store(struct fpc_tac *t, const char *path);
int fpc_load_empty(struct fpc_tac *t);
int fpc_load_instance_data(struct fpc_tac *t);

int fpc_begin(struct fpc_tac *t);
/* Returns the TA's enrol status; remaining is the countdown at +12. */
int fpc_enrol(struct fpc_tac *t, uint32_t *remaining);
int fpc_end(struct fpc_tac *t, uint32_t *id);
int fpc_identify(struct fpc_tac *t, uint32_t *id);
int fpc_list(struct fpc_tac *t, uint32_t *ids, size_t max, size_t *count);
int fpc_delete(struct fpc_tac *t, uint32_t id);
int fpc_set_active_set(struct fpc_tac *t, uint32_t set);

#endif
