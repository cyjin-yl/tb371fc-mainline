// SPDX-License-Identifier: GPL-2.0-only
/*
 * nnprobe: ask one NNAPI device what it supports, and let it compile and run one
 * tiny convolution that this file makes up. The weights, inputs and expected
 * outputs come from a fixed random sequence, no other data is involved.
 *
 *   nnprobe list
 *   nnprobe grid [-d DEVICE]
 *   nnprobe run  [-d DEVICE] [-c CONFIG|auto] [-i 1,2,1] [-D] [-o DIR]
 *
 *   -i  which inputs to run, one after the other
 *   -D  first load a second, different network and keep it, so that the buffers of
 *       the real one get other NPU addresses
 *   -o  write in-N.bin and out-N.bin there, to find them again in the recording
 *
 * Exit status: 0 good, 1 error, 2 no such device, 3 network not supported, 4 it ran
 * but the result is more than one step away from the reference.
 *
 * The declarations are our own, written from the public NNAPI reference
 * (developer.android.com/ndk/reference/group/neural-networks). Builds in Termux:
 * clang -O2 -o nnprobe nnprobe.c -ldl
 */
#include <dlfcn.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

#include "conv_ref.h"

typedef struct NNModel NNModel;
typedef struct NNComp NNComp;
typedef struct NNExec NNExec;
typedef struct NNDev NNDev;

struct nn_type {
	int32_t type;
	uint32_t rank;
	const uint32_t *dims;
	float scale;
	int32_t zero;
};

struct nn_perch {
	uint32_t dim, count;
	const float *scales;
};

enum {
	T_INT32 = 1, T_TENSOR_INT32 = 4, T_U8 = 5, T_I8_PERCH = 11, T_I8 = 14,
	OP_ADD = 0, OP_AVGPOOL = 1, OP_CONV = 3, OP_DWCONV = 4, OP_FC = 9, OP_MAXPOOL = 17, OP_RELU = 19,
	PAD_SAME = 1,
};

/* name, arguments; all return int, 0 is success */
#define FUNCS(X) \
	X(_getDeviceCount, (uint32_t *)) \
	X(_getDevice, (uint32_t, NNDev **)) \
	X(Device_getName, (const NNDev *, const char **)) \
	X(Device_getVersion, (const NNDev *, const char **)) \
	X(Device_getType, (const NNDev *, int32_t *)) \
	X(Device_getFeatureLevel, (const NNDev *, int64_t *)) \
	X(Model_create, (NNModel **)) \
	X(Model_addOperand, (NNModel *, const struct nn_type *)) \
	X(Model_setOperandValue, (NNModel *, int32_t, const void *, size_t)) \
	X(Model_setOperandSymmPerChannelQuantParams, (NNModel *, int32_t, const struct nn_perch *)) \
	X(Model_addOperation, (NNModel *, int32_t, uint32_t, const uint32_t *, uint32_t, const uint32_t *)) \
	X(Model_identifyInputsAndOutputs, (NNModel *, uint32_t, const uint32_t *, uint32_t, const uint32_t *)) \
	X(Model_finish, (NNModel *)) \
	X(Model_getSupportedOperationsForDevices, (const NNModel *, const NNDev *const *, uint32_t, bool_ *)) \
	X(Compilation_createForDevices, (NNModel *, const NNDev *const *, uint32_t, NNComp **)) \
	X(Compilation_finish, (NNComp *)) \
	X(Execution_create, (NNComp *, NNExec **)) \
	X(Execution_setInput, (NNExec *, int32_t, const struct nn_type *, const void *, size_t)) \
	X(Execution_setOutput, (NNExec *, int32_t, const struct nn_type *, void *, size_t)) \
	X(Execution_compute, (NNExec *))
typedef _Bool bool_;
#define DECL(n, a) static int (*nn##n) a;
FUNCS(DECL)
static void (*nnModel_free)(NNModel *), (*nnCompilation_free)(NNComp *), (*nnExecution_free)(NNExec *);

static void die(const char *what, int r)
{
	printf("FAIL %s: %d\n", what, r);
	exit(1);
}
#define NN(call) do { int r_ = nn##call; if (r_) die(#call, r_); } while (0)

