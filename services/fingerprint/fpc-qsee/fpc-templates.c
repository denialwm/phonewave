// SPDX-License-Identifier: LGPL-2.1-or-later
#include <errno.h>
#include <stdio.h>
#include <string.h>

#include "fpc-templates.h"

static bool fpcliu(const struct fpc_tac *t)
{
	return t->protocol == FPC_PROTOCOL_1264;
}

static size_t payload_offset(const struct fpc_tac *t)
{
	return fpcliu(t) ? 8 : 12;
}

/* The biometric commands from begin-enrol through delete are shifted by
 * one in fpcliu, whose command zero initializes the biometric subsystem. */
static int biometric(struct fpc_tac *t, uint32_t cmd,
		     const void *in, size_t in_len, void *out, size_t out_len)
{
	return fpc_tac_command_at(t, FPC_GROUP_BIOMETRIC, cmd + fpcliu(t),
				  payload_offset(t), in, in_len, out, out_len);
}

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

int fpc_enrol_sample_code(const struct fpc_tac *t, int32_t status, uint32_t remaining)
{
	if (fpcliu(t))
		return status >= 0 && (!status || remaining) ? 0 : 3;
	/* UFW1 has one retry code, including a repeated-area sample. */
	return fpc_sample_code(status) == 0 ? 0 : 3;
}

static int string_command(struct fpc_tac *t, uint32_t cmd, const char *text)
{
	uint8_t in[FPC_QSEE_PAGE_SIZE - 12];
	size_t len = strlen(text) + 1;
	uint32_t length;

	if (len > sizeof(in) - 4)
		return -EINVAL;
	length = (uint32_t)len;
	memcpy(in, &length, sizeof(length));
	memcpy(in + 4, text, len);
	return fpc_tac_command(t, FPC_GROUP_STRING, cmd, in, 4 + len, NULL, 0);
}

/* Both applications put blob lengths at +12 and bytes at +16. */
static int blob_command(struct fpc_tac *t, uint32_t cmd,
			const uint8_t *data, size_t len)
{
	uint8_t in[FPC_QSEE_PAGE_SIZE - 12] = {0};
	uint32_t length;
	int ret;

	if (len > sizeof(in) - 4 || (len && !data))
		return -EINVAL;
	length = (uint32_t)len;
	memcpy(in, &length, sizeof(length));
	if (len)
		memcpy(in + 4, data, len);
	ret = fpc_tac_command(t, FPC_GROUP_SESSION, cmd, in, 4 + len, NULL, 0);
	explicit_bzero(in, sizeof(in));
	return ret ? -EIO : 0;
}

int fpc_challenge(struct fpc_tac *t, uint64_t *challenge)
{
	uint8_t page[FPC_QSEE_PAGE_SIZE];
	int ret = fpc_tac_command(t, FPC_GROUP_SESSION, 2, NULL, 0, page, sizeof(page));

	if (ret)
		return ret < 0 ? ret : -EIO;
	memcpy(challenge, page + (fpcliu(t) ? 8 : 16), sizeof(*challenge));
	return *challenge ? 0 : -EPROTO;
}

int fpc_token(struct fpc_tac *t, const uint8_t *token, size_t len)
{
	return blob_command(t, 3, token, len);
}

int fpc_token_key(struct fpc_tac *t, const uint8_t *key, size_t len)
{
	return blob_command(t, 5, key, len);
}

int fpc_db_load(struct fpc_tac *t, const char *path)
{
	int status = string_command(t, 11, path);

	if (!status)
		return 0;
	return status == 8 ? 1 : status < 0 ? status : -EIO;
}

int fpc_db_store(struct fpc_tac *t, const char *path)
{
	int ret = string_command(t, 12, path);

	return ret ? -EIO : 0;
}

int fpc_load_empty(struct fpc_tac *t)
{
	int ret = biometric(t, 6, NULL, 0, NULL, 0);

	return ret ? -EIO : 0;
}

int fpc_begin(struct fpc_tac *t)
{
	int ret = biometric(t, 0, NULL, 0, NULL, 0);

	return ret ? -EIO : 0;
}

