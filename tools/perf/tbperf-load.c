// SPDX-License-Identifier: GPL-2.0-only
/*
 * Loads and timers for tbperf.py. Static, no libraries, prints "key value".
 *
 *   aarch64-linux-gnu-gcc -O3 -mcpu=cortex-a76 -static -pthread tbperf-load.c -o tbperf-load
 *
 * It touches ordinary memory and one test file only.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <linux/perf_event.h>
#include <pthread.h>
#include <sched.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/random.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <time.h>
#include <unistd.h>

#define WARMUP_NS 150000000ull	/* lets the governor reach its clock */
#define MAX_T 64

static uint64_t now(void)
{
	struct timespec t;

	clock_gettime(CLOCK_MONOTONIC, &t);
	return t.tv_sec * 1000000000ull + t.tv_nsec;
}

static void die(const char *what)
{
	fprintf(stderr, "%s: %s\n", what, strerror(errno));
	exit(1);
}

static void *map(size_t len)
{
	size_t huge = 2 << 20;
	uint8_t *p = mmap(NULL, len + huge, PROT_READ | PROT_WRITE,
			  MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);

	if (p == MAP_FAILED)
		die("mmap");
	p = (uint8_t *)(((uintptr_t)p + huge - 1) & ~(huge - 1));
	madvise(p, len, MADV_HUGEPAGE);
	memset(p, 0x5a, len);
	return p;
}

/* ---- cycle counter ------------------------------------------------------ */

static int cycles_open(void)
{
	struct perf_event_attr a = {
		.type = PERF_TYPE_HARDWARE, .size = sizeof(a),
		.config = PERF_COUNT_HW_CPU_CYCLES, .exclude_hv = 1,
		.read_format = PERF_FORMAT_TOTAL_TIME_ENABLED | PERF_FORMAT_TOTAL_TIME_RUNNING,
	};
	int fd = syscall(SYS_perf_event_open, &a, 0, -1, -1, 0);

	if (fd < 0) {	/* without root: user space only */
		a.exclude_kernel = 1;
		fd = syscall(SYS_perf_event_open, &a, 0, -1, -1, 0);
	}
	return fd;
}

static int cycles_read(int fd, uint64_t v[3])
{
	return fd >= 0 && read(fd, v, 24) == 24 ? 0 : -1;
}

/* ---- CPU kernels: each returns the units of work it did ------------------ */

struct work {
	uint8_t *a, *b;
	size_t len;
	uint64_t s;
};

static double k_int(struct work *w)
{
	uint32_t *tab = (uint32_t *)w->a;
	uint64_t s = w->s | 1;

	for (int i = 0; i < 20000; i++) {
		s ^= s << 13; s ^= s >> 7; s ^= s << 17;
		uint32_t *e = &tab[s & 4095];

		if (s & 0x10000)
			*e = (*e ^ (uint32_t)s) * 0x9e3779b1u;
		else
			s += *e >> 3;
	}
	w->s = s;
	return 20000;
}

#define N 64
static double k_fp(struct work *w)
{
	float *a = (float *)w->a, *b = (float *)w->b, *c = b + N * N;

	for (int i = 0; i < N; i++)
		for (int k = 0; k < N; k++) {
			float x = a[i * N + k] * 1e-3f;

			for (int j = 0; j < N; j++)
				c[i * N + j] = c[i * N + j] * 0.5f + x * b[k * N + j];
		}
	__asm__ volatile("" ::: "memory");
	return 3.0 * N * N * N;
}

/* A chain of dependent additions: one per cycle on Cortex-A55, A77 and x86 */
static double k_chain(struct work *w)
{
	uint64_t s = w->s;

	for (int i = 0; i < 1000; i++)
#ifdef __aarch64__
		__asm__ volatile(".rept 100\n add %0, %0, #1\n .endr" : "+r"(s));
#else
		__asm__ volatile(".rept 100\n lea 1(%0,%0,1), %0\n .endr" : "+r"(s));
#endif
	w->s = s;
	return 100000;
}

typedef uint64_t v2 __attribute__((vector_size(16)));

static double k_read(struct work *w)
{
	v2 *p = (v2 *)w->a, *e = (v2 *)(w->a + w->len), x = {0}, y = {0};

	for (; p < e; p += 4) {
		x ^= p[0] ^ p[1];
		y ^= p[2] ^ p[3];
	}
	x ^= y;
	w->s += x[0] ^ x[1];
	return w->len;
}

static double k_write(struct work *w)
{
	memset(w->a, (int)(w->s++ | 1), w->len);
	__asm__ volatile("" ::: "memory");
	return w->len;
}

static double k_copy(struct work *w)
{
	memcpy(w->b, w->a, w->len);
	__asm__ volatile("" ::: "memory");
	return w->len;
}

