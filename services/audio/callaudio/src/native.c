// SPDX-License-Identifier: MIT
/*
 * What callaudio needs from alsa-lib and libpipewire: the controls a UCM verb
 * names, reading and writing one control, holding the PCMs a verb or device
 * names, and a PipeWire card's profile.
 * Each call opens what it uses and closes it again: calls start and end
 * rarely, and nothing stale survives an audio server restart.
 */
#include <errno.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/inotify.h>
#include <unistd.h>

#include <alsa/asoundlib.h>
#include <alsa/use-case.h>
#include <pipewire/pipewire.h>
#include <spa/param/audio/format-utils.h>
#include <spa/param/profile.h>
#include <spa/pod/builder.h>
#include <spa/pod/parser.h>

static void copy(char *out, size_t len, const char *value)
{
	snprintf(out, len, "%s", value ? value : "");
}

/* UCM lists alternate names and comments. */
static bool ucm_has(snd_use_case_mgr_t *uc, const char *list_id, const char *name)
{
	const char **list;
	int n = snd_use_case_get_list(uc, list_id, &list);
	bool found = false;

	if (n < 0)
		return false;
	for (int i = 0; i < n; i += 2)
		if (!strcmp(list[i], name))
			found = true;
	snd_use_case_free_list(list, n);
	return found;
}

static void ucm_value(snd_use_case_mgr_t *uc, const char *name, const char *device,
		      const char *verb, char *out, size_t len)
{
	char id[256];
	const char *value = NULL;

	if (*out)
		return;
	snprintf(id, sizeof(id), "%s/%s/%s", name, device, verb);
	if (snd_use_case_get(uc, id, &value) < 0)
		return;
	copy(out, len, value);
	free((void *)value);
}

/*
 * The first card whose UCM configuration has `verb`, with the first
 * PlaybackVolume and CaptureSwitch its devices name. Reading values runs no
 * sequences: the card's state stays the audio server's.
 */
int callaudio_ucm_find(const char *verb, int *card, char *volume, size_t volume_len,
		       char *mute, size_t mute_len)
{
	int index = -1;

	while (snd_card_next(&index) == 0 && index >= 0) {
		char name[16], list_id[256];
		snd_use_case_mgr_t *uc;
		const char **devices;
		int n;

		snprintf(name, sizeof(name), "hw:%d", index);
		if (snd_use_case_mgr_open(&uc, name) < 0)
			continue;
		if (!ucm_has(uc, "_verbs", verb)) {
			snd_use_case_mgr_close(uc);
			continue;
		}
		copy(volume, volume_len, NULL);
		copy(mute, mute_len, NULL);
		snprintf(list_id, sizeof(list_id), "_devices/%s", verb);
		n = snd_use_case_get_list(uc, list_id, &devices);
		for (int i = 0; i < n; i += 2) {
			ucm_value(uc, "PlaybackVolume", devices[i], verb, volume, volume_len);
			ucm_value(uc, "CaptureSwitch", devices[i], verb, mute, mute_len);
		}
		if (n > 0)
			snd_use_case_free_list(devices, n);
		snd_use_case_mgr_close(uc);
		*card = index;
		return 0;
	}
	return -ENOENT;
}

/*
 * The value `name` of `device` in `verb` on card `card`, "" when it has none.
 * As callaudio_ucm_find, it runs no sequences.
 */
int callaudio_ucm_device_value(int card, const char *verb, const char *device,
			       const char *name, char *out, size_t len)
{
	char id[16];
	snd_use_case_mgr_t *uc;

	snprintf(id, sizeof(id), "hw:%d", card);
	if (snd_use_case_mgr_open(&uc, id) < 0)
		return -ENODEV;
	copy(out, len, NULL);
	ucm_value(uc, name, device, verb, out, len);
	snd_use_case_mgr_close(uc);
	return 0;
}

/*
 * Starts capture PCM `name` and leaves it running unread: a stream that moves
 * no data to the host, which a DSP needs running (on the Pixel 6, the
 * speaker amplifiers' feedback into the echo canceller). It never wakes the
 * reader, so it never overruns. *handle is for callaudio_pcm_release.
 */
