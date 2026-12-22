// SPDX-License-Identifier: GPL-2.0-only
/*
 * Stands for the vendor's NN service: "compiles" a convolution for the toy NPU and
 * runs it through /dev/msm_npu.
 *   toy_hal          serve $TOY_DIR/req and $TOY_DIR/resp
 *   toy_hal errors   make bad calls and print what comes back
 * TOY_RAW=1: call the kernel without libc's ioctl().
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <linux/dma-heap.h>
#include <stdio.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>

#include "../msm_npu_abi.h"
#include "toy.h"
#include "wire.h"

extern int npu_fake_open(void) __attribute__((weak));
extern long npu_fake_ioctl(int fd, unsigned long cmd, void *arg) __attribute__((weak));

struct mem { int fd; uint64_t iova; uint32_t size; uint8_t *map; };
static struct { struct mem net, in, out, scratch; uint32_t hdl; } nets[8];
static int npu, raw, trap;

static int npu_ioctl(unsigned long cmd, void *arg)
{
	long r;

	if (!raw)
		return ioctl(npu, cmd, arg);
	/* no filter: reach the fake device in a way that the recorder does not see */
	if (npu_fake_ioctl && !trap) {
		r = npu_fake_ioctl(npu, cmd, arg);
		goto out;
	}
#if defined(__aarch64__)
	{
		register long x0 asm("x0") = npu, x1 asm("x1") = cmd, x2 asm("x2") = (long)arg;
		register long x8 asm("x8") = 29;

		asm volatile("svc #0" : "+r"(x0) : "r"(x1), "r"(x2), "r"(x8) : "memory");
		r = x0;
	}
#else
	asm volatile("syscall" : "=a"(r) : "0"(16L), "D"((long)npu), "S"(cmd), "d"(arg)
		     : "rcx", "r11", "memory");
#endif
out:
	if (r < 0) {
		errno = -r;
		return -1;
	}
	return r;
}

static void die(const char *what)
{
	perror(what);
	_exit(1);
}

static struct mem alloc(uint32_t size)
{
	struct mem m = { .size = (size + 4095) & ~4095u };
	struct dma_heap_allocation_data a = { .len = m.size, .fd_flags = O_RDWR | O_CLOEXEC };
	struct npu_map_buf q;

	if (npu_fake_open) {
		m.fd = memfd_create("dmabuf", MFD_CLOEXEC);
		if (ftruncate(m.fd, m.size))
			die("memfd");
	} else {
		int h = open("/dev/dma_heap/system", O_RDWR | O_CLOEXEC);

		if (h < 0 || ioctl(h, DMA_HEAP_IOCTL_ALLOC, &a))
			die("dma heap");
		close(h);
		m.fd = a.fd;
	}
	m.map = mmap(NULL, m.size, PROT_READ | PROT_WRITE, MAP_SHARED, m.fd, 0);
	if (m.map == MAP_FAILED)
		die("mmap");
	q = (struct npu_map_buf){ .fd = m.fd, .size = m.size };
	if (npu_ioctl(NPU_IOC_MAP_BUF, &q))
		die("MAP_BUF");
	m.iova = q.iova;
	return m;
}

static int compile(const struct req *r, int in)
{
	struct npu_load_patch p[2] = { { .chunk_id = 1, .loc_offset = 0x10 }, { .chunk_id = 1, .loc_offset = 0x20 } };
	struct npu_load_v2 l = { .patches = (uintptr_t)p, .num_patches = 2, .num_layers = 1,
				 .first_block_size = TOY_BLOCK, .perf_mode = 1 };
	uint32_t bias = TOY_BLOCK + ((r->fil + 63) & ~63u);
	struct toy_net *t;
	int i;

	for (i = 0; i < 8 && nets[i].net.map; i++)
		;
	nets[i].net = alloc(bias + r->c.co * 4);
	nets[i].scratch = alloc(8192);
	nets[i].in = alloc(r->in);
	nets[i].out = alloc(r->out);
	t = (void *)nets[i].net.map;
	*t = (struct toy_net){ TOY_MAGIC, r->c, nets[i].net.iova + TOY_BLOCK, nets[i].net.iova + bias,
			       nets[i].scratch.iova };
	xfer(in, nets[i].net.map + TOY_BLOCK, r->fil, 0);
	xfer(in, nets[i].net.map + bias, r->c.co * 4, 0);
	l.iova = nets[i].net.iova;
	l.fd = nets[i].net.fd;
	l.size = nets[i].net.size;
	if (npu_ioctl(NPU_IOC_LOAD_V2, &l))
		die("LOAD_V2");
	nets[i].hdl = l.network;
	return i;
}

