/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* QSEECOM File System listener service (id 0xa) for FPC trusted applications.
 * The message layout is the opaque subset of Qualcomm MinkIPC's fs_msg.h the
 * FPC1264 TA uses; paths are resolved beneath one private root directory. */
#include "secure-storage.h"
#include <errno.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

#define FS_NAME_SIZE 256u
#define FS_DATA_SIZE 20000u
#define FS_HANDLE_BASE 3
#define FS_MAX_HANDLES 64

enum fs_command {
	FS_OPEN = 0x202,
	FS_CREAT = 0x206,
	FS_READ = 0x207,
	FS_WRITE = 0x208,
	FS_CLOSE = 0x209,
	FS_LSEEK = 0x20a,
	FS_UNLINK = 0x20c,
	FS_RMDIR = 0x20d,
	FS_MKDIR = 0x210,
	FS_REMOVE = 0x213,
	FS_SYNC = 0x216,
	FS_RENAME = 0x217,
	FS_GET_ERRNO = 0x21c,
	FS_END = 0x21d,
};

struct fs_path_request {
	uint32_t command;
	char pathname[FS_NAME_SIZE];
} __attribute__((packed));

struct fs_open_request {
	uint32_t command;
	char pathname[FS_NAME_SIZE];
	int32_t flags;
} __attribute__((packed));

struct fs_create_request {
	uint32_t command;
	char pathname[FS_NAME_SIZE];
	uint32_t mode;
} __attribute__((packed));

struct fs_fd_request {
	uint32_t command;
	int32_t fd;
} __attribute__((packed));

struct fs_read_request {
	uint32_t command;
	int32_t fd;
	uint32_t count;
} __attribute__((packed));

struct fs_read_response {
	uint32_t command;
	uint8_t data[FS_DATA_SIZE];
	int32_t result;
} __attribute__((packed));

struct fs_write_request {
	uint32_t command;
	int32_t fd;
	uint8_t data[FS_DATA_SIZE];
	uint32_t count;
} __attribute__((packed));

struct fs_lseek_request {
	uint32_t command;
	int32_t fd;
	int32_t offset;
	int32_t whence;
} __attribute__((packed));

struct fs_mkdir_request {
	uint32_t command;
	char pathname[FS_NAME_SIZE];
	uint32_t mode;
} __attribute__((packed));

struct fs_rename_request {
	uint32_t command;
	char old_filename[FS_NAME_SIZE];
	char new_filename[FS_NAME_SIZE];
} __attribute__((packed));

struct fs_response {
	uint32_t command;
	int32_t result;
} __attribute__((packed));

static int fs_root = -1;
static int fs_handles[FS_MAX_HANDLES] = { [0 ... FS_MAX_HANDLES - 1] = -1 };
static int fs_last_error;

static int fs_normalize(const char *input, size_t input_size,
			char *output, size_t output_size)
{
	size_t in = 0, out = 0, component = 0;

	if (!input || !output || output_size < 2 ||
	    !memchr(input, '\0', input_size)) {
		errno = EINVAL;
		return -1;
	}
	while (in < input_size && input[in] == '/')
		in++;
	if (!input[in]) {
		errno = EINVAL;
		return -1;
	}
	while (input[in]) {
		unsigned char c = (unsigned char)input[in++];

		if (c == '/') {
			if (!component)
				continue;
			if ((component == 1 && output[out - 1] == '.') ||
			    (component == 2 && output[out - 2] == '.' &&
			     output[out - 1] == '.')) {
				errno = EPERM;
				return -1;
			}
			if (out + 1 >= output_size) {
				errno = ENAMETOOLONG;
				return -1;
			}
			output[out++] = '/';
			component = 0;
			continue;
		}
		if (c < 0x20 || c == 0x7f) {
			errno = EINVAL;
			return -1;
		}
		if (out + 1 >= output_size) {
			errno = ENAMETOOLONG;
			return -1;
		}
		output[out++] = (char)c;
		component++;
	}
	if (!component || (component == 1 && output[out - 1] == '.') ||
	    (component == 2 && output[out - 2] == '.' && output[out - 1] == '.')) {
		errno = EPERM;
		return -1;
	}
	output[out] = '\0';
	return 0;
}

