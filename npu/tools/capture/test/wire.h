/* SPDX-License-Identifier: GPL-2.0-only */
/* Between mock_nn.so (in nnprobe) and toy_hal: two fifos in $TOY_DIR */
#ifndef WIRE_H
#define WIRE_H

#include <stdint.h>
#include <stdlib.h>
#include <unistd.h>

#include "../conv_ref.h"

/* followed by filter and bias (net < 0, compile), or by the input (run) */
struct req { int net; struct conv c; uint32_t in, out, fil; };

static inline void xfer(int fd, void *p, size_t n, int wr)
{
	while (n) {
		ssize_t r = wr ? write(fd, p, n) : read(fd, p, n);

		if (r <= 0)
			_exit(9);
		p = (char *)p + r;
		n -= r;
	}
}
#endif
