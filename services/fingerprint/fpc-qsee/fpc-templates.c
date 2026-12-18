// SPDX-License-Identifier: LGPL-2.1-or-later
#include <errno.h>
#include <stdio.h>
#include <string.h>

#include "fpc-templates.h"

int fpc_sample_code(int32_t status)
{
	switch (status) {
	case 0:
	case 1:
	case 5:
		return 0;
	case 6:
		return 6;
	default:
		return 3;
	}
}

/* A string command: len (including NUL) at +12, text at +16. */
static int string_command(struct fpc_tac *t, uint32_t cmd, const char *text,
			  uint8_t *page, size_t page_len)
{
	uint8_t in[FPC_QSEE_PAGE_SIZE];
	uint32_t len = (uint32_t)strlen(text) + 1;

	if (4 + len > sizeof(in))
		return -EINVAL;
	memcpy(in, &len, sizeof(len));
	memcpy(in + 4, text, len);
	return fpc_tac_command(t, FPC_GROUP_STRING, cmd, in, 4 + len, page, page_len);
}

/* A blob command: len at +12, bytes at +16. */
static int blob_command(struct fpc_tac *t, uint32_t group, uint32_t cmd,
			const uint8_t *data, size_t len)
{
	uint8_t page[FPC_QSEE_PAGE_SIZE];
	uint8_t in[FPC_QSEE_PAGE_SIZE];
	uint32_t blen = (uint32_t)len;
	int ret;

	if (4 + len > sizeof(in))
		return -EINVAL;
	memcpy(in, &blen, sizeof(blen));
	memcpy(in + 4, data, len);
	ret = fpc_tac_command(t, group, cmd, in, 4 + len, page, sizeof(page));
	if (ret < 0)
		return ret;
	return fpc_tac_ta_status(page) ? -EIO : 0;
}

int fpc_challenge(struct fpc_tac *t, uint64_t *challenge)
{
	uint8_t page[FPC_QSEE_PAGE_SIZE];
	int ret;

	ret = fpc_tac_command(t, FPC_GROUP_SESSION, 2, NULL, 0, page, sizeof(page));
	if (ret < 0)
		return ret;
	if (fpc_tac_ta_status(page))
		return -EIO;
	memcpy(challenge, page + 16, sizeof(*challenge));
	return 0;
}

int fpc_token(struct fpc_tac *t, const uint8_t *token, size_t len)
{
	return blob_command(t, FPC_GROUP_SESSION, 3, token, len);
}

int fpc_token_key(struct fpc_tac *t, const uint8_t *key, size_t len)
{
	return blob_command(t, FPC_GROUP_SESSION, 5, key, len);
}

/* The database path travels as a string command; the TA fetches the file
 * itself through the file-service listener. Returns 0 when it loaded, 1 when
 * the database is missing (the caller then loads an empty one), negative on
 * error. */
int fpc_db_load(struct fpc_tac *t, const char *path)
{
	uint8_t page[FPC_QSEE_PAGE_SIZE];
	int32_t status;
	int ret;

	ret = string_command(t, 11, path, page, sizeof(page));
	if (ret < 0)
		return ret;
	status = fpc_tac_ta_status(page);
	if (status == 0)
		return 0;
	if (status == 8)
		return 1;
	return -EIO;
}

int fpc_db_store(struct fpc_tac *t, const char *path)
{
	uint8_t page[FPC_QSEE_PAGE_SIZE];
	int ret;

	ret = string_command(t, 12, path, page, sizeof(page));
	if (ret < 0)
		return ret;
	return fpc_tac_ta_status(page) ? -EIO : 0;
}

/* Create an empty template database when there is no stored copy yet. */
int fpc_load_empty(struct fpc_tac *t)
{
	uint8_t page[FPC_QSEE_PAGE_SIZE];
	int ret;

	ret = fpc_tac_command(t, FPC_GROUP_BIOMETRIC, 6, NULL, 0,
			      page, sizeof(page));
	if (ret < 0)
		return ret;
	return fpc_tac_ta_status(page) ? -EIO : 0;
}

int fpc_begin(struct fpc_tac *t)
{
	uint8_t page[FPC_QSEE_PAGE_SIZE];
	int ret = fpc_tac_command(t, FPC_GROUP_BIOMETRIC, 0, NULL, 0, page, sizeof(page));

	if (ret < 0)
		return ret;
	return fpc_tac_ta_status(page) ? -EIO : 0;
}

