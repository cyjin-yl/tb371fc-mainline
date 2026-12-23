// SPDX-License-Identifier: GPL-2.0-only
/*
 * htagen: let the stock libhta_hexagon_runtime.so compile a network that we wrote, on any
 * arm64 Linux, and save what it would have sent to the NPU driver.
 *
 *   htagen [-d LEVEL] NET DATA OUTDIR
 *   htagen -l                             list the operation names of the library
 *
 * This is a bionic program: start it through run.sh, which gives it linker64, the C library
 * and nothing else. It defines open() and ioctl(), and the linker prefers those of the program
 * to those of libc. So the library talks to the functions here when it opens /dev/ion and
 * /dev/msm_npu. No device is touched. Buffers are memfds, NPU addresses are given out from the
 * top as the stock driver's allocator does.
 *
 * NET is text, one record per line, numbers in C notation; DATA holds the constants:
 *   const ID B H W D OFFSET LENGTH
 *   node ID OPERATION PADDING NIN (ID INDEX)... NOUT (B H W D ELEMENTSIZE)...
 *   in B H W D                  input tensor of a run, one line each
 *   out B H W D                 output tensor of a run
 *   iova ADDRESS                NPU address of the next buffer, one line per buffer
 *   run pattern N               byte i of each input is (i >> 8 * N) & 255
 *   run data OFFSET...          inputs from DATA
 *
 * OUTDIR gets trace-1.txt and blob-1-N.bin in the format of npucap, so npucap-check and
 * npu-replay read them, and out-N.bin, what the library returned for run N. In "run", our
 * NPU writes (i >> 8 * run) & 255 to byte i of the output buffer. Three runs with the
 * patterns 0, 1, 2 give the position of every byte in both tensor layouts.
 */
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <linux/dma-buf.h>
#include <pthread.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <unistd.h>

#include "msm_npu_abi.h"

/*
 * Built with the headers of glibc and linked to bionic's libc. What is used here is the same
 * in both on arm64, except errno and the start code.
 */
int *__errno(void);
#undef errno
#define errno (*__errno())
int main(int argc, char **argv);
void __libc_init(void *args, void (*unused)(void), int (*main)(int, char **), const void *arrays);
asm(".globl _start\n_start: mov x0, sp\n b start_c\n");
__attribute__((used, visibility("hidden"))) void start_c(void *args)
{
	static const void *const arrays[8];

	__libc_init(args, NULL, main, arrays);
}

#define API __attribute__((visibility("default")))
#define N(a) (sizeof(a) / sizeof((a)[0]))
#define LIB "libhta_hexagon_runtime.so"

/* ---- the kernel side ---- */

/* public ION interface since Linux 4.12, include/uapi/linux/ion.h */
struct ion_alloc { __u64 len; __u32 heap_mask, flags, fd, unused; };
#define ION_IOC_ALLOC	_IOWR('I', 0, struct ion_alloc)

static struct buf { int used, id, blob; uint64_t iova, size, span; uint8_t *map, *last; } bufs[256];
static pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;
static int ion_fd = -1, npu_fd = -1, nbuf, nblob, runs;
static unsigned int seq, net;
static uint64_t fixed[256];
static int nfixed;
static const char *outdir;
static FILE *tr;

static void die(const char *what)
{
	fprintf(stderr, "htagen: %s: %s\n", what, strerror(errno));
	_exit(2);
}

static void put_file(const char *name, const void *p, size_t n)
{
	char path[600];
	FILE *f;

	snprintf(path, sizeof(path), "%s/%s", outdir, name);
	f = fopen(path, "wb");
	if (!f || fwrite(p, 1, n, f) != n || fclose(f))
		die(path);
}

static void snap(int post)
{
	char name[40];
	struct buf *b;

	for (b = bufs; b < bufs + N(bufs); b++) {
		if (!b->used)
			continue;
		if (!b->last || memcmp(b->last, b->map, b->size)) {
			if (!b->last && !(b->last = malloc(b->size)))
				die("memory");
			memcpy(b->last, b->map, b->size);
			b->blob = ++nblob;
			snprintf(name, sizeof(name), "blob-1-%d.bin", b->blob);
			put_file(name, b->map, b->size);
		}
		fprintf(tr, "snap seq=%x post=%x buf=%x blob=%x\n", seq, post, b->id, b->blob);
	}
}

