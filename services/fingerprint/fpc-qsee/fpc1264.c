// SPDX-License-Identifier: LGPL-2.1-or-later
#ifndef _GNU_SOURCE
#define _GNU_SOURCE
#endif
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/random.h>
#include <sys/stat.h>
#include <unistd.h>

#include "fpc1264.h"
#include "fpc-templates.h"

#define FPC_DB_FILE "user_0.db"
#define FPC_DB_MAX (16u * 1024u * 1024u)
#define FPC_DB_CHUNK (FPC_QSEE_PAGE_SIZE - 16u)
#define FPC_GROUP_DATABASE 4

static int storage_open(const char *storage)
{
	struct stat st;
	int fd;

	if (mkdir(storage, 0700) && errno != EEXIST)
		return -errno;
	fd = open(storage, O_RDONLY | O_DIRECTORY | O_CLOEXEC | O_NOFOLLOW);
	if (fd < 0)
		return -errno;
	if (fstat(fd, &st) || st.st_uid != geteuid() || (st.st_mode & 022)) {
		close(fd);
		return -EACCES;
	}
	return fd;
}

static int transfer_finish(struct fpc_tac *t)
{
	int ret = fpc_tac_command(t, FPC_GROUP_DATABASE, 15, NULL, 0, NULL, 0);

	return ret < 0 ? ret : 0;
}

static int transfer_begin(struct fpc_tac *t, bool load, uint32_t total)
{
	uint32_t request[] = {load, total};
	int ret;

	ret = fpc_tac_command(t, FPC_GROUP_DATABASE, 14, request, sizeof(request), NULL, 0);
	if (ret < 0) {
		transfer_finish(t);
		ret = fpc_tac_command(t, FPC_GROUP_DATABASE, 14, request,
				      sizeof(request), NULL, 0);
	}
	return ret < 0 ? ret : 0;
}

static int transfer(struct fpc_tac *t, int fd, uint32_t total, bool load)
{
	uint8_t input[FPC_QSEE_PAGE_SIZE - 12] = {0};
	uint8_t page[FPC_QSEE_PAGE_SIZE] = {0};
	uint32_t remaining = total;
	int ret, finish;

	ret = transfer_begin(t, load, total);
	if (ret)
		return ret;
	while (remaining) {
		uint32_t chunk = remaining < FPC_DB_CHUNK ? remaining : FPC_DB_CHUNK;
		size_t done = 0;

		memcpy(input, &chunk, sizeof(chunk));
		if (load) {
			while (done < chunk) {
				ssize_t n = read(fd, input + 4 + done, chunk - done);

				if (n < 0 && errno == EINTR)
					continue;
				if (n <= 0) {
					ret = n < 0 ? -errno : -EIO;
					goto out;
				}
				done += (size_t)n;
			}
		}
		ret = fpc_tac_command(t, FPC_GROUP_DATABASE, load ? 17 : 16,
				      input, load ? chunk + 4 : 4,
				      page, sizeof(page));
		if (ret < 0 || (uint32_t)ret != remaining - chunk) {
			ret = ret < 0 ? ret : -EPROTO;
			goto out;
		}
		if (!load) {
			while (done < chunk) {
				ssize_t n = write(fd, page + 16 + done, chunk - done);

				if (n < 0 && errno == EINTR)
					continue;
				if (n <= 0) {
					ret = n < 0 ? -errno : -EIO;
					goto out;
				}
				done += (size_t)n;
			}
		}
		remaining -= chunk;
	}
	ret = 0;
out:
	finish = transfer_finish(t);
	explicit_bzero(input, sizeof(input));
	explicit_bzero(page, sizeof(page));
	return ret ? ret : finish;
}

