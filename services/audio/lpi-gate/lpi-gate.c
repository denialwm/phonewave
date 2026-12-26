/* SPDX-License-Identifier: MIT */
/*
 * lpi-gate - generic AudioReach Low-Power Island (LPI) speech-gating daemon.
 *
 * Drives /dev/q6apm-lpi (include/uapi/sound/q6apm-lpi.h) so the AP can stay
 * in s2idle while the ADSP monitors the VA microphone in LPASS Island. On
 * detection, emits structured JSON events to stdout and connected Unix-socket
 * clients and coordinates cleanly handing off the shared VA ALSA capture PCM
 * to any downstream wakeword / ASR / voice-assistant consumer.
 */
#define _GNU_SOURCE

#include "audioreach.h"
#include "config.h"
#include "mixer.h"

#include <errno.h>
#include <fcntl.h>
#include <getopt.h>
#include <libgen.h>
#include <poll.h>
#include <signal.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/signalfd.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <sys/wait.h>
#include <unistd.h>

#define MAX_CLIENTS 16

struct client {
	int fd;
	bool holding;
	char rx[128];
	size_t rx_len;
};

struct daemon_state {
	struct lpi_config cfg;
	int lpi_fd;
	int listen_fd;
	int sig_fd;
	pid_t hook_pid;
	bool running;
	bool once;
	bool quiet_stdout;
	bool use_socket;
	struct client clients[MAX_CLIENTS];
};

static int read_entire_file(const char *path, uint8_t **out_data, size_t *out_len)
{
	struct stat st;
	uint8_t *buf;
	size_t total = 0;
	int fd;

	fd = open(path, O_RDONLY | O_CLOEXEC);
	if (fd < 0)
		return -errno;
	if (fstat(fd, &st) < 0) {
		int err = -errno;

		close(fd);
		return err;
	}
	if (st.st_size <= 0 || (uint64_t)st.st_size > Q6APM_LPI_MAX_BLOB_SIZE) {
		close(fd);
		return -EINVAL;
	}
	buf = malloc((size_t)st.st_size);
	if (!buf) {
		close(fd);
		return -ENOMEM;
	}
	while (total < (size_t)st.st_size) {
		ssize_t n = read(fd, buf + total, (size_t)st.st_size - total);

		if (n < 0) {
			if (errno == EINTR)
				continue;
			int err = -errno;

			free(buf);
			close(fd);
			return err;
		}
		if (n == 0)
			break;
		total += (size_t)n;
	}
	close(fd);
	*out_data = buf;
	*out_len = total;
	return 0;
}

static bool file_readable(const char *path)
{
	return path && *path && access(path, R_OK) == 0;
}

static int lpi_send_blob(int fd, unsigned long ioc, uint32_t dst,
			 const uint8_t *data, size_t len)
{
	struct q6apm_lpi_blob req;

	memset(&req, 0, sizeof(req));
	req.destination = dst;
	req.payload_size = (uint32_t)len;
	req.payload_ptr = (uint64_t)(uintptr_t)data;
	if (ioctl(fd, ioc, &req) < 0)
		return -errno;
	return 0;
}

static int lpi_reg_event(int fd, uint32_t miid, uint32_t event_id,
			 const uint8_t *cfg, size_t cfg_len)
{
	struct q6apm_lpi_event_reg req;

	memset(&req, 0, sizeof(req));
	req.module_iid = miid;
	req.event_id = event_id;
	req.is_register = 1;
	req.cfg_size = (uint32_t)cfg_len;
	req.cfg_ptr = cfg_len ? (uint64_t)(uintptr_t)cfg : 0;
	if (ioctl(fd, Q6APM_LPI_IOC_REGISTER_EVENT, &req) < 0)
		return -errno;
	return 0;
}