/*
 * What the stock driver does after a boot: below the lowest buffer, the size rounded up to a
 * power of two and aligned to that. Later it also uses freed addresses again, in an order that
 * depends on everything before; "iova" lines in NET repeat such a case.
 */
static uint64_t iova_get(uint64_t size, uint64_t *span)
{
	uint64_t low = 1ull << 32;
	struct buf *b;

	*span = 4096;
	while (*span < size)
		*span *= 2;
	if (nbuf < nfixed)
		return fixed[nbuf];
	for (b = bufs; b < bufs + N(bufs); b++)
		if (b->used && b->iova < low)
			low = b->iova;
	return low < 2 * *span ? 0 : (low - *span) & ~(*span - 1);
}

static int map_buf(struct npu_map_buf *m)
{
	struct buf *b = bufs;
	struct stat st;

	while (b < bufs + N(bufs) && b->used)
		b++;
	if (b == bufs + N(bufs) || fstat(m->fd, &st))
		return -EINVAL;
	memset(b, 0, sizeof(*b));
	b->size = st.st_size;
	b->map = mmap(NULL, b->size, PROT_READ | PROT_WRITE, MAP_SHARED, m->fd, 0);
	if (b->map == MAP_FAILED)
		return -ENOMEM;
	m->iova = b->iova = iova_get(b->size, &b->span);
	b->used = 1;
	b->id = ++nbuf;
	fprintf(tr, "mapbuf seq=%x e=0 req=%x size=%llx iova=%llx buf=%x armed=1\n", ++seq, m->size,
		(unsigned long long)b->size, (unsigned long long)b->iova, b->id);
	return 0;
}

static struct buf *find(uint64_t iova)
{
	struct buf *b;

	for (b = bufs; b < bufs + N(bufs); b++)
		if (b->used && b->iova == iova)
			return b;
	return NULL;
}

static int unmap_buf(struct npu_unmap_buf *u)
{
	struct buf *b = find(u->iova);

	if (!b)
		return -EINVAL;
	fprintf(tr, "unmapbuf seq=%x e=0 iova=%llx buf=%x\n", ++seq, (unsigned long long)b->iova, b->id);
	munmap(b->map, b->size);
	free(b->last);
	b->last = NULL;
	b->used = 0;
	return 0;
}

static int load(struct npu_load_v2 *l)
{
	struct npu_load_patch *p = (void *)(uintptr_t)l->patches;
	unsigned int i;

	seq++;
	snap(0);
	l->network = net = 0x10001;
	fprintf(tr, "load seq=%x e=0 iova=%llx size=%x first=%x flags=%x prio=%x perf=%x layers=%x patches=%x rsv=%x net=%x armed=1\n",
		seq, (unsigned long long)l->iova, l->size, l->first_block_size, l->flags, l->priority,
		l->perf_mode, l->num_layers, l->num_patches, l->reserved, net);
	for (i = 0; i < l->num_patches; i++)
		fprintf(tr, "lpatch seq=%x i=%x value=%x chunk=%x isize=%x vbits=%x shift=%x loc=%x\n", seq, i,
			p[i].value, p[i].chunk_id, p[i].instr_bytes, p[i].var_bits, p[i].shift_bits, p[i].loc_offset);
	snap(1);
	return 0;
}

static int exec(struct npu_exec_v2 *x)
{
	struct npu_exec_patch *p = (void *)(uintptr_t)x->patches;
	unsigned int i;
	struct buf *b;
	uint64_t k;

	seq++;
	snap(0);
	fprintf(tr, "exec seq=%x e=0 net=%x flags=%x async=%x stats=%x statsblob=0 patches=%x rsv=%x armed=1\n", seq,
		x->network, x->flags, x->async, x->stats_size, x->num_patches, x->reserved);
	for (i = 0; i < x->num_patches; i++)
		fprintf(tr, "epatch seq=%x i=%x iova=%llx id=%x\n", seq, i, (unsigned long long)p[i].iova, p[i].id);
	/* the library lists the inputs first and the output last */
	b = x->num_patches ? find(p[x->num_patches - 1].iova) : NULL;
	for (k = 0; b && k < b->size; k++)
		b->map[k] = k >> 8 * (runs % 3);
	snap(1);
	return 0;
}

