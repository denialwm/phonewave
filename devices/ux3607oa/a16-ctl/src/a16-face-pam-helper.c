#define _GNU_SOURCE
#include <pwd.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/types.h>
#include <unistd.h>

int main(void)
{
	uid_t ruid = getuid();
	const char *target = NULL;

	if (ruid == 0) {
		target = getenv("PAM_USER");
		if (!target || !target[0])
			target = "root";
	} else {
		struct passwd *pw = getpwuid(ruid);

		if (!pw || !pw->pw_name || !pw->pw_name[0])
			return 1;
		target = pw->pw_name;
	}

	char user_buf[128];
	size_t len = strnlen(target, sizeof(user_buf));

	if (len == 0 || len >= sizeof(user_buf))
		return 1;
	memcpy(user_buf, target, len + 1);

	if (setgid(0) != 0 || setuid(0) != 0)
		return 1;

	char *const argv[] = {
		"/usr/bin/a16-ctl",
		"face",
		"verify",
		user_buf,
		NULL,
	};
	char *const envp[] = {
		"PATH=/usr/bin:/bin",
		"OPENCV_LOG_LEVEL=ERROR",
		NULL,
	};
	execve(argv[0], argv, envp);
	return 1;
}