static const struct kernel {
	const char *name;
	double (*fn)(struct work *);
	size_t len;
} kernels[] = {
	{ "int", k_int, 65536 }, { "fp", k_fp, 65536 }, { "chain", k_chain, 4096 },
	{ "read", k_read, 32 << 20 }, { "write", k_write, 32 << 20 }, { "copy", k_copy, 32 << 20 },
	{ 0 }
};

static struct {
	const struct kernel *k;
	uint64_t ns;
	pthread_barrier_t ready;
} job;

struct thr {
	pthread_t t;
	int cpu;
	double rate, mhz;	/* units per second; cycles per on-CPU microsecond */
};

static void *thread(void *arg)
{
	struct thr *t = arg;
	struct work w = { .len = job.k->len, .s = 88172645463325252ull + t->cpu };
	uint64_t c0[3], c1[3], t0, end, n;
	cpu_set_t set;
	double units = 0;
	int fd, ok;

	CPU_ZERO(&set);
	CPU_SET(t->cpu, &set);
	if (sched_setaffinity(0, sizeof(set), &set))
		die("sched_setaffinity");
	w.a = map(w.len);
	w.b = map(w.len);
	if (job.k->fn == k_fp)
		for (int i = 0; i < 2 * N * N; i++)
			((float *)w.a)[i] = ((float *)w.b)[i] = 1.0f + i % 7;
	fd = cycles_open();
	pthread_barrier_wait(&job.ready);
	for (end = now() + WARMUP_NS; now() < end;)
		job.k->fn(&w);
	ok = !cycles_read(fd, c0);
	t0 = now();
	end = t0 + job.ns;
	do {
		units += job.k->fn(&w);
		n = now();
	} while (n < end);
	ok = ok && !cycles_read(fd, c1) && c1[2] > c0[2];
	t->rate = units * 1e9 / (n - t0);
	t->mhz = ok ? (c1[0] - c0[0]) * 1e3 / (c1[2] - c0[2]) : 0;
	/* keep the load up until every thread has finished measuring */
	for (end = n + 20000000; now() < end;)
		job.k->fn(&w);
	return NULL;
}

static int cpulist(const char *s, int *out)
{
	int n = 0;

	while (*s) {
		char *e;
		int a = strtol(s, &e, 10), b = a;

		if (e == s)
			break;
		if (*e == '-')
			b = strtol(e + 1, &e, 10);
		for (; a <= b && n < MAX_T; a++)
			out[n++] = a;
		s = *e == ',' ? e + 1 : e;
	}
	return n;
}

static int run_kernel(const char *name, const char *cpus, int ms)
{
	struct thr t[MAX_T] = { 0 };
	int c[MAX_T], n = cpulist(cpus, c);
	double rate = 0, mhz = 0;

	for (job.k = kernels; job.k->name && strcmp(job.k->name, name); job.k++)
		;
	if (!job.k->name || !n)
		return 2;
	job.ns = ms * 1000000ull;
	pthread_barrier_init(&job.ready, NULL, n);
	for (int i = 0; i < n; i++) {
		t[i].cpu = c[i];
		if (pthread_create(&t[i].t, NULL, thread, &t[i]))
			die("pthread_create");
	}
	for (int i = 0; i < n; i++) {
		pthread_join(t[i].t, NULL);
		rate += t[i].rate;
		mhz += t[i].mhz / n;
	}
	printf("rate %.3f\nmhz %.1f\n", rate / 1e6, mhz);
	return 0;
}

/* ---- memory latency ------------------------------------------------------ */

static int latency(int cpu, size_t kib, int ms)
{
	size_t n = kib * 1024 / 64;
	uint64_t *p = map(kib * 1024), s = 88172645463325252ull, t0, t1, steps = 0;
	uint32_t *o = map(n * 4);
	cpu_set_t set;
	uint64_t i = 0;

	CPU_ZERO(&set);
	CPU_SET(cpu, &set);
	if (sched_setaffinity(0, sizeof(set), &set))
		die("sched_setaffinity");
	for (size_t j = 0; j < n; j++)
		o[j] = j;
	for (size_t j = n - 1; j > 0; j--) {	/* Sattolo: one cycle */
		s ^= s << 13; s ^= s >> 7; s ^= s << 17;
		size_t k = s % j;
		uint32_t x = o[j];

		o[j] = o[k];
		o[k] = x;
	}
	for (size_t j = 0; j < n; j++)
		p[j * 8] = (uint64_t)o[j] * 8;
	for (t0 = now(); now() - t0 < WARMUP_NS;)
		for (int j = 0; j < 1000; j++)
			i = p[i];
	t0 = now();
	do {
		for (int j = 0; j < 1000; j++)
			i = p[i];
		steps += 1000;
		t1 = now();
	} while (t1 - t0 < ms * 1000000ull);
	__asm__ volatile("" :: "r"(i));
	printf("ns %.2f\n", (double)(t1 - t0) / steps);
	return 0;
}

