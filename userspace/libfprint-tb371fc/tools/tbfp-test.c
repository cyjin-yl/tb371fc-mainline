/* SPDX-License-Identifier: LGPL-2.1-or-later */
/*
 * tbfp-test DIR PARAMS|- STEP...: the protocol without libfprint. Steps:
 *   list, cycles:N (start again), auth:S and enroll:S (wait S seconds, then cancel),
 *   remove-first
 * The numbers of the fingers are random and stay on the tablet; list shows only how many there are.
 */
#include <errno.h>
#include <poll.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include "../driver/tbfp.h"

static void log_line(const char *s) { fprintf(stderr, "  %s\n", s); }
static double now(void) { struct timespec t; clock_gettime(CLOCK_MONOTONIC, &t); return t.tv_sec + t.tv_nsec / 1e9; }

static int wait_finger(struct tbfp *t, int seconds, int enroll)
{
	double end = now() + seconds;
	struct pollfd p = { .fd = tbfp_fd(t), .events = POLLIN };
	int samples = 0, irqs = 0;

	while (now() < end) {
		struct tbfp_event ev;
		int r;

		if (poll(&p, 1, 200) != 1)
			continue;
		irqs++;
		if ((r = tbfp_interrupt(t, &ev)))
			return r;
		if (!ev.image)
			continue;
		if (enroll) {
			printf("sample %d, error %u\n", samples += !ev.error, ev.error);
			if (ev.finger)
				return tbfp_enroll_save(t, ev.finger);
		} else {
			printf("%s, error %u\n", ev.finger ? "RECOGNISED" : "not recognised", ev.error);
			if (ev.finger)
				return 0;
		}
	}
	printf("%d interrupts, no more waiting\n", irqs);
	return tbfp_cancel(t);
}

int main(int argc, char **argv)
{
	struct tbfp *t;
	double t0 = now();
	int r, i;

	if (argc < 3)
		return 2;
	tbfp_log = log_line;
	r = tbfp_open(&t, TBFP_DEVICE, argv[1], strcmp(argv[2], "-") ? argv[2] : NULL);
	printf("open: %d, %.0f ms\n", r, (now() - t0) * 1e3);
	if (r)
		return 1;
	for (i = 3; i < argc && !r; i++) {
		const char *v = strchr(argv[i], ':');
		int n = v ? atoi(v + 1) : 0;
		uint32_t list[TBFP_MAX_FINGERS];
		unsigned count = 0;

		t0 = now();
		if (!strcmp(argv[i], "list")) {
			r = tbfp_list(t, list, &count);
			printf("%u fingers\n", count);
		} else if (!strncmp(argv[i], "cycles:", 7)) {
			for (; n > 0 && !r; n--)
				r = tbfp_start(t);
		} else if (!strncmp(argv[i], "auth:", 5)) {
			if (!(r = tbfp_auth(t)))
				r = wait_finger(t, n, 0);
		} else if (!strncmp(argv[i], "enroll:", 7)) {
			if (!(r = tbfp_enroll(t)))
				r = wait_finger(t, n, 1);
		} else if (!strcmp(argv[i], "remove-first")) {
			if (!(r = tbfp_list(t, list, &count)))
				r = count ? tbfp_remove(t, list[0]) : -ENOENT;
		} else {
			r = -EINVAL;
		}
		printf("%s: %d, %.0f ms\n", argv[i], r, (now() - t0) * 1e3);
	}
	tbfp_close(t);
	return r != 0;
}
