/* SPDX-License-Identifier: LGPL-2.1-or-later */
/*
 * LD_PRELOAD library that takes the place of /dev/tb371fc-fp: a simulation of
 * the sensor and its program, as far as we know them. It tests our side only.
 * It does not show how the real program reacts to a finger.
 *
 * FAKE_FINGER names a file. While a finger is wanted, one touches the sensor
 * every 0.2 s: "1".."9" is which finger, "s" a touch that is too short, and
 * nothing at all if there is no such file.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/syscall.h>
#include <unistd.h>

struct xfer {
	uint64_t req, rsp, data, service;
	uint32_t req_len, rsp_len, data_len, service_len, service_id, reserved;
};
#define NUMBER(i)	(0x9abc0000u + (i))
#define DIR		"/data/vendor_de/0/fpdata/"
#define LIST		"fake_list.so"

static int fd = -1, wake = -1;
static volatile int wanted;		/* 0, 1010 or 1007 */
static volatile int touch;		/* 1: down, 2: up, not read yet */
static int images, samples, last, retried;
static uint32_t fingers[11];		/* number of them first */
static struct { int cmd; char name[80]; const void *p; uint32_t len; } todo[4];
static int n_todo, at_todo;

static void *toucher(void *unused)
{
	int down = 0;

	for (;;) {
		uint32_t one = 1;

		usleep(100000);
		if (!wanted && !down)
			continue;
		if (!down && access(getenv("FAKE_FINGER") ?: "", R_OK))
			continue;
		down = !down;
		touch = down ? 1 : 2;
		if (write(wake, &one, 4) != 4)
			return unused;
	}
}

static int fake_open(const char *path, int flags, mode_t mode)
{
	pthread_t t;
	int p[2];

	if (strcmp(path, "/dev/tb371fc-fp"))
		return syscall(SYS_openat, AT_FDCWD, path, flags, mode);
	if (pipe2(p, O_CLOEXEC))
		return -1;
	fd = p[0];
	wake = p[1];
	wanted = 0;
	pthread_create(&t, NULL, toucher, NULL);
	pthread_detach(t);
	return fd;
}
#define OPEN(name) int name(const char *path, int flags, ...) \
{ va_list a; mode_t m; va_start(a, flags); m = flags & (O_CREAT | O_TMPFILE) ? va_arg(a, mode_t) : 0; va_end(a); \
  return fake_open(path, flags, m); }
OPEN(open)
OPEN(open64)

static void ask(int cmd, const char *name, const void *p, uint32_t len)
{
	todo[n_todo].cmd = cmd;
	snprintf(todo[n_todo].name, sizeof(todo[0].name), DIR "%s", name);
	todo[n_todo].p = p;
	todo[n_todo++].len = len;
}

static uint32_t finger_now(void)
{
	FILE *f = fopen(getenv("FAKE_FINGER") ?: "", "r");
	int c = f ? fgetc(f) : 's';

	if (f)
		fclose(f);
	return c >= '1' && c <= '9' ? NUMBER(c - '0') : 0;
}

static int known(uint32_t finger)
{
	for (uint32_t i = 1; i <= fingers[0]; i++)
		if (fingers[i] == finger)
			return i;
	return 0;
}

static void image(uint32_t *d)
{
	uint32_t finger = finger_now();

	d[0x18] = 0x80;
	if (!finger) {
		d[3] = 1094;
	} else if (wanted == 1010) {
		if (known(finger))
			memcpy((char *)d + 0x2222, &finger, 4);
		else
			d[3] = retried++ ? 1006 : 1064;
	} else if (samples == 3 && last != images) {	/* the 4th sample is refused once */
		last = images;
		samples += images > 4;
		d[3] = images > 4 ? 0 : 1045;
	} else if (++samples == 20) {
		static char name[60];

		snprintf(name, sizeof(name), "asp_template_features_0_%d.so", (int)finger);
		ask(1, name, "x", 1);
	}
}

static void command(uint32_t cmd, uint32_t *d)
{
	int i;

	switch (cmd) {
	case 1014:
		fingers[0] = 0;
		ask(0, LIST, NULL, sizeof(fingers));
		break;
	case 1006:
		d[0x18] = 0x1234;
		break;
	case 1010:
	case 1007:
		wanted = cmd;
		images = samples = last = 0;
		break;
	case 1000: case 1002: case 1008: case 1009:
		wanted = 0;
		break;
	case 1012:
		fingers[++fingers[0]] = d[0x19];
		ask(1, LIST, fingers, sizeof(fingers));
		break;
	case 1013:
		i = known(d[0x19]);
		if (!i)
			break;
		fingers[i] = fingers[fingers[0]--];
		ask(1, LIST, fingers, sizeof(fingers));
		break;
	case 1015:
		d[0x18] = fingers[0];
		memcpy(d + 0x8c / 4, fingers + 1, 40);
		break;
	case 1016:
		if (d[0x18]) {		/* the last answer again */
			d[3] = 0;
			images += !retried;
			image(d);
		} else {
			retried = 0;
			d[0x18] = touch == 1 ? 2 : touch == 2 ? 4 : 0;
			touch = 0;
		}
	}
}

int ioctl(int f, unsigned long request, ...)
{
	struct xfer *x;
	uint32_t *s;
	va_list a;

	va_start(a, request);
	x = va_arg(a, struct xfer *);
	va_end(a);
	if (f != fd || f < 0 || (request >> 8 & 0xff) != 'F')
		return syscall(SYS_ioctl, f, request, x);
	if ((request & 0xff) == 0x70)
		return 0;

	s = (uint32_t *)(uintptr_t)x->service;
	if (x->service_id) {
		if (!s[1] && !todo[at_todo].cmd)
			memcpy(fingers, s + 3, sizeof(fingers));
		at_todo++;
	} else {
		n_todo = at_todo = 0;
		command(((uint32_t *)(uintptr_t)x->req)[8], (uint32_t *)(uintptr_t)x->data);
	}
	x->service_id = 0;
	if (at_todo == n_todo)
		return 0;
	memset(s, 0, 0x110);
	s[0] = todo[at_todo].cmd;
	strcpy((char *)(s + 1), todo[at_todo].name);
	s[0x108 / 4] = todo[at_todo].len;
	if (todo[at_todo].cmd == 1)
		memcpy(s + 0x110 / 4, todo[at_todo].p, todo[at_todo].len);
	x->service_id = 0x7000;
	return 1;
}
