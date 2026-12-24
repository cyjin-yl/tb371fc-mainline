/* SPDX-License-Identifier: LGPL-2.1-or-later */
#ifndef _GNU_SOURCE
#define _GNU_SOURCE
#endif
#include "tbfp.h"

#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>

/* linux/tb371fc-fp.h */
struct xfer {
	uint64_t req, rsp, data, service;
	uint32_t req_len, rsp_len, data_len, service_len, service_id, reserved;
};
#define FP_RESET	_IO('F', 0x70)
#define FP_XFER		_IOWR('F', 0x71, struct xfer)

#define DATA_LEN	1597440		/* what the stock library shares */
#define SERVICE_LEN	(512 * 1024)
#define FP_DIR		"/data/vendor_de/0/fpdata/"

enum {
	CMD_DETECT = 1000, CMD_INIT = 1001, CMD_EXIT = 1002, CMD_INIT_DONE = 1005,
	CMD_CHALLENGE = 1006, CMD_ENROLL = 1007, CMD_ENROLL_END = 1008, CMD_CANCEL = 1009,
	CMD_AUTH = 1010, CMD_SAVE = 1012, CMD_REMOVE = 1013, CMD_GROUP = 1014,
	CMD_LIST = 1015, CMD_IRQ = 1016, CMD_IDLE = 1101, CMD_START_DONE = 1109, CMD_PARAMS = 1111,
};

/* places in the data, in bytes */
#define D_ERROR		0x0c
#define D_RESULT	0x60		/* the first 0x60 bytes are the same for all commands */
#define D_FINGER	0x64
#define D_LIST		0x8c
#define D_TOKEN		0x6a
#define IRQ_LEN		0x4ffa8
#define PARAMS_LEN	0xc3568

#define IRQ_DOWN	0x02
#define IRQ_UP		0x04
#define IRQ_IMAGE	0x80

struct tbfp {
	int fd, dir;
	uint32_t seq;
	enum { IDLE, AUTH, ENROLL } state;
	bool running;			/* the program was started */
	uint32_t captured;		/* finger whose last sample the program has just used */
	uint8_t *data, *service, *file, *params;
};

void (*tbfp_log)(const char *);

static int real_ioctl(int fd, unsigned long request, void *arg)
{
	return ioctl(fd, request, arg);
}
int (*tbfp_ioctl)(int, unsigned long, void *) = real_ioctl;

__attribute__((format(printf, 1, 2))) static void say(const char *fmt, ...)
{
	char b[256];
	va_list a;

	if (!tbfp_log)
		return;
	va_start(a, fmt);
	vsnprintf(b, sizeof(b), fmt, a);
	va_end(a);
	tbfp_log(b);
}

static uint32_t get(const uint8_t *p, size_t at)
{
	uint32_t v;

	memcpy(&v, p + at, 4);
	return v;
}

static void put(uint8_t *p, size_t at, uint32_t v)
{
	memcpy(p + at, &v, 4);
}

/* ---- the file services of the program ---- */

/* name of the file in our directory, or NULL if the program may not have it */
static const char *file_name(uint8_t *question)
{
	char *p = (char *)question + 4;
	const size_t n = strlen(FP_DIR);

	p[255] = 0;
	if (strncmp(p, FP_DIR, n) || !p[n] || p[n] == '.' || strlen(p + n) > 200)
		return NULL;
	p += n;
	if (p[strspn(p, "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789_-.")])
		return NULL;
	return p;
}

static int file_write(struct tbfp *t, const char *name, const uint8_t *p, size_t len)
{
	char tmp[220];
	ssize_t n;
	int fd, ok;

	snprintf(tmp, sizeof(tmp), ".%s.new", name);
	fd = openat(t->dir, tmp, O_WRONLY | O_CREAT | O_TRUNC | O_NOFOLLOW | O_CLOEXEC, 0600);
	if (fd < 0)
		return -1;
	n = write(fd, p, len);
	ok = n == (ssize_t)len && !fsync(fd);
	close(fd);
	if (ok && !renameat(t->dir, tmp, t->dir, name))
		return 0;
	unlinkat(t->dir, tmp, 0);
	return -1;
}

static ssize_t file_read(struct tbfp *t, const char *name, uint32_t at, uint8_t *p, size_t len)
{
	int fd = openat(t->dir, name, O_RDONLY | O_NOFOLLOW | O_CLOEXEC);
	ssize_t n;

	if (fd < 0)
		return -1;
	n = pread(fd, p, len, at);
	close(fd);
	return n;
}