static bool find_dt_config(char *out, size_t out_sz)
{
	char buf[512];
	size_t off = 0;
	ssize_t n;
	int fd;

	fd = open("/proc/device-tree/compatible", O_RDONLY | O_CLOEXEC);
	if (fd < 0)
		return false;
	n = read(fd, buf, sizeof(buf) - 1);
	close(fd);
	if (n <= 0)
		return false;
	buf[n] = '\0';

	while (off < (size_t)n) {
		const char *compat = buf + off;
		size_t len = strlen(compat);

		if (len > 0 && !strchr(compat, '/')) {
			int w = snprintf(out, out_sz, "/usr/share/lpi-gate/%s.conf",
					 compat);
			if (w > 0 && (size_t)w < out_sz && file_readable(out))
				return true;
		}
		off += len + 1;
	}
	return false;
}

static int start_lpi_session(const struct lpi_config *cfg, int *out_fd)
{
	struct q6apm_lpi_open open_req;
	struct lpi_buf gcfg = {0}, mparam = {0}, evcfg = {0};
	uint8_t *raw_open = NULL, *raw_cfg = NULL, *raw_model = NULL;
	size_t raw_open_len = 0, raw_cfg_len = 0, raw_model_len = 0;
	uint32_t i;
	int fd = -1, ret;

	if (!cfg->num_subgraphs || !cfg->codec_dma_miid || !cfg->acd_miid)
		return -EINVAL;
	if (!file_readable(cfg->graph_open_path) ||
	    !file_readable(cfg->graph_cfg_path) ||
	    !file_readable(cfg->model_path))
		return -ENOENT;

	ret = lpi_mixer_apply(cfg);
	if (ret < 0)
		return ret;

	fd = open(cfg->device, O_RDWR | O_CLOEXEC);
	if (fd < 0)
		return -errno;

	memset(&open_req, 0, sizeof(open_req));
	open_req.sample_rate = cfg->sample_rate;
	open_req.channels = cfg->channels;

	ret = read_entire_file(cfg->graph_open_path, &raw_open, &raw_open_len);
	if (ret)
		goto err;
	ret = read_entire_file(cfg->graph_cfg_path, &raw_cfg, &raw_cfg_len);
	if (ret)
		goto err;
	ret = read_entire_file(cfg->model_path, &raw_model, &raw_model_len);
	if (ret)
		goto err;

	open_req.num_sub_graphs = cfg->num_subgraphs;
	for (i = 0; i < cfg->num_subgraphs; i++)
		open_req.sub_graph_ids[i] = cfg->subgraphs[i];
	open_req.payload_ptr = (uint64_t)(uintptr_t)raw_open;
	open_req.payload_size = (uint32_t)raw_open_len;

	if (ioctl(fd, Q6APM_LPI_IOC_OPEN, &open_req) < 0) {
		ret = -errno;
		fprintf(stderr, "lpi-gate: IOC_OPEN failed: %s\n", strerror(-ret));
		goto err;
	}

	ret = lpi_filter_acd_cfg(&gcfg, raw_cfg, raw_cfg_len,
				 cfg->codec_dma_miid, cfg->sample_rate,
				 cfg->channels, cfg->strip_hwaad);
	if (ret)
		goto err;
	ret = lpi_send_blob(fd, Q6APM_LPI_IOC_SET_CFG, AR_APM_MODULE_IID,
			    gcfg.data, gcfg.len);
	if (ret) {
		fprintf(stderr, "lpi-gate: IOC_SET_CFG (graph_cfg) failed: %s\n",
			strerror(-ret));
		goto err;
	}

	ret = lpi_build_acd_model_param(&mparam, cfg->acd_miid,
					cfg->model_id, raw_model,
					raw_model_len);
	if (ret)
		goto err;
	ret = lpi_send_blob(fd, Q6APM_LPI_IOC_REGISTER_CFG,
			    AR_APM_MODULE_IID, mparam.data, mparam.len);
	if (ret) {
		ret = lpi_send_blob(fd, Q6APM_LPI_IOC_SET_CFG,
				    AR_APM_MODULE_IID, mparam.data,
				    mparam.len);
		if (ret) {
			fprintf(stderr, "lpi-gate: model REGISTER/SET_CFG failed: %s\n",
				strerror(-ret));
			goto err;
		}
	}

	if (cfg->engine == LPI_ENGINE_PDK) {
		struct lpi_buf pdk_cfg = {0};

		ret = lpi_build_pdk_params(&pdk_cfg, cfg->acd_miid,
					   cfg->model_id, cfg->confidence);
		if (!ret) {
			int pret = lpi_send_blob(fd, Q6APM_LPI_IOC_SET_CFG,
						 AR_APM_MODULE_IID,
						 pdk_cfg.data, pdk_cfg.len);
			if (pret)
				fprintf(stderr,
					"lpi-gate: warning: PDK params SET_CFG returned %s\n",
					strerror(-pret));
		}
		lpi_buf_free(&pdk_cfg);

		ret = lpi_build_pdk_event_cfg(&evcfg, 0);
		if (ret)
			goto err;
		ret = lpi_reg_event(fd, cfg->acd_miid, AR_EID_DE_GENERIC_INFO,
				    evcfg.data, evcfg.len);
		if (ret) {
			fprintf(stderr, "lpi-gate: PDK REGISTER_EVENT failed: %s\n",
				strerror(-ret));
			goto err;
		}
	} else {
		ret = lpi_build_acd_event_cfg(&evcfg, cfg->context_id,
					      cfg->confidence, cfg->step);
		if (ret)
			goto err;
		ret = lpi_reg_event(fd, cfg->acd_miid, AR_EID_ACD_DETECTION,
				    evcfg.data, evcfg.len);
		if (ret) {
			fprintf(stderr, "lpi-gate: ACD REGISTER_EVENT failed: %s\n",
				strerror(-ret));
			goto err;
		}
	}

	if (ioctl(fd, Q6APM_LPI_IOC_PREPARE) < 0) {
		ret = -errno;
		fprintf(stderr, "lpi-gate: IOC_PREPARE failed: %s\n", strerror(-ret));
		goto err;
	}
	if (ioctl(fd, Q6APM_LPI_IOC_START) < 0) {
		ret = -errno;
		fprintf(stderr, "lpi-gate: IOC_START failed: %s\n", strerror(-ret));
		goto err;
	}

	*out_fd = fd;
	ret = 0;
	goto out;

err:
	if (fd >= 0) {
		(void)ioctl(fd, Q6APM_LPI_IOC_STOP);
		(void)ioctl(fd, Q6APM_LPI_IOC_CLOSE);
		close(fd);
	}
out:
	free(raw_open);
	free(raw_cfg);
	free(raw_model);
	lpi_buf_free(&gcfg);
	lpi_buf_free(&mparam);
	lpi_buf_free(&evcfg);
	return ret;
}