int fpc_enrol(struct fpc_tac *t, uint32_t *remaining)
{
	uint8_t page[FPC_QSEE_PAGE_SIZE];
	int ret = fpc_tac_command(t, FPC_GROUP_BIOMETRIC, 1, NULL, 0, page, sizeof(page));

	if (ret < 0)
		return ret;
	if (remaining)
		memcpy(remaining, page + 12, sizeof(*remaining));
	return fpc_tac_ta_status(page);
}

int fpc_end(struct fpc_tac *t, uint32_t *id)
{
	uint8_t page[FPC_QSEE_PAGE_SIZE];
	int ret = fpc_tac_command(t, FPC_GROUP_BIOMETRIC, 2, NULL, 0, page, sizeof(page));
	int32_t ts;

	if (ret < 0)
		return ret;
	ts = fpc_tac_ta_status(page);
	if (id)
		memcpy(id, page + 16, sizeof(*id));
	return ts ? -EIO : 0;
}

int fpc_identify(struct fpc_tac *t, uint32_t *id)
{
	uint8_t page[FPC_QSEE_PAGE_SIZE];
	int ret = fpc_tac_command(t, FPC_GROUP_BIOMETRIC, 3, NULL, 0, page, sizeof(page));

	if (ret < 0)
		return ret;
	/* A nonzero status is a no-match (or a failure): the identifier word
	 * is not a match then, whatever it holds. */
	if (fpc_tac_ta_status(page))
		return -ENOENT;
	/* The matched template's identifier is at +0xc in the response, the
	 * same word the end response carries it in; +0x10 holds a score. */
	if (id)
		memcpy(id, page + 12, sizeof(*id));
	return 0;
}

int fpc_list(struct fpc_tac *t, uint32_t *ids, size_t max, size_t *count)
{
	uint8_t page[FPC_QSEE_PAGE_SIZE];
	uint32_t limit = (uint32_t)max;
	size_t i;
	uint32_t found;
	int ret;

	ret = fpc_tac_command(t, FPC_GROUP_BIOMETRIC, 7, &limit, sizeof(limit),
			      page, sizeof(page));
	if (ret < 0)
		return ret;
	if (fpc_tac_ta_status(page))
		return -EIO;
	memcpy(&found, page + 12, sizeof(found));
	if (found > max)
		return -EIO;
	for (i = 0; i < found; i++)
		memcpy(&ids[i], page + 16 + 4 * i, sizeof(ids[i]));
	*count = found;
	return 0;
}

/* Biometric 8 deletes a template of the active set; 9 is not a delete,
 * it makes its argument the active fingerprint set. */
int fpc_delete(struct fpc_tac *t, uint32_t id)
{
	uint8_t page[FPC_QSEE_PAGE_SIZE];
	int ret = fpc_tac_command(t, FPC_GROUP_BIOMETRIC, 8, &id, sizeof(id),
				  page, sizeof(page));

	if (ret < 0)
		return ret;
	return fpc_tac_ta_status(page) ? -EIO : 0;
}

/* The application's per-device instance data (its template key material)
 * and the active group: the stock HAL runs this pair after every database
 * load or fresh start. */
int fpc_load_instance_data(struct fpc_tac *t)
{
	uint8_t page[FPC_QSEE_PAGE_SIZE];
	uint32_t gid = 0;
	int ret = fpc_tac_command(t, FPC_GROUP_BIOMETRIC, 19, NULL, 0,
				  page, sizeof(page));

	if (ret < 0)
		return ret;
	if (fpc_tac_ta_status(page))
		return -EIO;
	ret = fpc_tac_command(t, FPC_GROUP_BIOMETRIC, 10, &gid, sizeof(gid),
			      page, sizeof(page));
	if (ret < 0)
		return ret;
	return fpc_tac_ta_status(page) ? -EIO : 0;
}

/* Enrolment files a template under the active set, and list, identify
 * and delete only see that set. It lives in the application's memory, so
 * a reloaded application starts on its default. */
int fpc_set_active_set(struct fpc_tac *t, uint32_t set)
{
	uint8_t page[FPC_QSEE_PAGE_SIZE];
	int ret = fpc_tac_command(t, FPC_GROUP_BIOMETRIC, 9, &set, sizeof(set),
				  page, sizeof(page));

	if (ret < 0)
		return ret;
	return fpc_tac_ta_status(page) ? -EIO : 0;
}