/* answer the question in t->service */
static void serve(struct tbfp *t, uint32_t id)
{
	uint8_t *b = t->service;
	uint32_t cmd = get(b, 0), at = get(b, 0x104), len = get(b, 0x108);
	const char *name = file_name(b);
	int32_t status = -1;
	ssize_t count = 0;
	int finger;

	if (id == 10 && cmd == 0x202) {			/* open: the program only closes the number again */
		status = name && !faccessat(t->dir, name, F_OK, AT_SYMLINK_NOFOLLOW) ? 3 : -1;
	} else if (id == 10 && cmd == 0x209) {		/* close */
		status = 0;
	} else if (id == 10 && cmd == 0x21c) {		/* error number of the open that failed */
		status = ENOENT;
	} else if (id == 0x7000 && name && cmd == 0 && len <= SERVICE_LEN - 12) {
		count = file_read(t, name, at, t->file, len);
		status = count < 0 ? -1 : 0;
	} else if (id == 0x7000 && name && cmd == 1 && !at && len <= SERVICE_LEN - 0x110) {
		status = file_write(t, name, b + 0x110, len);
		count = status ? 0 : (ssize_t)len;
		if (status)
			say("could not write a file: %s", strerror(errno));
		/* Written with the last sample of a finger. The name holds its number. */
		if (sscanf(name, "asp_template_features_0_%d.so", &finger) == 1)
			t->captured = finger;
	} else if (id == 0x7000 && name && cmd == 2) {
		status = unlinkat(t->dir, name, 0);
	} else {
		say("service %#x, command %#x refused", id, cmd);
	}

	memset(b, 0, 0x110);
	put(b, 0, cmd);
	put(b, 4, status);
	if (id == 0x7000 && count > 0) {
		put(b, 8, count);
		if (cmd == 0)
			memcpy(b + 12, t->file, count);
	}
}

/* ---- requests ---- */

/* one request with the data as it is in t->data; len bytes of it belong to the command */
static int request(struct tbfp *t, uint32_t cmd, uint32_t len)
{
	uint8_t req[128] = {}, rsp[64] = {};
	struct xfer x = {
		.req = (uintptr_t)req, .rsp = (uintptr_t)rsp, .data = (uintptr_t)t->data,
		.service = (uintptr_t)t->service, .req_len = sizeof(req), .rsp_len = sizeof(rsp),
		.data_len = DATA_LEN, .service_len = SERVICE_LEN,
	};
	struct timespec now;
	int r;

	clock_gettime(CLOCK_REALTIME, &now);
	put(req, 2 * 4, ++t->seq);
	put(req, 3 * 4, cmd == CMD_IDLE ? 3 : 1);
	put(req, 4 * 4, now.tv_sec % 86400 * 1000 + now.tv_nsec / 1000000);
	put(req, 8 * 4, cmd);
	put(req, 9 * 4, len);

	while ((r = tbfp_ioctl(t->fd, FP_XFER, &x)) == 1)
		serve(t, x.service_id);
	if (r < 0) {
		r = -errno;
		say("command %u: %s", cmd, strerror(-r));
		return r;
	}
	r = get(t->data, D_ERROR);
	if (r)
		say("command %u: error %d of the program", cmd, r);
	return r;
}

static uint8_t *blank(struct tbfp *t)
{
	return memset(t->data, 0, DATA_LEN);
}

static int simple(struct tbfp *t, uint32_t cmd, uint32_t len)
{
	blank(t);
	return request(t, cmd, len);
}

/* The stock library sends this about 0.1 s after a start or a cancel, when the sensor has gone quiet. */
static int go_idle(struct tbfp *t)
{
	blank(t);
	put(t->data, 0x40, 1);
	put(t->data, D_RESULT, 1);
	return request(t, CMD_IDLE, 0xc87c);
}

static bool pending(struct tbfp *t, int ms)
{
	struct pollfd p = { .fd = t->fd, .events = POLLIN };

	return poll(&p, 1, ms) == 1 && p.revents & POLLIN;
}

static void clear_irq(struct tbfp *t)
{
	uint32_t n;

	if (pending(t, 0) && read(t->fd, &n, 4) != 4)
		say("reading the interrupts failed");
}