static int npu_ioctl(unsigned int cmd, void *arg)
{
	struct npu_prop *p = arg;

	switch (cmd) {
	case NPU_IOC_GET_INFO:
		*(struct npu_get_info *)arg = (struct npu_get_info){ 0, 0 };
		return 0;
	case NPU_IOC_MAP_BUF:
		return map_buf(arg);
	case NPU_IOC_UNMAP_BUF:
		return unmap_buf(arg);
	case NPU_IOC_LOAD_V2:
		return load(arg);
	case NPU_IOC_EXEC_V2:
		return exec(arg);
	case NPU_IOC_UNLOAD:
		fprintf(tr, "unload seq=%x e=0 net=%x\n", ++seq, *(__u32 *)arg);
		return 0;
	case NPU_IOC_SET_PROP:
		fprintf(tr, "setprop seq=%x e=0 id=%x num=%x p0=%x\n", ++seq, p->id, p->num, p->param[0]);
		return 0;
	case NPU_IOC_GET_PROP:
		/* what the driver and firmware of the tablet answered */
		memset(p->param, 0, sizeof(p->param));
		if (p->id == 0x104)
			p->param[0] = 0x20000000;
		else if (p->id == 0x106)
			p->param[0] = 0xb;
		else if (p->id == 0x1005)
			p->param[0] = 0x2007, p->param[1] = 0x80000005;
		else
			fprintf(stderr, "htagen: property %#x is not known\n", p->id);
		fprintf(tr, "getprop seq=%x e=0 id=%x num=%x net=%x p0=%x p1=%x\n", ++seq, p->id, p->num,
			p->network, p->param[0], p->param[1]);
		return 0;
	}
	fprintf(stderr, "htagen: NPU ioctl %#x is not known\n", cmd);
	return -ENOTTY;
}

static int ion_ioctl(unsigned int cmd, void *arg)
{
	struct ion_alloc *a = arg;
	int fd;

	if (cmd != ION_IOC_ALLOC) {
		fprintf(stderr, "htagen: ION ioctl %#x is not known\n", cmd);
		return -ENOTTY;
	}
	fd = syscall(__NR_memfd_create, "ion", 1);
	if (fd < 0 || ftruncate(fd, (a->len + 4095) & ~4095ull))
		return -ENOMEM;
	a->fd = fd;
	return 0;
}

API int ioctl(int fd, int cmd, ...)
{
	va_list ap;
	void *arg;
	int r;

	va_start(ap, cmd);
	arg = va_arg(ap, void *);
	va_end(ap);
	if (fd < 0 || (fd != npu_fd && fd != ion_fd)) {
		if ((unsigned int)cmd == DMA_BUF_IOCTL_SYNC)
			return 0;
		return syscall(__NR_ioctl, fd, (long)cmd, arg);
	}
	pthread_mutex_lock(&lock);
	r = fd == npu_fd ? npu_ioctl(cmd, arg) : ion_ioctl(cmd, arg);
	pthread_mutex_unlock(&lock);
	if (r < 0) {
		errno = -r;
		return -1;
	}
	return r;
}

API int open(const char *path, int flags, ...)
{
	va_list ap;
	int mode, fd;

	va_start(ap, flags);
	mode = flags & O_CREAT ? va_arg(ap, int) : 0;
	va_end(ap);
	if (!strcmp(path, NPU_DEV) || !strcmp(path, "/dev/ion")) {
		fd = syscall(__NR_memfd_create, path, 1);
		return *(strcmp(path, NPU_DEV) ? &ion_fd : &npu_fd) = fd;
	}
	return syscall(__NR_openat, AT_FDCWD, path, flags, mode);
}

