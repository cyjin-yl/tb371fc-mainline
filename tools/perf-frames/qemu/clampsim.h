/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#include <linux/ioctl.h>
#include <linux/types.h>

struct clampsim_work {
	__u64 work_ns;		/* in: work, as time on the fastest CPU at its top clock */
	__u32 want_khz, pad;	/* in: "slow" means a little CPU, or below this */
	__u64 little_ns, mid_ns, prime_ns;	/* out: run time per cluster */
	__u64 khz_ns;		/* out: sum of clock (MHz) times run time */
	__u64 slow_ns;		/* out: run time that was "slow" */
	__s64 reach_ns;		/* out: time until not "slow", or -1 */
};

#define CLAMPSIM_WORK _IOWR('c', 1, struct clampsim_work)