/* Opens PCM `name` in `stream` in its first configuration, which prepares it. */
static int pcm_prepare(const char *name, snd_pcm_stream_t stream, snd_pcm_t **out)
{
	snd_pcm_hw_params_t *hw;
	snd_pcm_t *pcm;
	int ret;

	ret = snd_pcm_open(&pcm, name, stream, SND_PCM_NONBLOCK);
	if (ret < 0)
		return ret;
	snd_pcm_hw_params_alloca(&hw);
	if ((ret = snd_pcm_hw_params_any(pcm, hw)) < 0 ||
	    (ret = snd_pcm_hw_params_set_access(pcm, hw, SND_PCM_ACCESS_RW_INTERLEAVED)) < 0 ||
	    (ret = snd_pcm_hw_params_set_format_first(pcm, hw, &(snd_pcm_format_t){ 0 })) < 0 ||
	    (ret = snd_pcm_hw_params_set_channels_first(pcm, hw, &(unsigned int){ 0 })) < 0 ||
	    (ret = snd_pcm_hw_params_set_rate_first(pcm, hw, &(unsigned int){ 0 }, NULL)) < 0 ||
	    (ret = snd_pcm_hw_params(pcm, hw)) < 0 ||
	    (ret = snd_pcm_prepare(pcm)) < 0) {
		snd_pcm_close(pcm);
		return ret;
	}
	*out = pcm;
	return 0;
}

int callaudio_pcm_hold(const char *name, void **handle)
{
	snd_pcm_t *pcm;
	int ret;

	ret = pcm_prepare(name, SND_PCM_STREAM_CAPTURE, &pcm);
	if (ret < 0)
		return ret;
	ret = snd_pcm_start(pcm);
	if (ret < 0) {
		snd_pcm_close(pcm);
		return ret;
	}
	*handle = pcm;
	return 0;
}

void callaudio_pcm_release(void *handle)
{
	snd_pcm_close(handle);
}

/*
 * Opens PCM `name` for playback and capture and leaves both prepared, never
 * started: a voice PCM that moves no data, whose call runs while both its
 * directions are prepared (the Qualcomm QDSP6 voice front ends). *handle is
 * for callaudio_call_release.
 */
int callaudio_call_hold(const char *name, void **handle)
{
	snd_pcm_t **pcm = calloc(2, sizeof(*pcm));
	int ret;

	if (!pcm)
		return -ENOMEM;
	ret = pcm_prepare(name, SND_PCM_STREAM_PLAYBACK, &pcm[0]);
	if (ret < 0) {
		free(pcm);
		return ret;
	}
	ret = pcm_prepare(name, SND_PCM_STREAM_CAPTURE, &pcm[1]);
	if (ret < 0) {
		snd_pcm_close(pcm[0]);
		free(pcm);
		return ret;
	}
	*handle = pcm;
	return 0;
}

void callaudio_call_release(void *handle)
{
	snd_pcm_t **pcm = handle;

	/* Capture first: the call stops as the first direction goes */
	snd_pcm_close(pcm[1]);
	snd_pcm_close(pcm[0]);
	free(pcm);
}

/*
 * Sound cards come up after the session starts: the audio DSP boots first.
 * The watch sees /dev/snd appear and its nodes appear or change owner, as
 * udev hands them to the audio group. Set it up before looking for a card,
 * so none comes between the look and the wait.
 */
static void cards_watch_snd(int fd)
{
	/* No /dev/snd yet: the watch on /dev wakes the wait when it comes. */
	inotify_add_watch(fd, "/dev/snd", IN_CREATE | IN_ATTRIB | IN_ONLYDIR);
}

int callaudio_cards_watch(void)
{
	int fd = inotify_init1(IN_CLOEXEC);

	if (fd < 0)
		return -errno;
	if (inotify_add_watch(fd, "/dev", IN_CREATE | IN_ONLYDIR) < 0) {
		int ret = -errno;

		close(fd);
		return ret;
	}
	cards_watch_snd(fd);
	return fd;
}

/* Blocks until something under /dev/snd, or /dev/snd itself, changes. */
int callaudio_cards_wait(int fd)
{
	char events[4096] __attribute__((aligned(__alignof__(struct inotify_event))));

	while (read(fd, events, sizeof(events)) < 0)
		if (errno != EINTR)
			return -errno;
	cards_watch_snd(fd);
	return 0;
}