static void stop_lpi_session(struct daemon_state *st)
{
	if (st->lpi_fd < 0)
		return;
	(void)ioctl(st->lpi_fd, Q6APM_LPI_IOC_STOP);
	(void)ioctl(st->lpi_fd, Q6APM_LPI_IOC_CLOSE);
	close(st->lpi_fd);
	st->lpi_fd = -1;
}

static void write_all_nonblock(int fd, const char *s, size_t len)
{
	while (len > 0) {
		ssize_t n = send(fd, s, len, MSG_NOSIGNAL);

		if (n < 0) {
			if (errno == EINTR)
				continue;
			break;
		}
		s += n;
		len -= (size_t)n;
	}
}

static void broadcast_line(struct daemon_state *st, const char *line)
{
	size_t len = strlen(line);
	size_t i;

	if (!st->quiet_stdout) {
		fputs(line, stdout);
		fflush(stdout);
	}
	for (i = 0; i < MAX_CLIENTS; i++) {
		if (st->clients[i].fd >= 0)
			write_all_nonblock(st->clients[i].fd, line, len);
	}
}

static bool any_client_holding(const struct daemon_state *st)
{
	size_t i;

	for (i = 0; i < MAX_CLIENTS; i++) {
		if (st->clients[i].fd >= 0 && st->clients[i].holding)
			return true;
	}
	return false;
}

