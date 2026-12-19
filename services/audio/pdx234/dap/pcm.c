// SPDX-License-Identifier: MIT
// ALSA speaker-only PCM. Android libraries run in an isolated child.
#define _GNU_SOURCE
#include <alsa/asoundlib.h>
#include <alsa/pcm_external.h>
#include <fcntl.h>
#include <limits.h>
#include <poll.h>

#include <signal.h>
#include <spawn.h>
#include <sys/socket.h>
#include <sys/wait.h>
#include <unistd.h>
#ifndef DIR
#define DIR "/run/pdx234-dap"
#endif
typedef struct {
    snd_pcm_extplug_t ext;
    int fd;
    pid_t pid;
    unsigned pos;
    int16_t input[512], output[512];
} stream_t;

static void stop_child(stream_t *s) {
    if (s->fd >= 0) {
        close(s->fd);
        s->fd = -1;
    }
    if (s->pid > 0) {
        if (!waitpid(s->pid, NULL, WNOHANG)) {
            kill(s->pid, SIGKILL);
            while (waitpid(s->pid, NULL, 0) < 0 && errno == EINTR) {
            }
        }
        s->pid = 0;
    }
}
static int start_child(stream_t *s) {
    int p[2];
    if (socketpair(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0, p) < 0)
        return -1;
    posix_spawn_file_actions_t actions;
    posix_spawn_file_actions_init(&actions);
    posix_spawn_file_actions_adddup2(&actions, p[1], 0);
    posix_spawn_file_actions_adddup2(&actions, p[1], 1);
    posix_spawn_file_actions_addopen(&actions, 2, "/dev/null", O_WRONLY, 0);
    posix_spawn_file_actions_addclosefrom_np(&actions, 3);
    char *args[] = {DIR "/linker64", DIR "/bridge", NULL};
    char *env[] = {"LD_LIBRARY_PATH=" DIR, "PATH=/usr/bin", NULL};
    int r = posix_spawn(&s->pid, args[0], &actions, NULL, args, env);
    posix_spawn_file_actions_destroy(&actions);
    close(p[1]);
    if (r != 0) {
        close(p[0]);
        s->pid = 0;
        return -1;
    }
    s->fd = p[0];
    return 0;
}
static int exchange(stream_t *s, int timeout) {
    if (send(s->fd, s->input, sizeof s->input, MSG_NOSIGNAL | MSG_DONTWAIT) != sizeof s->input)
        return -1;
    struct pollfd p = {s->fd, POLLIN, 0};
    for (size_t n = 0; n < sizeof s->output;) {
        if (poll(&p, 1, timeout) <= 0)
            return -1;
        ssize_t r = recv(s->fd, (char *)s->output + n, sizeof s->output - n, MSG_DONTWAIT);
        if (r <= 0)
            return -1;
        n += r;
    }
    return 0;
}
static int prepare(snd_pcm_extplug_t *ext) {
    stream_t *s = ext->private_data;
    stop_child(s);
    s->pos = 0;
    memset(s->input, 0, sizeof s->input);
    memset(s->output, 0, sizeof s->output);

    if (ext->rate != 48000 || getuid() == 0)
        return 0;
    const char *home = getenv("HOME");
    char path[PATH_MAX];
    if (access("/run/pdx234-dap-off", F_OK) == 0)
        return 0;
    if (home && snprintf(path, sizeof path, "%s/.config/pdx234-dap-off", home) < (int)sizeof path &&
        access(path, F_OK) == 0)
        return 0;
    if (start_child(s) < 0 || exchange(s, 700) < 0) {
        stop_child(s);
        memset(s->output, 0, sizeof s->output);
    }
    return 0;
}
static int release_pcm(snd_pcm_extplug_t *ext) {
    stop_child(ext->private_data);
    return 0;
}
static int close_pcm(snd_pcm_extplug_t *ext) {
    release_pcm(ext);
    free(ext->private_data);
    return 0;
}
static snd_pcm_sframes_t transfer(snd_pcm_extplug_t *ext, const snd_pcm_channel_area_t *dst,
                                  snd_pcm_uframes_t doff, const snd_pcm_channel_area_t *src,
                                  snd_pcm_uframes_t soff, snd_pcm_uframes_t frames) {
    stream_t *s = ext->private_data;
    for (unsigned long i = 0; i < frames; i++) {
        for (int c = 0; c < 2; c++) {
            unsigned k = 2 * s->pos + c;
            int16_t x;
            memcpy(&x, (char *)src[c].addr + (src[c].first + (soff + i) * src[c].step) / 8, 2);
            s->input[k] = x;
            memcpy((char *)dst[c].addr + (dst[c].first + (doff + i) * dst[c].step) / 8,
                   &s->output[k], 2);
        }
        if (++s->pos == 256) {
            s->pos = 0;
            if (s->fd >= 0 && exchange(s, 20) < 0)
                stop_child(s);
            if (s->fd < 0)
                memcpy(s->output, s->input, sizeof s->output);
        }
    }
    return frames;
}
static const snd_pcm_extplug_callback_t ops = {
    .transfer = transfer, .close = close_pcm, .init = prepare, .hw_free = release_pcm};
SND_PCM_PLUGIN_DEFINE_FUNC(pdx234) {
    if (stream != SND_PCM_STREAM_PLAYBACK)
        return -EINVAL;
    snd_config_t *slave;
    if (snd_config_search(conf, "slave", &slave) < 0)
        return -EINVAL;
    stream_t *s = calloc(1, sizeof *s);
    if (!s)
        return -ENOMEM;
    s->fd = -1;
    s->ext = (snd_pcm_extplug_t){.version = SND_PCM_EXTPLUG_VERSION,
                                 .name = "Xperia DAP",
                                 .callback = &ops,
                                 .private_data = s};
    int r = snd_pcm_extplug_create(&s->ext, name, root, slave, stream, mode);
    if (r < 0) {
        free(s);
        return r;
    }
    for (int i = 0; i < 2; i++) {
        int type = i ? SND_PCM_EXTPLUG_HW_CHANNELS : SND_PCM_EXTPLUG_HW_FORMAT;
        unsigned v = i ? 2 : SND_PCM_FORMAT_S16_LE;
        if ((r = snd_pcm_extplug_set_param(&s->ext, type, v)) < 0 ||
            (r = snd_pcm_extplug_set_slave_param(&s->ext, type, v)) < 0) {
            snd_pcm_extplug_delete(&s->ext);
            return r;
        }
    }
    *pcmp = s->ext.pcm;
    return 0;
}
SND_PCM_PLUGIN_SYMBOL(pdx234);