/* Opens card's control `id` ("name='...'"), a boolean or integer one. */
static int ctl_open(int card, const char *id, snd_ctl_t **ctl, snd_ctl_elem_info_t *info,
		    snd_ctl_elem_value_t *value)
{
	snd_ctl_elem_id_t *elem;
	char name[16];
	int ret;

	snd_ctl_elem_id_alloca(&elem);
	ret = snd_ctl_ascii_elem_id_parse(elem, id);
	if (ret < 0)
		return ret;
	snprintf(name, sizeof(name), "hw:%d", card);
	ret = snd_ctl_open(ctl, name, 0);
	if (ret < 0)
		return ret;
	snd_ctl_elem_info_set_id(info, elem);
	ret = snd_ctl_elem_info(*ctl, info);
	if (ret >= 0 && snd_ctl_elem_info_get_type(info) != SND_CTL_ELEM_TYPE_BOOLEAN &&
	    snd_ctl_elem_info_get_type(info) != SND_CTL_ELEM_TYPE_INTEGER)
		ret = -EINVAL;
	if (ret < 0) {
		snd_ctl_close(*ctl);
		return ret;
	}
	snd_ctl_elem_info_get_id(info, elem);
	snd_ctl_elem_value_set_id(value, elem);
	return 0;
}

/* The control's first value and its range; a switch reads 0 or 1. */
int callaudio_ctl_get(int card, const char *id, long *value, long *min, long *max)
{
	snd_ctl_elem_info_t *info;
	snd_ctl_elem_value_t *val;
	snd_ctl_t *ctl;
	int ret;

	snd_ctl_elem_info_alloca(&info);
	snd_ctl_elem_value_alloca(&val);
	ret = ctl_open(card, id, &ctl, info, val);
	if (ret < 0)
		return ret;
	if (snd_ctl_elem_info_get_type(info) == SND_CTL_ELEM_TYPE_BOOLEAN) {
		*min = 0;
		*max = 1;
	} else {
		*min = snd_ctl_elem_info_get_min(info);
		*max = snd_ctl_elem_info_get_max(info);
	}
	ret = snd_ctl_elem_read(ctl, val);
	if (ret >= 0)
		*value = snd_ctl_elem_value_get_integer(val, 0);
	snd_ctl_close(ctl);
	return ret < 0 ? ret : 0;
}

/* Sets every channel of the control to `value`. */
int callaudio_ctl_set(int card, const char *id, long value)
{
	snd_ctl_elem_info_t *info;
	snd_ctl_elem_value_t *val;
	snd_ctl_t *ctl;
	unsigned int count;
	int ret;

	snd_ctl_elem_info_alloca(&info);
	snd_ctl_elem_value_alloca(&val);
	ret = ctl_open(card, id, &ctl, info, val);
	if (ret < 0)
		return ret;
	count = snd_ctl_elem_info_get_count(info);
	for (unsigned int i = 0; i < count; i++)
		snd_ctl_elem_value_set_integer(val, i, value);
	ret = snd_ctl_elem_write(ctl, val);
	snd_ctl_close(ctl);
	return ret < 0 ? ret : 0;
}

#define MAX_DEVICES 8

struct pw_profile;

struct pw_card {
	struct pw_profile *state;
	struct pw_device *proxy;
	struct spa_hook listener;
	bool chosen;
};

struct pw_profile {
	struct pw_main_loop *loop;
	struct pw_core *core;
	struct pw_registry *registry;
	struct spa_hook core_listener, registry_listener;
	struct pw_card devices[MAX_DEVICES];
	unsigned int count;
	char card[16];
	const char *want;
	/* While set, only a profile of the verb with this device among its own */
	const char *device;
	int want_index, current_index;
	/* The best-ranked profile named for the verb, while none has its exact name */
	bool want_exact;
	int want_priority;
	char current[256];
	int sync, error;
};

static void device_info(void *data, const struct pw_device_info *info)
{
	struct pw_card *device = data;
	const char *card = info->props ? spa_dict_lookup(info->props, "api.alsa.card") : NULL;

	if (card && !strcmp(card, device->state->card))
		device->chosen = true;
}

