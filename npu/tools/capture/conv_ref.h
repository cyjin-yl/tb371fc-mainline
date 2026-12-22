/* SPDX-License-Identifier: GPL-2.0-only */
/*
 * Integer reference for one quantised NHWC convolution, SAME padding, batch 1.
 * The scales are powers of two, so the requantisation is a shift, rounded half
 * away from zero. NNAPI does not define the rounding: TensorFlow Lite rounds twice
 * and is one step off in a few cases. No headers: the test module uses it too.
 */
#ifndef CONV_REF_H
#define CONV_REF_H

struct conv {
	unsigned int h, w, ci, co;	/* input height, width, channels; output channels */
	unsigned int k, stride;
	int zin, zfil, zout;		/* zero points */
	unsigned int shift;		/* in_scale * filter_scale / out_scale == 2^-shift */
	unsigned int sgn;		/* 1: int8 data, 0: uint8 */
};

static inline unsigned int conv_out(unsigned int n, unsigned int stride)
{
	return (n + stride - 1) / stride;
}

static inline int conv_pad(unsigned int n, unsigned int k, unsigned int stride)
{
	int p = (int)((conv_out(n, stride) - 1) * stride + k) - (int)n;

	return p > 0 ? p / 2 : 0;
}

static inline int conv_get(const struct conv *c, unsigned char v)
{
	return c->sgn ? (signed char)v : v;
}

/* fil is [co][k][k][ci], bias is [co] */
static inline void conv_ref(const struct conv *c, const unsigned char *in, const unsigned char *fil,
			    const int *bias, unsigned char *out)
{
	unsigned int oh = conv_out(c->h, c->stride), ow = conv_out(c->w, c->stride);
	int pt = conv_pad(c->h, c->k, c->stride), pl = conv_pad(c->w, c->k, c->stride);
	int lo = c->sgn ? -128 : 0, hi = c->sgn ? 127 : 255;
	unsigned int y, x, o, i, fy, fx;

	for (y = 0; y < oh; y++)
	for (x = 0; x < ow; x++)
	for (o = 0; o < c->co; o++) {
		int acc = bias[o], half = c->shift ? 1 << (c->shift - 1) : 0;

		for (fy = 0; fy < c->k; fy++)
		for (fx = 0; fx < c->k; fx++) {
			int iy = (int)(y * c->stride + fy) - pt, ix = (int)(x * c->stride + fx) - pl;

			if (iy < 0 || ix < 0 || iy >= (int)c->h || ix >= (int)c->w)
				continue;
			for (i = 0; i < c->ci; i++)
				acc += (conv_get(c, in[(iy * c->w + ix) * c->ci + i]) - c->zin) *
				       (conv_get(c, fil[((o * c->k + fy) * c->k + fx) * c->ci + i]) - c->zfil);
		}
		acc = acc >= 0 ? (acc + half) >> c->shift : -((-acc + half) >> c->shift);
		acc += c->zout;
		out[(y * ow + x) * c->co + o] = acc < lo ? lo : acc > hi ? hi : acc;
	}
}

#endif