int tbfp_interrupt(struct tbfp *t, struct tbfp_event *ev)
{
	uint8_t *d = t->data;
	uint32_t type;
	int r, i;

	memset(ev, 0, sizeof(*ev));
	clear_irq(t);
	blank(t);
	put(d, 0x4fd68, 2);
	put(d, 0x4fd94, 0x200);
	put(d, 0x4ff9c, 1);
	r = request(t, CMD_IRQ, IRQ_LEN);
	if (r)
		return r;
	type = get(d, D_RESULT);
	ev->down = type & IRQ_DOWN;
	ev->up = type & IRQ_UP;
	if (!ev->down || t->state == IDLE)
		return 0;

	/* Take and use the image: the same data once more, and again as long as the program asks for it. */
	t->captured = 0;
	for (i = 0; i < 5; i++) {
		r = request(t, CMD_IRQ, IRQ_LEN);
		if (r != TBFP_MATCH_RETRY || t->state != AUTH)
			break;
	}
	if (r < 0)
		return r;
	ev->image = true;
	ev->error = r;
	if (!r && !(get(d, D_RESULT) & IRQ_IMAGE)) {
		say("no image, type %#x", get(d, D_RESULT));
		ev->image = false;
		return 0;
	}
	if (r)
		return 0;

	if (t->state == ENROLL) {
		ev->finger = t->captured;
		if (ev->finger)
			for (i = D_RESULT; i <= IRQ_LEN - 4; i++)
				if (get(d, i) == ev->finger)
					say("the number of the finger is at %#x", i);
		return 0;
	}

	/*
	 * Recognised. The place of the finger's number in the answer is not known
	 * yet, so look for the numbers that the program lists. Without exactly one
	 * hit this is no match.
	 */
	{
		uint32_t list[TBFP_MAX_FINGERS], hit = 0;
		unsigned n = 0, j;
		uint8_t *copy = malloc(IRQ_LEN);

		if (!copy)
			return -ENOMEM;
		memcpy(copy, d, IRQ_LEN);
		r = tbfp_list(t, list, &n);
		for (j = 0; !r && j < n; j++)
			for (i = D_RESULT; i <= IRQ_LEN - 4; i++)
				if (get(copy, i) == list[j]) {
					say("finger %u of the list is at %#x", j, i);
					if (hit && hit != list[j])
						r = -EBADMSG;
					hit = list[j];
				}
		explicit_bzero(copy, IRQ_LEN);
		free(copy);
		if (r)
			return r;
		if (!hit) {
			say("the program reports a match, but none of its fingers is in the answer");
			return -EBADMSG;
		}
		ev->finger = hit;
	}
	t->running = false;		/* what the program expects after a match is not known: start again */
	t->state = IDLE;
	return 0;
}

int tbfp_start(struct tbfp *t)
{
	struct tbfp_event ev;
	int r, i;

	if (t->running)
		simple(t, CMD_EXIT, 0x60);
	t->running = false;
	t->state = IDLE;
	if (tbfp_ioctl(t->fd, FP_RESET, NULL) < 0)
		return -errno;

	blank(t);
	put(t->data, 0x218, 4);
	r = request(t, CMD_DETECT, 0x220);
	if (!r)
		r = simple(t, CMD_INIT, 0x158);
	if (r)
		return r;
	clear_irq(t);		/* before this the line has no meaning */
	r = simple(t, CMD_INIT_DONE, 0x64);
	if (!r && t->params) {
		blank(t);
		memcpy(t->data + D_RESULT, t->params, PARAMS_LEN - D_RESULT);
		r = request(t, CMD_PARAMS, PARAMS_LEN);
	}
	if (!r)
		r = simple(t, CMD_START_DONE, 0xb4);
	for (i = 0; !r && i < 10 && pending(t, 30); i++)
		r = tbfp_interrupt(t, &ev);
	if (!r)
		r = go_idle(t);
	if (!r)
		r = simple(t, CMD_GROUP, 0x64);
	if (!r)
		t->running = true;
	return r;
}

static int ready(struct tbfp *t)
{
	if (t->running)
		tbfp_cancel(t);
	return t->running ? 0 : tbfp_start(t);
}

int tbfp_auth(struct tbfp *t)
{
	int r = ready(t);

	if (r)
		return r;
	blank(t);
	put(t->data, 0x68, 1);		/* number of the operation, returned in Android's token */
	put(t->data, 0x70, ~0u);
	r = request(t, CMD_AUTH, 0x78);
	if (!r)
		t->state = AUTH;
	return r;
}