/* "(Mic, Speaker)" names `device` */
static bool names_device(const char *list, const char *device)
{
	size_t len = strlen(device);
	const char *p = list + 1;

	if (*list != '(')
		return false;
	while (*p) {
		if (!strncmp(p, device, len) && (p[len] == ',' || p[len] == ')'))
			return true;
		p = strchr(p, ',');
		if (!p)
			return false;
		p += strspn(p, ", ");
	}
	return false;
}

static void device_param(void *data, int seq, uint32_t id, uint32_t index, uint32_t next,
			 const struct spa_pod *param)
{
	struct pw_card *device = data;
	struct pw_profile *state = device->state;
	const char *name = NULL;
	int32_t profile = -1, priority = 0;
	uint32_t available = SPA_PARAM_AVAILABILITY_unknown;
	size_t want_len = strlen(state->want);

	if (!device->chosen ||
	    spa_pod_parse_object(param, SPA_TYPE_OBJECT_ParamProfile, NULL,
				 SPA_PARAM_PROFILE_index, SPA_POD_Int(&profile),
				 SPA_PARAM_PROFILE_name, SPA_POD_String(&name),
				 SPA_PARAM_PROFILE_priority, SPA_POD_OPT_Int(&priority),
				 SPA_PARAM_PROFILE_available, SPA_POD_OPT_Id(&available)) < 0)
		return;
	if (id == SPA_PARAM_EnumProfile && !state->device && !strcmp(name, state->want)) {
		state->want_index = profile;
		state->want_exact = true;
	}
	/*
	 * A verb whose devices conflict makes one profile per combination,
	 * named "Verb (Device, Device)": take the one ranked highest, of those
	 * with the device asked for if one is. Skip the ones PipeWire marks
	 * unavailable: a profile with the headphones ranks above the earpiece's,
	 * and is unavailable while nothing is plugged in.
	 */
	if (id == SPA_PARAM_EnumProfile && !state->want_exact &&
	    available != SPA_PARAM_AVAILABILITY_no &&
	    !strncmp(name, state->want, want_len) && !strncmp(name + want_len, " (", 2) &&
	    (!state->device || names_device(name + want_len + 1, state->device)) &&
	    (state->want_index < 0 || priority > state->want_priority)) {
		state->want_index = profile;
		state->want_priority = priority;
	}
	if (id == SPA_PARAM_Profile) {
		state->current_index = profile;
		copy(state->current, sizeof(state->current), name);
	}
}

static const struct pw_device_events device_events = {
	PW_VERSION_DEVICE_EVENTS,
	.info = device_info,
	.param = device_param,
};

static void registry_global(void *data, uint32_t id, uint32_t permissions, const char *type,
			    uint32_t version, const struct spa_dict *props)
{
	struct pw_profile *state = data;
	const char *class = props ? spa_dict_lookup(props, PW_KEY_MEDIA_CLASS) : NULL;
	struct pw_card *device;

	if (strcmp(type, PW_TYPE_INTERFACE_Device) || !class || strcmp(class, "Audio/Device") ||
	    state->count == MAX_DEVICES)
		return;
	device = &state->devices[state->count++];
	device->state = state;
	device->proxy = pw_registry_bind(state->registry, id, type, PW_VERSION_DEVICE, 0);
	if (!device->proxy) {
		state->count--;
		return;
	}
	pw_device_add_listener(device->proxy, &device->listener, &device_events, device);
}

static const struct pw_registry_events registry_events = {
	PW_VERSION_REGISTRY_EVENTS,
	.global = registry_global,
};

static void core_done(void *data, uint32_t id, int seq)
{
	struct pw_profile *state = data;

	if (id == PW_ID_CORE && seq == state->sync)
		pw_main_loop_quit(state->loop);
}

static void core_error(void *data, uint32_t id, int seq, int res, const char *message)
{
	struct pw_profile *state = data;

	if (id == PW_ID_CORE) {
		state->error = res < 0 ? res : -EIO;
		pw_main_loop_quit(state->loop);
	}
}

static const struct pw_core_events core_events = {
	PW_VERSION_CORE_EVENTS,
	.done = core_done,
	.error = core_error,
};

static int roundtrip(struct pw_profile *state)
{
	state->sync = pw_core_sync(state->core, PW_ID_CORE, state->sync);
	pw_main_loop_run(state->loop);
	return state->error;
}