int fpc1264_db_load(struct fpc_tac *t, const char *storage)
{
	struct stat st;
	int dir, fd, ret;
	bool loaded = false;

	dir = storage_open(storage);
	if (dir < 0)
		return dir;
	fd = openat(dir, FPC_DB_FILE, O_RDONLY | O_CLOEXEC | O_NOFOLLOW | O_NONBLOCK);
	ret = fd < 0 ? -errno : 0;
	close(dir);
	if (fd < 0) {
		if (ret != -ENOENT)
			return ret;
		ret = fpc_load_empty(t);
	} else {
		if (fstat(fd, &st)) {
			ret = -errno;
		} else if (!S_ISREG(st.st_mode) || st.st_uid != geteuid() ||
			   (st.st_mode & 077) || st.st_nlink != 1) {
			ret = -EACCES;
		} else if (st.st_size < 0 || st.st_size > FPC_DB_MAX) {
			ret = -EFBIG;
		} else if (!st.st_size) {
			ret = fpc_load_empty(t);
		} else {
			ret = transfer(t, fd, (uint32_t)st.st_size, true);
			loaded = !ret;
		}
		close(fd);
	}
	if (!ret) {
		ret = fpc_tac_command(t, FPC_GROUP_BIOMETRIC, 10, NULL, 0, NULL, 0);
		if (!ret && loaded)
			ret = fpc_tac_command(t, FPC_GROUP_BIOMETRIC, 19, NULL, 0, NULL, 0);
	}
	if (ret < 0)
		return ret;
	return ret ? -EIO : 0;
}

int fpc1264_db_store(struct fpc_tac *t, const char *storage)
{
	uint8_t page[FPC_QSEE_PAGE_SIZE];
	uint32_t total;
	char temporary[64];
	int dir, fd, ret;

	ret = fpc_tac_command(t, FPC_GROUP_DATABASE, 6, NULL, 0, page, sizeof(page));
	if (ret < 0)
		return ret;
	memcpy(&total, page + 12, sizeof(total));
	if (total > FPC_DB_MAX)
		return -EFBIG;
	dir = storage_open(storage);
	if (dir < 0)
		return dir;
	snprintf(temporary, sizeof(temporary), ".%s.%ld", FPC_DB_FILE, (long)getpid());
	fd = openat(dir, temporary, O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC | O_NOFOLLOW, 0600);
	if (fd < 0) {
		ret = -errno;
		goto out;
	}
	ret = total ? transfer(t, fd, total, false) : 0;
	if (!ret && fsync(fd))
		ret = -errno;
	if (close(fd) && !ret)
		ret = -errno;
	if (!ret && renameat(dir, temporary, dir, FPC_DB_FILE))
		ret = -errno;
	if (!ret && fsync(dir))
		ret = -errno;
	if (ret)
		unlinkat(dir, temporary, 0);
	else
		t->db_dirty = false;
out:
	close(dir);
	return ret;
}

int fpc1264_verify_begin(struct fpc_tac *t)
{
	uint64_t challenge = 0;
	int ret;

	t->auth_challenge = 0;
	do {
		ssize_t n = getrandom(&challenge, sizeof(challenge), 0);

		if (n < 0 && errno == EINTR)
			continue;
		if (n != sizeof(challenge))
			return n < 0 ? -errno : -EIO;
	} while (!challenge);
	ret = fpc_tac_command_at(t, FPC_GROUP_SESSION, 1, 8,
				 &challenge, sizeof(challenge), NULL, 0);
	if (ret)
		return ret < 0 ? ret : -EIO;
	t->auth_challenge = challenge;
	return 0;
}

int fpc1264_wait_lift(struct fpc_tac *t, volatile sig_atomic_t *stop)
{
	int ret = fpc_tac_command(t, FPC_GROUP_SENSOR, 1, NULL, 0, NULL, 0);

	if (ret)
		return ret > 0 ? 0 : ret;
	ret = fpc_wait_irq(t, 0);
	if (ret && ret != -ETIMEDOUT)
		return ret;
	for (unsigned attempt = 0; attempt < 50 && !*stop; attempt++) {
		ret = fpc_tac_command(t, FPC_GROUP_SENSOR, 2, NULL, 0, NULL, 0);
		if (ret)
			return ret < 0 ? ret : -EIO;
		ret = fpc_wait_irq(t, 200);
		if (ret && ret != -ETIMEDOUT)
			return ret;
		ret = fpc_tac_command(t, FPC_GROUP_SENSOR, 11, NULL, 0, NULL, 0);
		if (ret < 0)
			return ret;
		if (!ret)
			continue;
		ret = fpc_tac_command(t, FPC_GROUP_SENSOR, 1, NULL, 0, NULL, 0);
		if (ret)
			return ret > 0 ? 0 : ret;
		usleep(50000);
	}
	return *stop ? -ECANCELED : -ETIMEDOUT;
}