/* ---- storage ------------------------------------------------------------- */

static struct {
	const char *path;
	size_t bs;
	uint64_t blocks, end;
	int seq;
} io;

struct iothr {
	pthread_t t;
	uint64_t seed, n, *lat;
};

#define MAX_LAT 200000

static void *iothread(void *arg)
{
	struct iothr *t = arg;
	int fd = open(io.path, O_RDONLY | O_DIRECT);
	uint64_t s = t->seed, a, b;
	void *buf;

	if (fd < 0)
		die("open O_DIRECT");
	if (posix_memalign(&buf, 4096, io.bs))
		die("posix_memalign");
	while ((a = now()) < io.end && t->n < MAX_LAT) {
		s ^= s << 13; s ^= s >> 7; s ^= s << 17;
		uint64_t blk = io.seq ? t->n % io.blocks : s % io.blocks;

		if (pread(fd, buf, io.bs, blk * io.bs) != (ssize_t)io.bs)
			die("pread");
		b = now();
		t->lat[t->n++] = b - a;
	}
	close(fd);
	return NULL;
}

static int cmp(const void *a, const void *b)
{
	uint64_t x = *(const uint64_t *)a, y = *(const uint64_t *)b;

	return (x > y) - (x < y);
}

static int storage(const char *path, int seq, size_t kib, int depth, int ms)
{
	struct iothr t[MAX_T] = { 0 };
	uint64_t *all, n = 0, t0, seed;
	struct stat st;
	double el;

	if (stat(path, &st))
		die(path);
	io.path = path;
	io.seq = seq;
	io.bs = kib * 1024;
	io.blocks = st.st_size / io.bs;
	if (!io.blocks || depth < 1 || depth > MAX_T)
		return 2;
	if (getrandom(&seed, 8, 0) != 8)	/* new places, so no cache in the card helps */
		die("getrandom");
	t0 = now();
	io.end = t0 + ms * 1000000ull;
	for (int i = 0; i < depth; i++) {
		t[i].seed = (seed + i * 0x9e3779b97f4a7c15ull) | 1;
		t[i].lat = malloc(MAX_LAT * 8);
		if (!t[i].lat || pthread_create(&t[i].t, NULL, iothread, &t[i]))
			die("thread");
	}
	for (int i = 0; i < depth; i++) {
		pthread_join(t[i].t, NULL);
		n += t[i].n;
	}
	el = (now() - t0) / 1e9;
	all = malloc(n * 8);
	n = 0;
	for (int i = 0; i < depth; i++) {
		memcpy(all + n, t[i].lat, t[i].n * 8);
		n += t[i].n;
	}
	qsort(all, n, 8, cmp);
	printf("iops %.1f\nmbs %.2f\np50us %.1f\np99us %.1f\n", n / el, n * io.bs / el / 1e6,
	       all[n / 2] / 1e3, all[n * 99 / 100] / 1e3);
	return 0;
}

static int mkfile(const char *path, int mib)
{
	int fd = open(path, O_WRONLY | O_CREAT | O_TRUNC, 0600);
	uint64_t *buf = map(1 << 20), s = 88172645463325252ull;

	if (fd < 0)
		die(path);
	for (int i = 0; i < mib; i++) {	/* incompressible: btrfs stores it as is */
		for (int j = 0; j < (1 << 17); j++) {
			s ^= s << 13; s ^= s >> 7; s ^= s << 17;
			buf[j] = s;
		}
		if (write(fd, buf, 1 << 20) != 1 << 20)
			die("write");
	}
	if (fsync(fd) || close(fd))
		die("fsync");
	return 0;
}

int main(int c, char **v)
{
	int r = 2;

	if (c == 5 && !strcmp(v[1], "run"))
		r = run_kernel(v[2], v[3], atoi(v[4]));
	else if (c == 5 && !strcmp(v[1], "lat"))
		r = latency(atoi(v[2]), atoi(v[3]), atoi(v[4]));
	else if (c == 7 && !strcmp(v[1], "io"))
		r = storage(v[2], !strcmp(v[3], "seq"), atoi(v[4]), atoi(v[5]), atoi(v[6]));
	else if (c == 4 && !strcmp(v[1], "mkfile"))
		r = mkfile(v[2], atoi(v[3]));
	if (r == 2)
		fprintf(stderr, "usage: tbperf-load run int|fp|chain|read|write|copy CPUS MS\n"
			"       tbperf-load lat CPU KIB MS\n"
			"       tbperf-load io FILE seq|rand KIB DEPTH MS\n"
			"       tbperf-load mkfile FILE MIB\n");
	return r;
}
