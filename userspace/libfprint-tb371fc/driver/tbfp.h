/* SPDX-License-Identifier: LGPL-2.1-or-later */
/*
 * Requests to goodixfp, the secure-world program of the fingerprint reader in
 * the Lenovo TB371FC, through /dev/tb371fc-fp. No dependency but the C library.
 * The meaning of the commands was learned by watching inputs and outputs, see
 * docs/fingerprint.md of tb371fc-mainline.
 */
#pragma once

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#define TBFP_DEVICE	"/dev/tb371fc-fp"
#define TBFP_STORE	"/var/lib/tb371fc-fp"
#define TBFP_PARAMS	"/usr/lib/firmware/lenovo/tb371fc/goodixfp-params.bin"
#define TBFP_STAGES	20
#define TBFP_MAX_FINGERS 10

/* error numbers of the program (names as the stock library prints them) */
#define TBFP_NOT_MATCH		1006
#define TBFP_DUPLICATE_AREA	1045
#define TBFP_MATCH_RETRY	1064
#define TBFP_TOO_FAST		1094

struct tbfp;

struct tbfp_event {
	bool down, up;		/* finger */
	bool image;		/* an image was taken and used */
	uint32_t error;		/* of the program, for that image; 0: enrolled a sample, or recognised */
	uint32_t finger;	/* recognised (tbfp_auth), or completely captured (tbfp_enroll) */
};

/* Functions return 0, a negative errno, or the positive error number of the program. */

/* power the sensor; dir must exist, params may be NULL */
int tbfp_open(struct tbfp **t, const char *device, const char *dir, const char *params);
void tbfp_close(struct tbfp *t);
/* the start sequence; also gets the program out of any other state */
int tbfp_start(struct tbfp *t);
/* readable when the sensor wants tbfp_interrupt() */
int tbfp_fd(const struct tbfp *t);
int tbfp_interrupt(struct tbfp *t, struct tbfp_event *ev);

int tbfp_auth(struct tbfp *t);
int tbfp_enroll(struct tbfp *t);
int tbfp_enroll_save(struct tbfp *t, uint32_t finger);
int tbfp_cancel(struct tbfp *t);
int tbfp_list(struct tbfp *t, uint32_t *fingers, unsigned *n);
int tbfp_remove(struct tbfp *t, uint32_t finger);

/* for messages without personal data; may be NULL */
extern void (*tbfp_log)(const char *text);
/* the ioctl, to be replaced in tests */
extern int (*tbfp_ioctl)(int fd, unsigned long request, void *arg);