static int open_listen_socket(const char *path)
{
	struct sockaddr_un addr;
	char dirbuf[256];
	int fd;

	if (!path || !*path || strlen(path) >= sizeof(addr.sun_path))
		return -EINVAL;

	snprintf(dirbuf, sizeof(dirbuf), "%s", path);
	(void)mkdir(dirname(dirbuf), 0755);
	unlink(path);

	fd = socket(AF_UNIX, SOCK_STREAM | SOCK_NONBLOCK | SOCK_CLOEXEC, 0);
	if (fd < 0)
		return -errno;

	memset(&addr, 0, sizeof(addr));
	addr.sun_family = AF_UNIX;
	strcpy(addr.sun_path, path);

	if (bind(fd, (struct sockaddr *)&addr, sizeof(addr)) < 0) {
		int err = -errno;

		close(fd);
		return err;
	}
	if (chmod(path, 0660) < 0)
		fprintf(stderr, "lpi-gate: chmod(%s) failed: %s\n",
			path, strerror(errno));
	if (listen(fd, 8) < 0) {
		int err = -errno;

		close(fd);
		return err;
	}
	return fd;
}

static void run_trigger_hook(struct daemon_state *st, uint32_t confidence,
			     uint64_t ts_ns)
{
	pid_t pid;
	char conf_s[32], ts_s[32], sr_s[32], ch_s[32];

	if (!st->cfg.on_trigger[0] || st->hook_pid > 0)
		return;

	/* Release LPI so the hook can open the shared VA capture PCM cleanly. */
	stop_lpi_session(st);

	snprintf(conf_s, sizeof(conf_s), "%u", confidence);
	snprintf(ts_s, sizeof(ts_s), "%llu", (unsigned long long)ts_ns);
	snprintf(sr_s, sizeof(sr_s), "%u", st->cfg.sample_rate);
	snprintf(ch_s, sizeof(ch_s), "%u", st->cfg.channels);

	pid = fork();
	if (pid == 0) {
		sigset_t empty;

		sigemptyset(&empty);
		sigprocmask(SIG_SETMASK, &empty, NULL);
		setenv("LPI_GATE_CAPTURE_PCM", st->cfg.capture_pcm, 1);
		setenv("LPI_GATE_SAMPLE_RATE", sr_s, 1);
		setenv("LPI_GATE_CHANNELS", ch_s, 1);
		setenv("LPI_GATE_CONFIDENCE", conf_s, 1);
		setenv("LPI_GATE_TIMESTAMP_NS", ts_s, 1);
		execl("/bin/sh", "sh", "-c", st->cfg.on_trigger, (char *)NULL);
		_exit(127);
	} else if (pid > 0) {
		/* Reaped asynchronously from signalfd (SIGCHLD). */
		st->hook_pid = pid;
	}
}

static void handle_client_cmd(struct daemon_state *st, struct client *c,
			      const char *cmd)
{
	char reply[256];

	if (!strcmp(cmd, "HOLD")) {
		c->holding = true;
		stop_lpi_session(st);
		snprintf(reply, sizeof(reply),
			 "{\"type\":\"held\",\"capture_pcm\":\"%s\",\"sample_rate\":%u,\"channels\":%u}\n",
			 st->cfg.capture_pcm, st->cfg.sample_rate, st->cfg.channels);
		write_all_nonblock(c->fd, reply, strlen(reply));
	} else if (!strcmp(cmd, "RESUME")) {
		c->holding = false;
		snprintf(reply, sizeof(reply), "{\"type\":\"resumed\"}\n");
		write_all_nonblock(c->fd, reply, strlen(reply));
	} else if (!strcmp(cmd, "STATUS")) {
		snprintf(reply, sizeof(reply),
			 "{\"type\":\"status\",\"armed\":%s,\"holding\":%s,\"capture_pcm\":\"%s\"}\n",
			 st->lpi_fd >= 0 ? "true" : "false",
			 (any_client_holding(st) || st->hook_pid > 0) ? "true" : "false",
			 st->cfg.capture_pcm);
		write_all_nonblock(c->fd, reply, strlen(reply));
	} else {
		snprintf(reply, sizeof(reply), "{\"type\":\"error\",\"msg\":\"unknown command\"}\n");
		write_all_nonblock(c->fd, reply, strlen(reply));
	}
}