int tbfp_enroll(struct tbfp *t)
{
	uint8_t challenge[8];
	int r = ready(t);

	if (!r)
		r = simple(t, CMD_CHALLENGE, 0x68);
	if (r)
		return r;
	memcpy(challenge, t->data + D_RESULT, 8);
	blank(t);
	/* Android's hw_auth_token: version, challenge, two numbers, type (big endian), time, signature */
	memcpy(t->data + D_TOKEN + 1, challenge, 8);
	t->data[D_TOKEN + 28] = 1;	/* password. The signature stays empty; the program takes that. */
	r = request(t, CMD_ENROLL, 0xb0);
	if (!r)
		t->state = ENROLL;
	return r;
}

int tbfp_enroll_save(struct tbfp *t, uint32_t finger)
{
	int r;

	if (!finger)
		return -EINVAL;
	blank(t);
	put(t->data, D_FINGER, finger);
	r = request(t, CMD_SAVE, 0x6c);
	if (!r)
		r = simple(t, CMD_ENROLL_END, 0x60);
	t->running = false;		/* start again before the next finger */
	t->state = IDLE;
	return r;
}

int tbfp_cancel(struct tbfp *t)
{
	int r;

	if (t->state == IDLE)
		return 0;
	r = simple(t, CMD_CANCEL, 0x64);
	if (!r && t->state == ENROLL)
		r = simple(t, CMD_ENROLL_END, 0x60);
	if (!r) {
		pending(t, 20);
		r = go_idle(t);
	}
	if (r)
		t->running = false;
	t->state = IDLE;
	return r;
}

int tbfp_list(struct tbfp *t, uint32_t *fingers, unsigned *n)
{
	unsigned i;
	int r = 0;

	*n = 0;
	if (!t->running)
		r = tbfp_start(t);
	if (!r)
		r = simple(t, CMD_LIST, 0xb4);
	if (r)
		return r;
	*n = get(t->data, D_RESULT);
	if (*n > TBFP_MAX_FINGERS) {
		*n = 0;
		return -EBADMSG;
	}
	for (i = 0; i < *n; i++)
		fingers[i] = get(t->data, D_LIST + 4 * i);
	return 0;
}

int tbfp_remove(struct tbfp *t, uint32_t finger)
{
	int r = 0;

	if (!finger)			/* means all of them */
		return -EINVAL;
	if (!t->running)
		r = tbfp_start(t);
	if (r)
		return r;
	blank(t);
	put(t->data, D_FINGER, finger);
	return request(t, CMD_REMOVE, 0xc0);
}

int tbfp_fd(const struct tbfp *t)
{
	return t->fd;
}

int tbfp_open(struct tbfp **out, const char *device, const char *dir, const char *params)
{
	struct tbfp *t = calloc(1, sizeof(*t));
	int r = -ENOMEM, fd;

	if (!t)
		return r;
	t->fd = t->dir = -1;
	t->data = calloc(1, DATA_LEN);
	t->service = calloc(1, SERVICE_LEN);
	t->file = calloc(1, SERVICE_LEN);
	if (!t->data || !t->service || !t->file)
		goto fail;
	t->dir = open(dir, O_DIRECTORY | O_RDONLY | O_CLOEXEC);
	if (t->dir < 0) {
		r = -errno;
		say("%s: %s", dir, strerror(errno));
		goto fail;
	}
	fd = params ? open(params, O_RDONLY | O_CLOEXEC) : -1;
	if (fd >= 0) {
		const ssize_t want = PARAMS_LEN - D_RESULT;
		struct stat st;

		t->params = malloc(want);
		if (!t->params || fstat(fd, &st) || st.st_size != want || read(fd, t->params, want) != want) {
			say("%s: not %zd bytes, not used", params, want);
			free(t->params);
			t->params = NULL;
		}
		close(fd);
	}
	t->fd = open(device, O_RDWR | O_CLOEXEC);
	if (t->fd < 0) {
		r = -errno;
		say("%s: %s", device, strerror(errno));
		goto fail;
	}
	r = tbfp_start(t);
	if (r)
		goto fail;
	*out = t;
	return 0;
fail:
	tbfp_close(t);
	return r;
}

void tbfp_close(struct tbfp *t)
{
	if (!t)
		return;
	if (t->fd >= 0) {
		if (t->running) {
			tbfp_cancel(t);
			simple(t, CMD_EXIT, 0x60);
		}
		close(t->fd);
	}
	if (t->dir >= 0)
		close(t->dir);
	if (t->data)
		explicit_bzero(t->data, DATA_LEN);
	if (t->service)
		explicit_bzero(t->service, SERVICE_LEN);
	free(t->data);
	free(t->service);
	free(t->file);
	free(t->params);
	free(t);
}