/*
 * Sets the profile named `want` on the PipeWire device of ALSA card `card`,
 * without WirePlumber storing it as the card's choice; with `device`, the
 * best of `want`'s profiles that has that UCM device. `previous` gets the
 * profile the card had.
 */
int callaudio_pw_profile(int card, const char *want, const char *device, char *previous,
			 size_t previous_len)
{
	struct pw_profile state = {
		.want = want, .device = device, .want_index = -1, .current_index = -1,
	};
	struct pw_context *context;
	struct pw_card *chosen = NULL;
	int ret;

	pw_init(NULL, NULL);
	snprintf(state.card, sizeof(state.card), "%d", card);
	state.loop = pw_main_loop_new(NULL);
	if (!state.loop)
		return -errno;
	context = pw_context_new(pw_main_loop_get_loop(state.loop), NULL, 0);
	if (!context) {
		ret = -errno;
		goto loop;
	}
	state.core = pw_context_connect(context, NULL, 0);
	if (!state.core) {
		ret = -errno;
		goto context;
	}
	pw_core_add_listener(state.core, &state.core_listener, &core_events, &state);
	state.registry = pw_core_get_registry(state.core, PW_VERSION_REGISTRY, 0);
	pw_registry_add_listener(state.registry, &state.registry_listener, &registry_events,
				 &state);
	/* Globals, then each device's info. */
	ret = roundtrip(&state);
	if (!ret)
		ret = roundtrip(&state);
	for (unsigned int i = 0; !ret && i < state.count; i++)
		if (state.devices[i].chosen)
			chosen = &state.devices[i];
	if (!ret && !chosen)
		ret = -ENODEV;
	if (!ret) {
		pw_device_enum_params(chosen->proxy, 0, SPA_PARAM_EnumProfile, 0, UINT32_MAX, NULL);
		pw_device_enum_params(chosen->proxy, 0, SPA_PARAM_Profile, 0, UINT32_MAX, NULL);
		ret = roundtrip(&state);
	}
	if (!ret && state.want_index < 0)
		ret = -ENOENT;
	if (!ret) {
		copy(previous, previous_len, state.current);
		if (state.current_index != state.want_index) {
			uint8_t buffer[256];
			struct spa_pod_builder b = SPA_POD_BUILDER_INIT(buffer, sizeof(buffer));
			struct spa_pod *pod = spa_pod_builder_add_object(&b,
				SPA_TYPE_OBJECT_ParamProfile, SPA_PARAM_Profile,
				SPA_PARAM_PROFILE_index, SPA_POD_Int(state.want_index),
				SPA_PARAM_PROFILE_save, SPA_POD_Bool(false));

			pw_device_set_param(chosen->proxy, SPA_PARAM_Profile, 0, pod);
			ret = roundtrip(&state);
		}
	}
	for (unsigned int i = 0; i < state.count; i++) {
		spa_hook_remove(&state.devices[i].listener);
		pw_proxy_destroy((struct pw_proxy *)state.devices[i].proxy);
	}
	spa_hook_remove(&state.registry_listener);
	pw_proxy_destroy((struct pw_proxy *)state.registry);
	spa_hook_remove(&state.core_listener);
	pw_core_disconnect(state.core);
context:
	pw_context_destroy(context);
loop:
	pw_main_loop_destroy(state.loop);
	return ret;
}

/*
 * Plays a repeating mono S16_LE tone burst over PipeWire's default audio sink
 * (for outgoing ringback when the network provides no early media). The caller
 * supplies the pre-rendered burst (`burst_frames`) and total cycle length
 * (`cycle_frames`, with silence filling the remainder).
 */
struct pw_tone {
	struct pw_thread_loop *loop;
	struct pw_stream *stream;
	int16_t *burst;
	size_t burst_frames;
	size_t cycle_frames;
	size_t frame_pos;
};