static int fs_open_parent(const char *path, int create, int *parent_fd,
			  char *leaf, size_t leaf_size)
{
	char work[512], *save = NULL, *part, *next;
	int current, child;

	if (!path || strlen(path) >= sizeof(work)) {
		errno = ENAMETOOLONG;
		return -1;
	}
	strcpy(work, path);
	current = dup(fs_root);
	if (current < 0)
		return -1;
	part = strtok_r(work, "/", &save);
	if (!part) {
		errno = EINVAL;
		goto bad;
	}
	for (;;) {
		next = strtok_r(NULL, "/", &save);
		if (!next)
			break;
		child = openat(current, part,
			       O_RDONLY | O_DIRECTORY | O_CLOEXEC | O_NOFOLLOW);
		if (child < 0 && create && errno == ENOENT) {
			if (mkdirat(current, part, 0700) && errno != EEXIST)
				goto bad;
			child = openat(current, part,
				       O_RDONLY | O_DIRECTORY | O_CLOEXEC | O_NOFOLLOW);
		}
		if (child < 0)
			goto bad;
		close(current);
		current = child;
		part = next;
	}
	if (strlen(part) + 1 > leaf_size) {
		errno = ENAMETOOLONG;
		goto bad;
	}
	strcpy(leaf, part);
	*parent_fd = current;
	return 0;
bad:
	close(current);
	return -1;
}

static int fs_add_handle(int fd)
{
	for (int i = 0; i < FS_MAX_HANDLES; i++) {
		if (fs_handles[i] < 0) {
			fs_handles[i] = fd;
			return i + FS_HANDLE_BASE;
		}
	}
	errno = EMFILE;
	return -1;
}

static int *fs_lookup(int id)
{
	if (id < FS_HANDLE_BASE || id - FS_HANDLE_BASE >= FS_MAX_HANDLES) {
		errno = EBADF;
		return NULL;
	}
	int *slot = &fs_handles[id - FS_HANDLE_BASE];
	if (*slot < 0) {
		errno = EBADF;
		return NULL;
	}
	return slot;
}

static int fs_reply(void *buffer, uint32_t command, int32_t result)
{
	struct fs_response *response = buffer;

	response->command = command;
	if (command == FS_READ)
		((struct fs_read_response *)buffer)->result = result;
	else
		response->result = result;
	return 0;
}

static int fs_fail(void *buffer, uint32_t command)
{
	fs_last_error = errno;
	return fs_reply(buffer, command, -1);
}