API int __open_2(const char *path, int flags)
{
	return open(path, flags);
}

API int close(int fd)
{
	if (fd >= 0 && fd == npu_fd)
		npu_fd = -1;
	if (fd >= 0 && fd == ion_fd)
		ion_fd = -1;
	return syscall(__NR_close, fd);
}

/* ---- the program ---- */

/* names and order as in AOSP's hexagon_nn_controller.h */
struct ref { uint32_t id, idx; };
struct output { uint32_t rank, size[8], elementsize; int32_t zero; float step; };
struct tensor { uint32_t b, h, w, d; void *data; int32_t len; uint32_t valid, unused; };

static void *lib;

static void *sym(const char *name)
{
	char s[80];
	void *p;

	snprintf(s, sizeof(s), "hexagon_hta_nn_%s", name);
	p = dlsym(lib, *name == 'h' ? name : s);
	if (!p) {
		fprintf(stderr, "htagen: no %s in the library\n", name);
		_exit(2);
	}
	return p;
}

static void *zalloc(size_t n)
{
	void *p = calloc(1, n);

	if (!p)
		die("memory");
	return p;
}

/* our own malloc block, so the library sees the same alignment for every constant */
static void *slice(const uint8_t *data, size_t size, size_t off, size_t n)
{
	uint8_t *p = zalloc(n + 16);

	if (off > size || n > size - off) {
		fprintf(stderr, "htagen: NET points behind the end of DATA\n");
		_exit(2);
	}
	memcpy(p, data + off, n);
	return p;
}

static uint32_t num(void)
{
	char *s = strtok(NULL, " \n");

	if (!s) {
		fprintf(stderr, "htagen: a number is missing in NET\n");
		_exit(2);
	}
	return strtoul(s, NULL, 0);
}

static void shape(struct tensor *t)
{
	t->b = num(), t->h = num(), t->w = num(), t->d = num();
	t->len = t->valid = t->b * t->h * t->w * t->d;
}