int fpc_enrol(struct fpc_tac *t, uint32_t *remaining)
{
	uint8_t page[FPC_QSEE_PAGE_SIZE];
	int ret = biometric(t, 1, NULL, 0, page, sizeof(page));

	if (ret < 0)
		return ret;
	if (remaining)
		memcpy(remaining, page + payload_offset(t), sizeof(*remaining));
	return ret;
}

int fpc_end(struct fpc_tac *t, uint32_t *id)
{
	uint8_t page[FPC_QSEE_PAGE_SIZE];
	int ret = biometric(t, 2, NULL, 0, page, sizeof(page));

	if (ret)
		return ret < 0 ? ret : -EIO;
	if (id)
		memcpy(id, page + (fpcliu(t) ? 8 : 16), sizeof(*id));
	return 0;
}

int fpc_identify(struct fpc_tac *t, uint32_t *id)
{
	uint8_t page[FPC_QSEE_PAGE_SIZE];
	uint32_t candidate;
	int ret = biometric(t, 3, NULL, 0, page, sizeof(page));

	if (id)
		*id = 0;
	if (ret)
		return ret < 0 ? ret : -ENOENT;
	memcpy(&candidate, page + payload_offset(t), sizeof(candidate));
	if (!candidate)
		return -ENOENT;
	if (fpcliu(t)) {
		uint32_t len = 69;
		uint64_t challenge;

		/* The signed app binds the match to this verification challenge. */
		if (!t->auth_challenge)
			return -EACCES;
		ret = fpc_tac_command(t, FPC_GROUP_SESSION, 4, &len, sizeof(len),
				      page, sizeof(page));
		memcpy(&challenge, page + 17, sizeof(challenge));
		if (ret || page[16] || challenge != t->auth_challenge)
			ret = -EACCES;
		explicit_bzero(page, sizeof(page));
		if (ret)
			return ret;
		ret = fpc_tac_command(t, FPC_GROUP_BIOMETRIC, 5, NULL, 0,
				      page, sizeof(page));
		if (ret)
			return ret < 0 ? ret : -EIO;
		memcpy(&len, page + 8, sizeof(len));
		t->db_dirty |= len != 0;
	}
	if (id)
		*id = candidate;
	return 0;
}

int fpc_list(struct fpc_tac *t, uint32_t *ids, size_t max, size_t *count)
{
	uint8_t page[FPC_QSEE_PAGE_SIZE];
	uint32_t limit, found;
	size_t i, offset = payload_offset(t);
	int ret;

	*count = 0;
	if (max > FPC_TEMPLATE_LIMIT)
		return -EINVAL;
	limit = (uint32_t)max;
	ret = biometric(t, 7, &limit, sizeof(limit), page, sizeof(page));
	if (ret)
		return ret < 0 ? ret : -EIO;
	memcpy(&found, page + offset, sizeof(found));
	if (found > max)
		return -EPROTO;
	for (i = 0; i < found; i++) {
		memcpy(&ids[i], page + offset + 4 + 4 * i, sizeof(ids[i]));
		if (!ids[i])
			return -EPROTO;
		for (size_t j = 0; j < i; j++)
			if (ids[j] == ids[i])
				return -EPROTO;
	}
	*count = found;
	return 0;
}

int fpc_delete(struct fpc_tac *t, uint32_t id)
{
	int ret = biometric(t, 8, &id, sizeof(id), NULL, 0);

	return ret ? -EIO : 0;
}

int fpc_load_instance_data(struct fpc_tac *t)
{
	int ret = fpc_tac_command(t, FPC_GROUP_BIOMETRIC, 19, NULL, 0, NULL, 0);
	uint32_t gid = 0;

	if (ret)
		return ret < 0 ? ret : -EIO;
	ret = fpc_tac_command(t, FPC_GROUP_BIOMETRIC, 10, &gid, sizeof(gid), NULL, 0);
	return ret ? -EIO : 0;
}

int fpc_set_active_set(struct fpc_tac *t, uint32_t set)
{
	int ret = fpc_tac_command_at(t, FPC_GROUP_BIOMETRIC, fpcliu(t) ? 20 : 9,
				     payload_offset(t), &set, sizeof(set), NULL, 0);

	return ret ? -EIO : 0;
}