int secure_fs(int root, void *buffer, size_t size)
{
	struct fs_path_request *path_request = buffer;
	struct fs_open_request *open_request = buffer;
	struct fs_create_request *create_request = buffer;
	struct fs_fd_request *fd_request = buffer;
	struct fs_read_request *read_request = buffer;
	struct fs_read_response *read_response = buffer;
	struct fs_write_request *write_request = buffer;
	struct fs_lseek_request *lseek_request = buffer;
	struct fs_mkdir_request *mkdir_request = buffer;
	struct fs_rename_request *rename_request = buffer;
	char path[512], path2[512], leaf[256], leaf2[256];
	int id, fd, rc, parent = -1, parent2 = -1;
	uint32_t command, count;
	ssize_t n;

	if (root < 0 || !buffer || size < FS_DATA_SIZE)
		return -EINVAL;
	fs_root = root;
	command = path_request->command;
	switch (command) {
	case FS_OPEN:
		if (fs_normalize(open_request->pathname, sizeof(open_request->pathname),
				 path, sizeof(path)) ||
		    fs_open_parent(path, (open_request->flags & O_CREAT) != 0,
				   &parent, leaf, sizeof(leaf)))
			return fs_fail(buffer, command);
		fd = openat(parent, leaf,
			    open_request->flags | O_CLOEXEC | O_NOFOLLOW, 0600);
		close(parent);
		if (fd < 0)
			return fs_fail(buffer, command);
		id = fs_add_handle(fd);
		if (id < 0) {
			close(fd);
			return fs_fail(buffer, command);
		}
		return fs_reply(buffer, command, id);
	case FS_CREAT:
		if (fs_normalize(create_request->pathname,
				 sizeof(create_request->pathname), path, sizeof(path)) ||
		    fs_open_parent(path, 1, &parent, leaf, sizeof(leaf)))
			return fs_fail(buffer, command);
		fd = openat(parent, leaf,
			    O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC | O_NOFOLLOW,
			    create_request->mode & 0600);
		close(parent);
		if (fd < 0)
			return fs_fail(buffer, command);
		id = fs_add_handle(fd);
		if (id < 0) {
			close(fd);
			return fs_fail(buffer, command);
		}
		return fs_reply(buffer, command, id);
	case FS_READ: {
		int *slot = fs_lookup(read_request->fd);
		if (!slot)
			return fs_fail(buffer, command);
		count = read_request->count;
		if (count > sizeof(read_response->data))
			count = sizeof(read_response->data);
		n = read(*slot, read_response->data, count);
		if (n < 0)
			fs_last_error = errno;
		read_response->command = command;
		read_response->result = (int32_t)n;
		return 0;
	}
	case FS_WRITE: {
		int *slot = fs_lookup(write_request->fd);
		if (!slot)
			return fs_fail(buffer, command);
		count = write_request->count;
		if (count > sizeof(write_request->data)) {
			errno = EINVAL;
			return fs_fail(buffer, command);
		}
		n = write(*slot, write_request->data, count);
		if (n < 0)
			return fs_fail(buffer, command);
		return fs_reply(buffer, command, (int32_t)n);
	}
	case FS_CLOSE:
		if (fd_request->fd < FS_HANDLE_BASE ||
		    fd_request->fd - FS_HANDLE_BASE >= FS_MAX_HANDLES ||
		    fs_handles[fd_request->fd - FS_HANDLE_BASE] < 0) {
			errno = EBADF;
			return fs_fail(buffer, command);
		}
		close(fs_handles[fd_request->fd - FS_HANDLE_BASE]);
		fs_handles[fd_request->fd - FS_HANDLE_BASE] = -1;
		return fs_reply(buffer, command, 0);
	case FS_LSEEK: {
		int *slot = fs_lookup(lseek_request->fd);
		if (!slot)
			return fs_fail(buffer, command);
		n = lseek(*slot, lseek_request->offset, lseek_request->whence);
		if (n < 0)
			return fs_fail(buffer, command);
		return fs_reply(buffer, command, (int32_t)n);
	}
	case FS_UNLINK:
	case FS_REMOVE:
		if (fs_normalize(path_request->pathname,
				 sizeof(path_request->pathname), path, sizeof(path)) ||
		    fs_open_parent(path, 0, &parent, leaf, sizeof(leaf)))
			return fs_fail(buffer, command);
		rc = unlinkat(parent, leaf, 0);
		close(parent);
		return rc ? fs_fail(buffer, command) : fs_reply(buffer, command, 0);
	case FS_RMDIR:
		if (fs_normalize(path_request->pathname,
				 sizeof(path_request->pathname), path, sizeof(path)) ||
		    fs_open_parent(path, 0, &parent, leaf, sizeof(leaf)))
			return fs_fail(buffer, command);
		rc = unlinkat(parent, leaf, AT_REMOVEDIR);
		close(parent);
		return rc ? fs_fail(buffer, command) : fs_reply(buffer, command, 0);
	case FS_MKDIR:
		if (fs_normalize(mkdir_request->pathname,
				 sizeof(mkdir_request->pathname), path, sizeof(path)) ||
		    fs_open_parent(path, 1, &parent, leaf, sizeof(leaf)))
			return fs_fail(buffer, command);
		rc = mkdirat(parent, leaf, 0700);
		close(parent);
		if (rc && errno == EEXIST)
			rc = 0;
		return rc ? fs_fail(buffer, command) : fs_reply(buffer, command, 0);
	case FS_SYNC: {
		int *slot = fs_lookup(fd_request->fd);
		if (!slot)
			return fs_fail(buffer, command);
		return fsync(*slot) ? fs_fail(buffer, command) :
		       fs_reply(buffer, command, 0);
	}
	case FS_RENAME:
		if (fs_normalize(rename_request->old_filename,
				 sizeof(rename_request->old_filename), path, sizeof(path)) ||
		    fs_normalize(rename_request->new_filename,
				 sizeof(rename_request->new_filename), path2, sizeof(path2)) ||
		    fs_open_parent(path, 0, &parent, leaf, sizeof(leaf)))
			return fs_fail(buffer, command);
		if (fs_open_parent(path2, 1, &parent2, leaf2, sizeof(leaf2))) {
			int err = errno;
			close(parent);
			errno = err;
			return fs_fail(buffer, command);
		}
		rc = renameat(parent, leaf, parent2, leaf2);
		close(parent);
		close(parent2);
		return rc ? fs_fail(buffer, command) : fs_reply(buffer, command, 0);
	case FS_GET_ERRNO:
		return fs_reply(buffer, command, fs_last_error);
	case FS_END:
		return fs_reply(buffer, command, 0);
	default:
		errno = ENOSYS;
		return fs_fail(buffer, command);
	}
}

void secure_fs_reset(void)
{
	for (int i = 0; i < FS_MAX_HANDLES; i++) {
		if (fs_handles[i] >= 0)
			close(fs_handles[i]);
		fs_handles[i] = -1;
	}
	fs_last_error = 0;
	fs_root = -1;
}