static void run(const struct req *r, int in, int out)
{
	uint8_t stats[256];
	struct npu_exec_patch p[2] = { { nets[r->net].in.iova, TOY_IN }, { nets[r->net].out.iova, TOY_OUT } };
	struct npu_exec_v2 x = { .stats = (uintptr_t)stats, .stats_size = sizeof(stats), .patches = (uintptr_t)p,
				 .num_patches = 2, .network = nets[r->net].hdl };

	xfer(in, nets[r->net].in.map, r->in, 0);
	if (npu_ioctl(NPU_IOC_EXEC_V2, &x))
		die("EXECUTE_V2");
	xfer(out, nets[r->net].out.map, r->out, 1);
}

static void errors(void)
{
	struct npu_unmap_buf u = { .fd = 3, .iova = 0x1234000 };
	struct npu_map_buf m = { .fd = -1, .size = 4096 };
	struct npu_load_v2 l = { .iova = 0x1000 };
	struct npu_exec_v2 x = { .network = 77, .num_patches = 1 };
	struct npu_exec_patch p = { 0x1000, 1 };
	const struct { const char *name; unsigned long cmd; void *arg; } c[] = {
		{ "map, bad fd", NPU_IOC_MAP_BUF, &m }, { "map, bad pointer", NPU_IOC_MAP_BUF, (void *)16 },
		{ "unmap, unknown", NPU_IOC_UNMAP_BUF, &u }, { "load, no patches", NPU_IOC_LOAD_V2, &l },
		{ "load, bad pointer", NPU_IOC_LOAD_V2, (void *)16 },
		{ "run, unknown network", NPU_IOC_EXEC_V2, &x },
		{ "unknown ioctl", _IO('n', 4), &x },
	};
	unsigned int i;
	int r;

	x.patches = (uintptr_t)&p;
	for (i = 0; i < sizeof(c) / sizeof(*c); i++) {
		errno = 0;
		r = npu_ioctl(c[i].cmd, c[i].arg);
		printf("%s: %d %d\n", c[i].name, r, errno);
	}
	errno = 0;
	printf("wrong fd: %d", ioctl(-1, NPU_IOC_LOAD_V2, &l));
	printf(" %d\n", errno);
	/* the next free number: the recorder must not take it */
	printf("next fd: %d\n", dup(0));
	printf("close: %d\n", close(npu));
}

int main(int argc, char **argv)
{
	const char *dir = getenv("TOY_DIR");
	struct req r;
	int in, out, i;

	raw = getenv("TOY_RAW") != NULL;
	trap = getenv("NPUCAP_TRAP") && *getenv("NPUCAP_TRAP") == '1';
	npu = npu_fake_open ? npu_fake_open() : open("/dev/msm_npu", O_RDONLY | O_CLOEXEC);
	if (npu < 0)
		die("/dev/msm_npu");
	if (argc > 1 && !strcmp(argv[1], "errors")) {
		errors();
		return 0;
	}
	if (!dir || chdir(dir))
		die("TOY_DIR");
	in = open("req", O_RDWR);
	out = open("resp", O_RDWR);
	if (in < 0 || out < 0)
		die("fifo");
	for (;;) {
		xfer(in, &r, sizeof(r), 0);
		if (r.net < 0) {
			i = compile(&r, in);
			xfer(out, &i, sizeof(i), 1);
		} else {
			run(&r, in, out);
		}
	}
}
