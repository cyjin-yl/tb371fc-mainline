/* SPDX-License-Identifier: GPL-2.0-only */
/*
 * The toy NPU of the tests. Its "network" format is invented and has nothing to do
 * with the real one. It shares three properties with what we expect there: NPU
 * addresses inside the network, a scratch buffer that is not in the patch list,
 * and input and output addresses that come with each run.
 */
#ifndef TOY_H
#define TOY_H

#include "../conv_ref.h"

#define TOY_MAGIC	0x4f59544e
#define TOY_IN		0x100
#define TOY_OUT		0x101
#define TOY_BLOCK	4096

struct toy_net {
	unsigned int magic;
	struct conv c;
	unsigned int fil, bias, scratch;	/* NPU addresses */
};

/* translate an NPU address, NULL if [iova, iova + n) is not mapped */
typedef void *(*toy_xlat)(void *ctx, unsigned int iova, unsigned int n);

static inline int toy_check(void *ctx, toy_xlat x, unsigned int net)
{
	const struct toy_net *n = x(ctx, net, sizeof(*n));

	return n && n->magic == TOY_MAGIC && x(ctx, n->fil, n->c.co * n->c.k * n->c.k * n->c.ci) &&
	       x(ctx, n->bias, n->c.co * 4) && x(ctx, n->scratch, 64) ? 0 : -1;
}

static inline int toy_run(void *ctx, toy_xlat x, unsigned int net, unsigned int in, unsigned int out)
{
	const struct toy_net *n = x(ctx, net, sizeof(*n));
	const struct conv *c = &n->c;
	unsigned int insz, outsz, i, *s;
	unsigned char *pi, *po;

	if (toy_check(ctx, x, net))
		return -1;
	insz = c->h * c->w * c->ci;
	outsz = conv_out(c->h, c->stride) * conv_out(c->w, c->stride) * c->co;
	pi = x(ctx, in, insz);
	po = x(ctx, out, outsz);
	s = x(ctx, n->scratch, 64);
	if (!pi || !po)
		return -1;
	conv_ref(c, pi, x(ctx, n->fil, 1), x(ctx, n->bias, 4), po);
	for (i = 0; i < 16; i++)
		s[i] = s[i] * 31 + po[i];
	return 0;
}

#endif