static void handle_client_io(struct daemon_state *st, struct client *c)
{
	char tmp[128];
	ssize_t n = recv(c->fd, tmp, sizeof(tmp), 0);
	size_t i;

	if (n <= 0) {
		if (n < 0 && (errno == EAGAIN || errno == EINTR))
			return;
		close(c->fd);
		c->fd = -1;
		c->holding = false;
		c->rx_len = 0;
		return;
	}

	for (i = 0; i < (size_t)n; i++) {
		char ch = tmp[i];

		if (ch == '\r')
			continue;
		if (ch == '\n') {
			c->rx[c->rx_len] = '\0';
			if (c->rx_len > 0)
				handle_client_cmd(st, c, c->rx);
			c->rx_len = 0;
		} else if (c->rx_len + 1 < sizeof(c->rx)) {
			c->rx[c->rx_len++] = ch;
		}
	}
}

static void handle_lpi_event(struct daemon_state *st,
			     const struct q6apm_lpi_event *raw)
{
	struct lpi_parsed_event ev;
	char line[384];
	bool trigger = false;
	uint32_t trig_conf = 0;

	lpi_parse_event(raw, &ev);
	if (ev.is_acd) {
		size_t i;

		for (i = 0; i < ev.num_contexts; i++) {
			const struct lpi_acd_ctx_event *c = &ev.contexts[i];

			snprintf(line, sizeof(line),
				 "{\"type\":\"%s\",\"state\":\"%s\",\"confidence\":%u,\"module_iid\":\"0x%x\",\"event_id\":\"0x%x\",\"timestamp_ns\":%llu}\n",
				 lpi_acd_ctx_name(c->context_id),
				 lpi_acd_state_name(c->event_type),
				 c->confidence, ev.module_iid, ev.event_id,
				 (unsigned long long)ev.timestamp_ns);
			broadcast_line(st, line);
			if (c->context_id == st->cfg.context_id &&
			    c->event_type != 0 &&
			    c->confidence >= st->cfg.confidence) {
				trigger = true;
				trig_conf = c->confidence;
			}
		}
	} else if (ev.is_pdk) {
		snprintf(line, sizeof(line),
			 "{\"type\":\"pdk\",\"status\":%u,\"module_iid\":\"0x%x\",\"event_id\":\"0x%x\",\"payload_size\":%u,\"timestamp_ns\":%llu}\n",
			 ev.pdk_status, ev.module_iid, ev.event_id,
			 raw->payload_size, (unsigned long long)ev.timestamp_ns);
		broadcast_line(st, line);
		if (ev.pdk_status == 0) {
			trigger = true;
			trig_conf = 100;
		}
	} else {
		snprintf(line, sizeof(line),
			 "{\"type\":\"event\",\"module_iid\":\"0x%x\",\"event_id\":\"0x%x\",\"payload_size\":%u,\"timestamp_ns\":%llu}\n",
			 ev.module_iid, ev.event_id, raw->payload_size,
			 (unsigned long long)ev.timestamp_ns);
		broadcast_line(st, line);
	}

	if (trigger) {
		if (st->cfg.on_trigger[0])
			run_trigger_hook(st, trig_conf, ev.timestamp_ns);
		else if (st->once)
			st->running = false;
	}
}

static void usage(const char *prog)
{
	fprintf(stderr,
		"Usage: %s [-c CONFIG] [--socket PATH] [--no-socket] [--exec CMD] [--once] [-q]\n",
		prog);
}

