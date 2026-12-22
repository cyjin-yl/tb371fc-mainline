// SPDX-License-Identifier: GPL-2.0-only
/*
 * A libneuralnetworks.so for the tests: one device, "qti-hta", which supports only
 * uint8 CONV_2D with at least 16 channels and sends it to toy_hal.
 */
#include <fcntl.h>
#include <stdio.h>
#include <string.h>

#include "wire.h"

#define API(n) int ANeuralNetworks##n
struct type { int32_t type; uint32_t rank; const uint32_t *dims; float scale; int32_t zero; };
struct model {
	struct { struct type t; uint32_t d[4]; const void *v; uint8_t s[8]; } o[16];
	int n, op;
	uint32_t in[8], out;
};
struct comp { struct req r; };
struct exec { struct comp *c; const void *in; void *out; };

static int req = -1, resp;

API(_getDeviceCount)(uint32_t *n) { *n = 1; return 0; }
API(_getDevice)(uint32_t i, void **d) { *d = (void *)(uintptr_t)(i + 1); return 0; }
API(Device_getName)(void *d, const char **s) { (void)d; *s = "qti-hta"; return 0; }
API(Device_getVersion)(void *d, const char **s) { (void)d; *s = "mock"; return 0; }
API(Device_getType)(void *d, int32_t *t) { (void)d; *t = 4; return 0; }
API(Device_getFeatureLevel)(void *d, int64_t *l) { (void)d; *l = 29; return 0; }
API(Model_create)(struct model **m) { *m = calloc(1, sizeof(**m)); return 0; }
void ANeuralNetworksModel_free(struct model *m) { free(m); }
void ANeuralNetworksCompilation_free(struct comp *c) { free(c); }
void ANeuralNetworksExecution_free(struct exec *e) { free(e); }

API(Model_addOperand)(struct model *m, const struct type *t)
{
	m->o[m->n].t = *t;
	if (t->rank)
		memcpy(m->o[m->n].d, t->dims, t->rank * 4);
	m->n++;
	return 0;
}

API(Model_setOperandValue)(struct model *m, int32_t i, const void *v, size_t n)
{
	/* as the real one: small values are copied, large ones must stay */
	m->o[i].v = n <= 8 ? memcpy(m->o[i].s, v, n) : v;
	return 0;
}

API(Model_setOperandSymmPerChannelQuantParams)(struct model *m, int32_t i, const void *p)
{
	(void)m, (void)i, (void)p;
	return 0;
}

API(Model_addOperation)(struct model *m, int32_t op, uint32_t ni, const uint32_t *in, uint32_t no,
			const uint32_t *out)
{
	(void)no;
	m->op = op;
	memcpy(m->in, in, ni * 4);
	m->out = *out;
	return 0;
}

API(Model_identifyInputsAndOutputs)(struct model *m, uint32_t a, const uint32_t *b, uint32_t c,
				    const uint32_t *d)
{
	(void)m, (void)a, (void)b, (void)c, (void)d;
	return 0;
}

API(Model_finish)(struct model *m) { (void)m; return 0; }

API(Model_getSupportedOperationsForDevices)(struct model *m, void *const *d, uint32_t n, _Bool *ok)
{
	(void)d, (void)n;
	*ok = m->op == 3 && m->o[m->in[0]].t.type == 5 && m->o[m->in[0]].d[3] >= 16;
	return 0;
}

API(Compilation_createForDevices)(struct model *m, void *const *d, uint32_t n, struct comp **out)
{
	struct comp *c = calloc(1, sizeof(*c));
	uint32_t *di = m->o[m->in[0]].d, *df = m->o[m->in[1]].d, *o = m->o[m->out].d;
	float s = m->o[m->out].t.scale / (m->o[m->in[0]].t.scale * m->o[m->in[1]].t.scale);
	const char *dir = getenv("TOY_DIR");
	char p[300];
	(void)d, (void)n;

	if (req < 0) {
		snprintf(p, sizeof(p), "%s/req", dir);
		req = open(p, O_RDWR);
		snprintf(p, sizeof(p), "%s/resp", dir);
		resp = open(p, O_RDWR);
		if (req < 0 || resp < 0)
			return 5;
	}
	c->r = (struct req){ .net = -1, .in = di[1] * di[2] * di[3], .out = o[1] * o[2] * o[3],
			     .fil = df[0] * df[1] * df[2] * df[3] };
	c->r.c = (struct conv){ .h = di[1], .w = di[2], .ci = di[3], .co = df[0], .k = df[1],
				.zin = m->o[m->in[0]].t.zero, .zfil = m->o[m->in[1]].t.zero,
				.zout = m->o[m->out].t.zero };
	memcpy(&c->r.c.stride, m->o[m->in[4]].v, 4);
	while (s > 1) {
		s /= 2;
		c->r.c.shift++;
	}
	xfer(req, &c->r, sizeof(c->r), 1);
	xfer(req, (void *)m->o[m->in[1]].v, c->r.fil, 1);
	xfer(req, (void *)m->o[m->in[2]].v, c->r.c.co * 4, 1);
	xfer(resp, &c->r.net, 4, 0);
	*out = c;
	return 0;
}

API(Compilation_finish)(struct comp *c) { (void)c; return 0; }

API(Execution_create)(struct comp *c, struct exec **e)
{
	*e = calloc(1, sizeof(**e));
	(*e)->c = c;
	return 0;
}

API(Execution_setInput)(struct exec *e, int32_t i, const void *t, const void *p, size_t n)
{
	(void)i, (void)t, (void)n;
	e->in = p;
	return 0;
}

API(Execution_setOutput)(struct exec *e, int32_t i, const void *t, void *p, size_t n)
{
	(void)i, (void)t, (void)n;
	e->out = p;
	return 0;
}

API(Execution_compute)(struct exec *e)
{
	xfer(req, &e->c->r, sizeof(e->c->r), 1);
	xfer(req, (void *)e->in, e->c->r.in, 1);
	xfer(resp, e->out, e->c->r.out, 0);
	return 0;
}