static void load_nnapi(void)
{
	const char *path = getenv("NNPROBE_LIB");
	void *h = dlopen(path ? path : "libneuralnetworks.so", RTLD_NOW);

	if (!h && !path)
		h = dlopen("/apex/com.android.neuralnetworks/lib64/libneuralnetworks.so", RTLD_NOW);
	if (!h) {
		printf("FAIL dlopen: %s\n", dlerror());
		exit(1);
	}
#define SYM(n, a) \
	if (!(*(void **)&nn##n = dlsym(h, "ANeuralNetworks" #n))) \
		die("no symbol ANeuralNetworks" #n, 0);
	FUNCS(SYM)
	*(void **)&nnModel_free = dlsym(h, "ANeuralNetworksModel_free");
	*(void **)&nnCompilation_free = dlsym(h, "ANeuralNetworksCompilation_free");
	*(void **)&nnExecution_free = dlsym(h, "ANeuralNetworksExecution_free");
	if (!nnModel_free || !nnCompilation_free || !nnExecution_free)
		die("no symbol *_free", 0);
}

static double now(void)
{
	struct timespec t;

	clock_gettime(CLOCK_MONOTONIC, &t);
	return t.tv_sec * 1e3 + t.tv_nsec / 1e6;
}

static NNDev *find_device(const char *want, int print)
{
	NNDev *found = NULL;
	uint32_t n, i;

	NN(_getDeviceCount(&n));
	for (i = 0; i < n; i++) {
		const char *name = "?", *ver = "?";
		int64_t level = 0;
		int32_t type = 0;
		NNDev *d;

		NN(_getDevice(i, &d));
		NN(Device_getName(d, &name));
		NN(Device_getVersion(d, &ver));
		NN(Device_getType(d, &type));
		NN(Device_getFeatureLevel(d, &level));
		if (print)
			printf("device %s version \"%s\" type %d level %lld\n", name, ver, type,
			       (long long)level);
		if (!strcmp(name, want))
			found = d;
	}
	return found;
}

/* ---- the network ---- */

struct config {
	const char *name;
	unsigned int hw, ci, co, k, stride;
	enum { U8, I8 } type;
};

/* the smallest first; "auto" takes the first one that the device supports */
static const struct config configs[] = {
	{ "u8-8x8x8-k1", 8, 8, 8, 1, 1, U8 },
	{ "u8-8x8x16-k1", 8, 16, 16, 1, 1, U8 },
	{ "u8-8x8x8-k3", 8, 8, 8, 3, 1, U8 },
	{ "u8-16x16x16-k3", 16, 16, 16, 3, 1, U8 },
	{ "u8-16x16x16-k3s2", 16, 16, 16, 3, 2, U8 },
	{ "u8-32x32x16-k3", 32, 16, 16, 3, 1, U8 },
	{ "i8-8x8x8-k1", 8, 8, 8, 1, 1, I8 },
	{ "i8-8x8x16-k1", 8, 16, 16, 1, 1, I8 },
	{ "i8-16x16x16-k3", 16, 16, 16, 3, 1, I8 },
	{ "i8-32x32x16-k3", 32, 16, 16, 3, 1, I8 },
	{ "u8-32x32x32-k3", 32, 32, 32, 3, 1, U8 },
	{ "u8-64x64x32-k3", 64, 32, 32, 3, 1, U8 },
};
#define NCONFIGS (sizeof(configs) / sizeof(*configs))

struct net {
	struct conv c;
	size_t in_size, out_size, fil_size;
	uint8_t *fil;
	int32_t *bias;
	NNModel *model;
};

static uint32_t rnd(uint32_t *s)		/* xorshift32 */
{
	*s ^= *s << 13;
	*s ^= *s >> 17;
	*s ^= *s << 5;
	return *s;
}

static uint32_t operands;	/* in the model that is being built, one at a time */

static NNModel *model_new(void)
{
	NNModel *m;

	NN(Model_create(&m));
	operands = 0;
	return m;
}

static uint32_t operand(NNModel *m, int32_t type, uint32_t rank, const uint32_t *dims, float scale,
			int32_t zero, const void *value, size_t size)
{
	struct nn_type t = { type, rank, dims, scale, zero };

	NN(Model_addOperand(m, &t));
	if (value)
		NN(Model_setOperandValue(m, operands, value, size));
	return operands++;
}

static uint32_t scalar(NNModel *m, int32_t v)
{
	return operand(m, T_INT32, 0, NULL, 0, 0, &v, sizeof(v));
}

static void net_make(struct net *n, const struct config *f, uint32_t seed)
{
	uint32_t s = seed, i, idx[7], out;
	uint32_t din[4] = { 1, f->hw, f->hw, f->ci }, dfil[4] = { f->co, f->k, f->k, f->ci };
	uint32_t dbias[1] = { f->co }, dout[4];
	int32_t t = f->type == I8 ? T_I8 : T_U8;
	float scales[64], fs = .5f;
	unsigned int spread;
	struct conv *c = &n->c;

	*c = (struct conv){ .h = f->hw, .w = f->hw, .ci = f->ci, .co = f->co, .k = f->k,
			    .stride = f->stride, .sgn = f->type == I8 };
	if (!c->sgn)
		c->zin = c->zfil = c->zout = 128;
	/* a sum of random products grows with the root of their number; aim at +-40 */
	for (c->shift = 7, spread = 1; spread < f->k * f->k * f->ci; spread *= 4)
		c->shift++;

	n->in_size = c->h * c->w * c->ci;
	n->out_size = conv_out(c->h, c->stride) * conv_out(c->w, c->stride) * c->co;
	n->fil_size = f->co * f->k * f->k * f->ci;
	n->fil = malloc(n->fil_size);
	n->bias = malloc(f->co * sizeof(int32_t));
	for (i = 0; i < n->fil_size; i++) {
		n->fil[i] = rnd(&s) >> 11;
		if (c->sgn && n->fil[i] == 0x80)	/* not allowed in symmetric types */
			n->fil[i] = 0x81;
	}
	for (i = 0; i < f->co; i++)
		n->bias[i] = (int32_t)(rnd(&s) % 20001) - 10000;

	dout[0] = 1;
	dout[1] = conv_out(c->h, c->stride);
	dout[2] = conv_out(c->w, c->stride);
	dout[3] = c->co;
	n->model = model_new();
	idx[0] = operand(n->model, t, 4, din, .5f, c->zin, NULL, 0);
	if (c->sgn) {
		struct nn_perch pc = { 0, f->co, scales };

		for (i = 0; i < f->co; i++)
			scales[i] = fs;
		idx[1] = operand(n->model, T_I8_PERCH, 4, dfil, 0, 0, NULL, 0);
		NN(Model_setOperandSymmPerChannelQuantParams(n->model, idx[1], &pc));
		NN(Model_setOperandValue(n->model, idx[1], n->fil, n->fil_size));
	} else {
		idx[1] = operand(n->model, t, 4, dfil, fs, c->zfil, n->fil, n->fil_size);
	}
	idx[2] = operand(n->model, T_TENSOR_INT32, 1, dbias, c->sgn ? 0 : .25f, 0, n->bias, f->co * 4);
	idx[3] = scalar(n->model, PAD_SAME);
	idx[4] = scalar(n->model, f->stride);
	idx[5] = scalar(n->model, f->stride);
	idx[6] = scalar(n->model, 0);			/* no activation */
	out = operand(n->model, t, 4, dout, .25f * (float)(1u << c->shift), c->zout, NULL, 0);
	NN(Model_addOperation(n->model, OP_CONV, 7, idx, 1, &out));
	NN(Model_identifyInputsAndOutputs(n->model, 1, idx, 1, &out));
	NN(Model_finish(n->model));
}

static void net_free(struct net *n)
{
	nnModel_free(n->model);
	free(n->fil);
	free(n->bias);
}

static int supported(const NNModel *m, const NNDev *d)
{
	bool_ ok[1] = { 0 };
	int r = nnModel_getSupportedOperationsForDevices(m, &d, 1, ok);

	return r ? -r : ok[0];
}

/* other single operations, for the table only */
static void grid_other(const NNDev *d)
{
	static const struct { const char *name; int op; } ops[] = {
		{ "ADD", OP_ADD }, { "RELU", OP_RELU }, { "MAX_POOL_2D", OP_MAXPOOL },
		{ "AVERAGE_POOL_2D", OP_AVGPOOL }, { "DEPTHWISE_CONV_2D", OP_DWCONV },
		{ "FULLY_CONNECTED", OP_FC } };
	static const uint32_t dim[4] = { 1, 16, 16, 16 }, dfil[4] = { 1, 3, 3, 16 }, dch[1] = { 16 };
	static const uint32_t dfcf[2] = { 16, 4096 }, dfco[2] = { 1, 16 };
	static uint8_t zero[65536];
	int32_t t = T_U8;
	unsigned int i;

	memset(zero, 128, sizeof(zero));
	for (i = 0; i < sizeof(ops) / sizeof(*ops); i++) {
		uint32_t in[8], io[2], out, n = 0, nio = 1;
		NNModel *m = model_new();

		io[0] = in[n++] = operand(m, t, 4, dim, .5f, 128, NULL, 0);
		switch (ops[i].op) {
		case OP_ADD:
			io[1] = in[n++] = operand(m, t, 4, dim, .5f, 128, NULL, 0);
			nio = 2;
			in[n++] = scalar(m, 0);
			break;
		case OP_MAXPOOL:
		case OP_AVGPOOL:		/* padding, strides, filter, activation */
			in[n++] = scalar(m, PAD_SAME);
			in[n++] = scalar(m, 1);
			in[n++] = scalar(m, 1);
			in[n++] = scalar(m, 3);
			in[n++] = scalar(m, 3);
			in[n++] = scalar(m, 0);
			break;
		case OP_DWCONV:
			in[n++] = operand(m, t, 4, dfil, .5f, 128, zero, 144);
			in[n++] = operand(m, T_TENSOR_INT32, 1, dch, .25f, 0, memset(zero + 60000, 0, 64), 64);
			in[n++] = scalar(m, PAD_SAME);
			in[n++] = scalar(m, 1);
			in[n++] = scalar(m, 1);
			in[n++] = scalar(m, 1);
			in[n++] = scalar(m, 0);
			break;
		case OP_FC: {
			static uint8_t w[65536];

			in[n++] = operand(m, t, 2, dfcf, .5f, 128, w, sizeof(w));
			in[n++] = operand(m, T_TENSOR_INT32, 1, dch, .25f, 0, memset(zero + 60000, 0, 64), 64);
			in[n++] = scalar(m, 0);
			break;
		}
		}
		/* RELU and the pools must keep the scale of the input */
		if (ops[i].op == OP_FC)
			out = operand(m, t, 2, dfco, 64, 128, NULL, 0);
		else
			out = operand(m, t, 4, dim, ops[i].op == OP_DWCONV ? 64 : .5f, 128, NULL, 0);
		NN(Model_addOperation(m, ops[i].op, n, in, 1, &out));
		NN(Model_identifyInputsAndOutputs(m, nio, io, 1, &out));
		NN(Model_finish(m));
		printf("op %-20s u8 16x16x16 supported %d\n", ops[i].name, supported(m, d));
		nnModel_free(m);
	}
}

static void grid(const NNDev *d)
{
	static const unsigned int hw[] = { 8, 32, 64 }, ch[] = { 1, 3, 8, 16, 32 }, k[] = { 1, 3, 5 };
	unsigned int a, b, c, s, t;

	for (t = 0; t < 2; t++)
	for (a = 0; a < 3; a++)
	for (b = 0; b < 5; b++) {
		printf("conv %s %2ux%-2u ch %2u->%2u:", t ? "i8" : "u8", hw[a], hw[a], ch[b],
		       ch[b] < 8 ? 8 : ch[b]);
		for (c = 0; c < 3; c++)
			for (s = 1; s <= 2; s++) {
				struct config f = { "", hw[a], ch[b], ch[b] < 8 ? 8 : ch[b], k[c], s,
						    t ? I8 : U8 };
				struct net n;

				net_make(&n, &f, 1);
				printf(" k%us%u=%d", k[c], s, supported(n.model, d));
				net_free(&n);
			}
		putchar('\n');
	}
	grid_other(d);
}

/* ---- run ---- */

static void save(const char *dir, const char *what, int i, const void *p, size_t n)
{
	char path[512];
	FILE *f;

	if (!dir)
		return;
	snprintf(path, sizeof(path), "%s/%s-%d.bin", dir, what, i);
	f = fopen(path, "wb");
	if (!f || fwrite(p, 1, n, f) != n || fclose(f))
		die("write the test data", 0);
}

static NNComp *compile(const struct net *n, const NNDev *d, const char *what)
{
	double t = now();
	NNComp *c;

	NN(Compilation_createForDevices(n->model, &d, 1, &c));
	NN(Compilation_finish(c));
	printf("compile %s: %.1f ms\n", what, now() - t);
	return c;
}

static int run(const struct net *n, NNComp *comp, int input, const char *dir)
{
	uint8_t *in = malloc(n->in_size), *out = malloc(n->out_size), *ref = malloc(n->out_size);
	uint32_t s = 0x1234567u * (uint32_t)input;
	size_t i, diff = 0;
	int max = 0;
	NNExec *e;
	double t;

	for (i = 0; i < n->in_size; i++)
		in[i] = rnd(&s) >> 9;
	memset(out, 0x5a, n->out_size);
	conv_ref(&n->c, in, n->fil, n->bias, ref);
	NN(Execution_create(comp, &e));
	NN(Execution_setInput(e, 0, NULL, in, n->in_size));
	NN(Execution_setOutput(e, 0, NULL, out, n->out_size));
	t = now();
	NN(Execution_compute(e));
	t = now() - t;
	nnExecution_free(e);
	for (i = 0; i < n->out_size; i++) {
		int a = abs(conv_get(&n->c, out[i]) - conv_get(&n->c, ref[i]));

		diff += a != 0;
		max = a > max ? a : max;
	}
	/* another rounding of halves is allowed and does not matter for the recording */
	printf("%s input %d: %.2f ms, %zu of %zu bytes differ from the reference, by at most %d\n",
	       max <= 1 ? "ok  " : "FAIL", input, t, diff, n->out_size, max);
	save(dir, "in", input, in, n->in_size);
	save(dir, "out", input, out, n->out_size);
	free(in);
	free(out);
	free(ref);
	return max > 1;
}

int main(int argc, char **argv)
{
	const char *want = "qti-hta", *conf = "auto", *inputs = "1,2,1", *dir = NULL, *p;
	const struct config *f = NULL;
	int decoy = 0, opt, bad = 0;
	struct net n, dn;
	NNComp *c, *dc = NULL;
	NNDev *d;
	size_t i;

	if (argc < 2)
		goto usage;
	while ((opt = getopt(argc - 1, argv + 1, "d:c:i:o:D")) != -1)
		switch (opt) {
		case 'd': want = optarg; break;
		case 'c': conf = optarg; break;
		case 'i': inputs = optarg; break;
		case 'o': dir = optarg; break;
		case 'D': decoy = 1; break;
		default: goto usage;
		}
	setvbuf(stdout, NULL, _IOLBF, 0);
	load_nnapi();
	d = find_device(want, 1);
	if (!strcmp(argv[1], "list"))
		return 0;
	if (!d) {
		printf("FAIL no device %s\n", want);
		return 2;
	}
	if (!strcmp(argv[1], "grid")) {
		grid(d);
		return 0;
	}
	if (strcmp(argv[1], "run"))
		goto usage;

	for (i = 0; i < NCONFIGS && !f; i++) {
		if (strcmp(conf, "auto") && strcmp(conf, configs[i].name))
			continue;
		net_make(&n, &configs[i], 0xc0ffee);
		if (supported(n.model, d) == 1)
			f = &configs[i];
		else
			net_free(&n);
	}
	if (!f) {
		printf("FAIL %s supports none of the networks asked for\n", want);
		return 3;
	}
	printf("config %s shift %u\n", f->name, n.c.shift);
	if (decoy) {
		net_make(&dn, f, 0xdec0);
		dc = compile(&dn, d, "decoy");
		bad |= run(&dn, dc, 9, NULL);
	}
	c = compile(&n, d, f->name);
	for (p = inputs; *p; p += strcspn(p, ","), p += *p == ',')
		bad |= run(&n, c, atoi(p), dir);
	nnCompilation_free(c);
	net_free(&n);
	if (dc) {
		nnCompilation_free(dc);
		net_free(&dn);
	}
	return bad ? 4 : 0;
usage:
	fprintf(stderr, "usage: %s list | grid [-d DEV] | run [-d DEV] [-c CONFIG|auto] [-i 1,2,1] [-D] [-o DIR]\n",
		argv[0]);
	return 64;
}