int main(int argc, char **argv)
{
	int (*init)(uint32_t *), (*debug)(uint32_t, int), (*prepare)(uint32_t);
	int (*constant)(uint32_t, uint32_t, uint32_t, uint32_t, uint32_t, uint32_t, const void *, uint32_t);
	int (*node)(uint32_t, uint32_t, uint32_t, uint32_t, const void *, uint32_t, const void *, uint32_t);
	int (*run)(uint32_t, const void *, uint32_t, void *, uint32_t);
	static struct tensor in[8], out[4];
	int level = 0, r = 0, bad = 0, prepared = 0, nin = 0, nout = 0;
	char line[4096], path[600];
	const char *const *names;
	uint32_t g = 0, i, k;
	uint8_t *data = NULL;
	size_t size = 0;
	FILE *f;

	setvbuf(stdout, NULL, _IOLBF, 0);
	if (argc > 2 && !strcmp(argv[1], "-d")) {
		level = atoi(argv[2]);
		argc -= 2;
		argv += 2;
	}
	lib = dlopen(LIB, RTLD_NOW);
	if (!lib) {
		fprintf(stderr, "htagen: %s\n", dlerror());
		return 2;
	}
	names = sym("hta_hexagon_nn_op_names");
	if (argc == 2 && !strcmp(argv[1], "-l")) {
		for (i = 0; i < 418; i++)
			printf("%u %s\n", i, names[i] ? names[i] : "-");
		return 0;
	}
	if (argc != 4) {
		fprintf(stderr, "usage: htagen [-d LEVEL] NET DATA OUTDIR | htagen -l\n");
		return 2;
	}
	outdir = argv[3];
	snprintf(path, sizeof(path), "%s/trace-1.txt", outdir);
	tr = fopen(path, "w");
	if (!tr)
		die(path);
	fprintf(tr, "htagen v=1\n");

	f = fopen(argv[2], "rb");
	if (!f)
		die(argv[2]);
	fseek(f, 0, SEEK_END);
	size = ftell(f);
	rewind(f);
	data = zalloc(size + 1);
	if (fread(data, 1, size, f) != size)
		die(argv[2]);
	fclose(f);

	init = sym("init"), debug = sym("set_debug_level"), prepare = sym("prepare");
	constant = sym("append_const_node"), node = sym("append_node"), run = sym("execute_new");
	r = init(&g);
	printf("init %d\n", r);
	if (r)
		return 1;
	if (level)
		debug(g, level);

	f = fopen(argv[1], "r");
	if (!f)
		die(argv[1]);
	while (fgets(line, sizeof(line), f)) {
		char *w = strtok(line, " \n");

		if (!w || *w == '#')
			continue;
		if (!strcmp(w, "const")) {
			uint32_t id = num(), s[4], off, n;

			for (i = 0; i < 4; i++)
				s[i] = num();
			off = num(), n = num();
			r = constant(g, id, s[0], s[1], s[2], s[3], slice(data, size, off, n), n);
			if (r)
				printf("const %u %d\n", id, r), bad = 1;
		} else if (!strcmp(w, "node")) {
			uint32_t id = num(), ni, no, op, pad;
			char *name = strtok(NULL, " \n");
			struct output *o;
			struct ref *ir;

			for (op = 0; name && op < 418; op++)
				if (names[op] && !strcmp(names[op], name))
					break;
			if (!name || op == 418) {
				fprintf(stderr, "htagen: operation %s is not known\n", name ? name : "?");
				return 2;
			}
			pad = num();
			ni = num();
			if (ni > 64)
				return 2;
			/* the library keeps these pointers, so never free them */
			ir = zalloc((ni + 1) * sizeof(*ir));
			for (i = 0; i < ni; i++)
				ir[i].id = num(), ir[i].idx = num();
			no = num();
			if (no > 64)
				return 2;
			o = zalloc((no + 1) * sizeof(*o));
			for (i = 0; i < no; i++) {
				o[i].rank = 4;
				for (k = 0; k < 4; k++)
					o[i].size[k] = num();
				o[i].elementsize = num();
			}
			r = node(g, id, op, pad, ir, ni, o, no);
			printf("node %u %s %d\n", id, name, r);
			bad |= !!r;
		} else if (!strcmp(w, "iova") && nfixed < (int)N(fixed)) {
			fixed[nfixed++] = num();
		} else if (!strcmp(w, "in") && nin < 8) {
			shape(&in[nin++]);
		} else if (!strcmp(w, "out") && nout < 4) {
			shape(&out[nout++]);
		} else if (!strcmp(w, "run")) {
			char *how = strtok(NULL, " \n"), name[40];

			if (bad)
				continue;
			if (!prepared) {
				r = prepare(g);
				printf("prepare %d\n", r);
				prepared = 1;
				bad = !!r;
				if (bad)
					continue;
			}
			i = how && !strcmp(how, "pattern") ? num() : 0;
			for (k = 0; (int)k < nin; k++) {
				if (how && !strcmp(how, "pattern")) {
					uint8_t *p = zalloc(in[k].len + 16);
					int32_t j;

					for (j = 0; j < in[k].len; j++)
						p[j] = (uint32_t)j >> 8 * i;
					in[k].data = p;
				} else {
					in[k].data = slice(data, size, num(), in[k].len);
				}
			}
			for (k = 0; (int)k < nout; k++) {
				out[k].valid = out[k].len;
				out[k].data = zalloc(out[k].len + 256);
			}
			r = run(g, in, nin, out, nout);
			printf("run %d %d\n", runs, r);
			for (k = 0; (int)k < nout; k++) {
				snprintf(name, sizeof(name), k ? "out-%d-%u.bin" : "out-%d.bin", runs, k);
				put_file(name, out[k].data, out[k].len);
			}
			runs++;
		} else {
			fprintf(stderr, "htagen: bad line in NET: %s\n", w);
			return 2;
		}
	}
	if (!prepared && !bad) {
		r = prepare(g);
		printf("prepare %d\n", r);
		bad = !!r;
	}
	/* no teardown and no exit(): once in some hundred times the library waits for ever there */
	fclose(tr);
	fflush(stdout);
	_exit(bad);
}