int main(int argc, char **argv)
{
	struct daemon_state st;
	const char *config_path = "/etc/lpi-gate/lpi-gate.conf";
	bool explicit_config = false;
	sigset_t mask;
	size_t i;
	int opt;
	static const struct option long_opts[] = {
		{ "config",    required_argument, NULL, 'c' },
		{ "socket",    required_argument, NULL, 's' },
		{ "no-socket", no_argument,       NULL, 'N' },
		{ "exec",      required_argument, NULL, 'e' },
		{ "once",      no_argument,       NULL, '1' },
		{ "quiet",     no_argument,       NULL, 'q' },
		{ "help",      no_argument,       NULL, 'h' },
		{ NULL, 0, NULL, 0 }
	};

	memset(&st, 0, sizeof(st));
	lpi_config_init(&st.cfg);
	st.lpi_fd = -1;
	st.listen_fd = -1;
	st.sig_fd = -1;
	st.hook_pid = -1;
	st.running = true;
	st.use_socket = true;
	for (i = 0; i < MAX_CLIENTS; i++)
		st.clients[i].fd = -1;

	/*
	 * Config search order:
	 *   1. Explicit -c / --config
	 *   2. /etc/lpi-gate/lpi-gate.conf (local override)
	 *   3. /usr/share/lpi-gate/<dt-compatible>.conf
	 */
	for (int j = 1; j < argc; j++) {
		if ((!strcmp(argv[j], "-c") || !strcmp(argv[j], "--config")) && j + 1 < argc) {
			config_path = argv[j + 1];
			explicit_config = true;
		}
	}
	if (explicit_config) {
		if (lpi_config_load_file(&st.cfg, config_path) < 0)
			return 1;
	} else if (file_readable(config_path)) {
		if (lpi_config_load_file(&st.cfg, config_path) < 0)
			return 1;
	} else {
		char dt_cfg[256];

		if (find_dt_config(dt_cfg, sizeof(dt_cfg)) &&
		    lpi_config_load_file(&st.cfg, dt_cfg) < 0)
			return 1;
	}

	while ((opt = getopt_long(argc, argv, "c:s:e:1qh", long_opts, NULL)) != -1) {
		switch (opt) {
		case 'c':
			break;
		case 's':
			snprintf(st.cfg.socket_path, sizeof(st.cfg.socket_path), "%s", optarg);
			break;
		case 'N':
			st.use_socket = false;
			break;
		case 'e':
			snprintf(st.cfg.on_trigger, sizeof(st.cfg.on_trigger), "%s", optarg);
			break;
		case '1':
			st.once = true;
			break;
		case 'q':
			st.quiet_stdout = true;
			break;
		default:
			usage(argv[0]);
			return opt == 'h' ? 0 : 2;
		}
	}

	sigemptyset(&mask);
	sigaddset(&mask, SIGINT);
	sigaddset(&mask, SIGTERM);
	sigaddset(&mask, SIGCHLD);
	sigaddset(&mask, SIGPIPE);
	if (sigprocmask(SIG_BLOCK, &mask, NULL) < 0) {
		perror("sigprocmask");
		return 1;
	}
	st.sig_fd = signalfd(-1, &mask, SFD_NONBLOCK | SFD_CLOEXEC);
	if (st.sig_fd < 0) {
		perror("signalfd");
		return 1;
	}

	if (st.use_socket) {
		st.listen_fd = open_listen_socket(st.cfg.socket_path);
		if (st.listen_fd < 0) {
			fprintf(stderr, "lpi-gate: socket(%s) failed: %s\n",
				st.cfg.socket_path, strerror(-st.listen_fd));
			close(st.sig_fd);
			return 1;
		}
	}

	while (st.running) {
		struct pollfd pfds[2 + MAX_CLIENTS];
		int nfds = 0;
		int lpi_idx = -1, listen_idx = -1, sig_idx;
		int client_idx[MAX_CLIENTS];
		int timeout_ms = -1;

		if (st.lpi_fd < 0 && !any_client_holding(&st) && st.hook_pid < 0) {
			int ret = start_lpi_session(&st.cfg, &st.lpi_fd);

			if (ret == 0) {
				char msg[192];

				snprintf(msg, sizeof(msg),
					 "{\"type\":\"ready\",\"sample_rate\":%u,\"channels\":%u,\"capture_pcm\":\"%s\"}\n",
					 st.cfg.sample_rate, st.cfg.channels,
					 st.cfg.capture_pcm);
				broadcast_line(&st, msg);
			} else {
				fprintf(stderr, "lpi-gate: waiting for %s / model assets (%s)\n",
					st.cfg.device, strerror(-ret));
				timeout_ms = 1000;
			}
		}

		sig_idx = nfds++;
		pfds[sig_idx].fd = st.sig_fd;
		pfds[sig_idx].events = POLLIN;

		if (st.lpi_fd >= 0) {
			lpi_idx = nfds++;
			pfds[lpi_idx].fd = st.lpi_fd;
			pfds[lpi_idx].events = POLLIN;
		}
		if (st.listen_fd >= 0) {
			listen_idx = nfds++;
			pfds[listen_idx].fd = st.listen_fd;
			pfds[listen_idx].events = POLLIN;
		}
		for (i = 0; i < MAX_CLIENTS; i++) {
			client_idx[i] = -1;
			if (st.clients[i].fd >= 0) {
				client_idx[i] = nfds++;
				pfds[client_idx[i]].fd = st.clients[i].fd;
				pfds[client_idx[i]].events = POLLIN;
			}
		}

		if (poll(pfds, (nfds_t)nfds, timeout_ms) < 0) {
			if (errno == EINTR)
				continue;
			perror("poll");
			break;
		}

		if (pfds[sig_idx].revents & POLLIN) {
			struct signalfd_siginfo si;

			while (read(st.sig_fd, &si, sizeof(si)) > 0) {
				if (si.ssi_signo == SIGINT || si.ssi_signo == SIGTERM) {
					st.running = false;
				} else if (si.ssi_signo == SIGCHLD) {
					int status = 0;
					pid_t p;

					while ((p = waitpid(-1, &status, WNOHANG)) > 0) {
						if (p == st.hook_pid) {
							st.hook_pid = -1;
							if (st.once)
								st.running = false;
						}
					}
				}
			}
			if (!st.running)
				break;
		}

		if (listen_idx >= 0 && (pfds[listen_idx].revents & POLLIN)) {
			int cfd = accept4(st.listen_fd, NULL, NULL,
					  SOCK_NONBLOCK | SOCK_CLOEXEC);
			if (cfd >= 0) {
				bool placed = false;

				for (i = 0; i < MAX_CLIENTS; i++) {
					if (st.clients[i].fd < 0) {
						st.clients[i].fd = cfd;
						st.clients[i].holding = false;
						st.clients[i].rx_len = 0;
						placed = true;
						break;
					}
				}
				if (!placed)
					close(cfd);
			}
		}

		for (i = 0; i < MAX_CLIENTS; i++) {
			int idx = client_idx[i];

			if (idx >= 0 && pfds[idx].revents)
				handle_client_io(&st, &st.clients[i]);
		}

		if (lpi_idx >= 0 && st.lpi_fd >= 0 && pfds[lpi_idx].revents) {
			if (pfds[lpi_idx].revents & (POLLHUP | POLLERR)) {
				broadcast_line(&st, "{\"type\":\"adsp_disconnect\"}\n");
				close(st.lpi_fd);
				st.lpi_fd = -1;
			} else if (pfds[lpi_idx].revents & POLLIN) {
				struct q6apm_lpi_event raw;
				ssize_t n = read(st.lpi_fd, &raw, sizeof(raw));

				if (n == (ssize_t)sizeof(raw)) {
					handle_lpi_event(&st, &raw);
				} else if (n < 0 && errno == ENODEV) {
					broadcast_line(&st, "{\"type\":\"adsp_disconnect\"}\n");
					close(st.lpi_fd);
					st.lpi_fd = -1;
				}
			}
		}
	}

	stop_lpi_session(&st);
	for (i = 0; i < MAX_CLIENTS; i++) {
		if (st.clients[i].fd >= 0)
			close(st.clients[i].fd);
	}
	if (st.listen_fd >= 0) {
		close(st.listen_fd);
		unlink(st.cfg.socket_path);
	}
	if (st.sig_fd >= 0)
		close(st.sig_fd);
	return 0;
}