static void on_tone_process(void *userdata)
{
	struct pw_tone *tone = userdata;
	struct pw_buffer *b = pw_stream_dequeue_buffer(tone->stream);

	if (!b)
		return;
	struct spa_buffer *buf = b->buffer;
	int16_t *dst = buf->datas[0].data;

	if (!dst) {
		pw_stream_queue_buffer(tone->stream, b);
		return;
	}
	uint32_t stride = sizeof(int16_t);
	uint32_t n_frames = buf->datas[0].maxsize / stride;

	if (b->requested > 0 && b->requested < (uint64_t)n_frames)
		n_frames = (uint32_t)b->requested;
	for (uint32_t i = 0; i < n_frames; i++) {
		size_t pos = tone->frame_pos;

		dst[i] = pos < tone->burst_frames ? tone->burst[pos] : 0;
		tone->frame_pos = (pos + 1 < tone->cycle_frames) ? (pos + 1) : 0;
	}
	buf->datas[0].chunk->offset = 0;
	buf->datas[0].chunk->stride = (int32_t)stride;
	buf->datas[0].chunk->size = n_frames * stride;
	pw_stream_queue_buffer(tone->stream, b);
}

static const struct pw_stream_events tone_stream_events = {
	PW_VERSION_STREAM_EVENTS,
	.process = on_tone_process,
};

int callaudio_pw_tone_start(const int16_t *burst, size_t burst_frames,
			    size_t cycle_frames, uint32_t sample_rate,
			    void **handle)
{
	struct pw_tone *tone;
	struct pw_properties *props;
	uint8_t pod_buf[1024];
	struct spa_pod_builder b = SPA_POD_BUILDER_INIT(pod_buf, sizeof(pod_buf));
	struct spa_audio_info_raw info = SPA_AUDIO_INFO_RAW_INIT(
		.format = SPA_AUDIO_FORMAT_S16_LE,
		.channels = 1,
		.rate = sample_rate);
	const struct spa_pod *params[1];
	int ret;

	if (!burst || !burst_frames || cycle_frames < burst_frames || !sample_rate || !handle)
		return -EINVAL;
	tone = calloc(1, sizeof(*tone));
	if (!tone)
		return -ENOMEM;
	tone->burst = malloc(burst_frames * sizeof(int16_t));
	if (!tone->burst) {
		free(tone);
		return -ENOMEM;
	}
	memcpy(tone->burst, burst, burst_frames * sizeof(int16_t));
	tone->burst_frames = burst_frames;
	tone->cycle_frames = cycle_frames;

	pw_init(NULL, NULL);
	tone->loop = pw_thread_loop_new("callaudio-ringback", NULL);
	if (!tone->loop) {
		ret = errno ? -errno : -ENOMEM;
		goto err_burst;
	}
	props = pw_properties_new(PW_KEY_MEDIA_TYPE, "Audio",
				  PW_KEY_MEDIA_CATEGORY, "Playback",
				  PW_KEY_MEDIA_ROLE, "Phone",
				  NULL);
	if (!props) {
		ret = -ENOMEM;
		goto err_loop;
	}
	tone->stream = pw_stream_new_simple(pw_thread_loop_get_loop(tone->loop),
					    "callaudio-ringback", props,
					    &tone_stream_events, tone);
	if (!tone->stream) {
		ret = errno ? -errno : -EIO;
		goto err_loop;
	}
	params[0] = spa_format_audio_raw_build(&b, SPA_PARAM_EnumFormat, &info);
	if (!params[0]) {
		ret = -ENOMEM;
		goto err_stream;
	}
	ret = pw_stream_connect(tone->stream, PW_DIRECTION_OUTPUT, PW_ID_ANY,
				PW_STREAM_FLAG_AUTOCONNECT |
				PW_STREAM_FLAG_MAP_BUFFERS |
				PW_STREAM_FLAG_RT_PROCESS,
				params, 1);
	if (ret < 0)
		goto err_stream;
	ret = pw_thread_loop_start(tone->loop);
	if (ret < 0)
		goto err_stream;

	*handle = tone;
	return 0;

err_stream:
	pw_stream_destroy(tone->stream);
err_loop:
	pw_thread_loop_destroy(tone->loop);
err_burst:
	free(tone->burst);
	free(tone);
	return ret;
}

void callaudio_pw_tone_stop(void *handle)
{
	struct pw_tone *tone = handle;

	if (!tone)
		return;
	pw_thread_loop_stop(tone->loop);
	pw_stream_disconnect(tone->stream);
	pw_stream_destroy(tone->stream);
	pw_thread_loop_destroy(tone->loop);
	free(tone->burst);
	free(tone);
}
