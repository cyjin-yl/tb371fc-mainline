// SPDX-License-Identifier: GPL-2.0-only
/*
 * npucap: record what one process sends to /dev/msm_npu.
 *
 * An LD_PRELOAD library without any library of its own, so the same file loads
 * under bionic and under glibc. It looks at nothing but ioctls on /dev/msm_npu
 * and the dma-bufs that are passed to MAP_BUF. A failure of the recorder is
 * written to the trace and never changes what the caller sees.
 *
 *   NPUCAP_DIR   private output directory, must exist. Not set: do nothing.
 *   NPUCAP_TRAP  1: also catch ioctls that do not go through the PLT, with a
 *                seccomp filter that traps the NPU ioctl numbers only.
 *   NPUCAP_MAX_MB  limit for all buffer contents together (default 256).
 *
 * Buffer contents are written only while the file "arm" exists in NPUCAP_DIR,
 * and only of buffers that were mapped while it existed. Without it the trace
 * has the ioctl arguments only.
 *
 * Format: trace-<pid>.txt, one record per line, "kind key=value ...", numbers in
 * hex. Buffer contents are in blob-<pid>-<id>.bin. See README.md.
 */
#include <stdarg.h>
#include <stddef.h>
#include <stdint.h>

#include <asm/unistd.h>
#include <linux/audit.h>
#include <linux/dma-buf.h>
#include <linux/fcntl.h>
#include <linux/filter.h>
#include <linux/futex.h>
#include <linux/mman.h>
#include <linux/prctl.h>
#include <linux/seccomp.h>
#include <signal.h>
#include <ucontext.h>

#include "msm_npu_abi.h"

#define API __attribute__((visibility("default")))
#define MAX_BUFS	256
#define MAX_CPUMAPS	64
#define MAX_NETS	64
#define ENOTTY_		25

/* ---- system calls; the filter lets this one instruction through ---- */

#if defined(__aarch64__)
#define AUDIT_ARCH_SELF	AUDIT_ARCH_AARCH64
asm(".text\n.hidden npucap_sys\n.globl npucap_sys\n.type npucap_sys,%function\n"
    "npucap_sys: mov x8, x0\n mov x0, x1\n mov x1, x2\n mov x2, x3\n"
    " mov x3, x4\n mov x4, x5\n mov x5, x6\n svc #0\n"
    ".hidden npucap_sys_ret\n.globl npucap_sys_ret\nnpucap_sys_ret: ret\n");
#elif defined(__x86_64__)
#define AUDIT_ARCH_SELF	AUDIT_ARCH_X86_64
asm(".text\n.hidden npucap_sys\n.globl npucap_sys\n.type npucap_sys,@function\n"
    "npucap_sys: mov %rdi, %rax\n mov %rsi, %rdi\n mov %rdx, %rsi\n"
    " mov %rcx, %rdx\n mov %r8, %r10\n mov %r9, %r8\n mov 8(%rsp), %r9\n syscall\n"
    ".hidden npucap_sys_ret\n.globl npucap_sys_ret\nnpucap_sys_ret: ret\n");
#else
#error "only arm64 (the tablet) and x86-64 (tests)"
#endif

long npucap_sys(long nr, long a, long b, long c, long d, long e, long f);
extern const char npucap_sys_ret[];

#define S6(n, a, b, c, d, e, f) \
	npucap_sys(__NR_##n, (long)(a), (long)(b), (long)(c), (long)(d), (long)(e), (long)(f))
#define S4(n, a, b, c, d) S6(n, a, b, c, d, 0, 0)
#define S3(n, a, b, c) S6(n, a, b, c, 0, 0, 0)

/* test harness: a library in the same process that plays the device */
extern long npu_fake_ioctl(int fd, unsigned long cmd, void *arg) __attribute__((weak));
extern int npu_fake_is_dev(int fd) __attribute__((weak));
extern int *__errno(void) __attribute__((weak));		/* bionic */
extern int *__errno_location(void) __attribute__((weak));	/* glibc */

static long ret_errno(long r)
{
	if (r < 0 && r > -4096) {
		int *e = __errno ? __errno() : __errno_location ? __errno_location() : NULL;

		if (e)
			*e = -r;
		return -1;
	}
	return r;
}

/* the compiler may ask for these; not exported */
__attribute__((visibility("hidden"))) void *memset(void *d, int c, size_t n)
{
	for (volatile char *p = d; n--; p++)
		*p = c;
	return d;
}
__attribute__((visibility("hidden"))) void *memcpy(void *d, const void *s, size_t n)
{
	volatile char *p = d;

	for (const char *q = s; n--;)
		*p++ = *q++;
	return d;
}

static int streq(const char *a, const char *b)
{
	while (*a && *a == *b)
		a++, b++;
	return *a == *b;
}

/* ---- state ---- */

struct buf {
	uint32_t id;			/* 0: free */
	int npufd, fd, own;		/* own: our duplicate of the caller's fd */
	uint64_t size, iova;
	const uint8_t *map;
	int armed;
	uint32_t blob;			/* last content written, 0: none */
	uint64_t sum;
};

static struct buf bufs[MAX_BUFS];
static struct { uint64_t addr, len; uint32_t buf; int fd, prot; } cpumaps[MAX_CPUMAPS];
static struct { int used, npufd; uint32_t hdl; } nets[MAX_NETS];
static int on, dirfd = -1, logfd = -1, copy[2] = { -1, -1 }, pid;
static uint8_t npufds[1024];		/* fds that were seen as the NPU */
static uint32_t next_buf, next_blob, seq;
static uint64_t bytes_left = 256ull << 20;
static uint64_t dev_rdev;
static int lock_word;

static void lock(void)
{
	int old = 0;

	if (__atomic_compare_exchange_n(&lock_word, &old, 1, 0, __ATOMIC_ACQUIRE, __ATOMIC_RELAXED))
		return;
	while (__atomic_exchange_n(&lock_word, 2, __ATOMIC_ACQUIRE))
		S4(futex, &lock_word, FUTEX_WAIT_PRIVATE, 2, 0);
}

static void unlock(void)
{
	if (__atomic_exchange_n(&lock_word, 0, __ATOMIC_RELEASE) == 2)
		S3(futex, &lock_word, FUTEX_WAKE_PRIVATE, 1);
}

/* ---- text ---- */

struct line { char s[512]; int n; };

static void put(struct line *l, const char *s)
{
	while (*s && l->n < (int)sizeof(l->s) - 1)
		l->s[l->n++] = *s++;
}

static void puthex(struct line *l, uint64_t v)
{
	char t[17], *p = t + 16;

	*p = 0;
	do
		*--p = "0123456789abcdef"[v & 15];
	while (v >>= 4);
	put(l, p);
}

/* say("kind", "key", value, ..., NULL): errors are stored as positive errno in e= */
static void say(const char *kind, ...)
{
	struct line l = { .n = 0 };
	const char *k;
	va_list ap;

	put(&l, kind);
	va_start(ap, kind);
	while ((k = va_arg(ap, const char *))) {
		put(&l, " ");
		put(&l, k);
		put(&l, "=");
		puthex(&l, va_arg(ap, uint64_t));
	}
	va_end(ap);
	l.s[l.n++] = '\n';
	S3(write, logfd, l.s, l.n);
}
#define V(x) ((uint64_t)(x))
#define ERR(r) V((r) < 0 ? -(r) : 0)

static void dec(struct line *l, uint32_t v)
{
	char t[11], *p = t + 10;

	*p = 0;
	do
		*--p = '0' + v % 10;
	while (v /= 10);
	put(l, p);
}

/* ---- what belongs to the NPU ---- */

/*
 * The caller's pointer may be bad. The kernel answers that with EFAULT and so does
 * a write to a pipe, while a plain read would crash.
 */
static int peek(void *to, uint64_t from, size_t n)
{
	size_t done, part;
	long w;

	/* in pages: a user who has many pipes gets new ones that hold only one page */
	for (done = 0; done < n; done += part) {
		part = n - done > 4096 ? 4096 : n - done;
		w = S3(write, copy[1], from + done, part);
		if (w > 0)
			S3(read, copy[0], (char *)to + done, w);
		if (w != (long)part)
			return 0;
	}
	return 1;
}

static uint64_t fd_rdev(int fd)
{
	/* statx is in 4.11 and later, and has one layout on all architectures */
	struct { uint32_t a[7]; uint16_t mode, s; uint32_t c[24];
		 uint32_t rmaj, rmin, dmaj, dmin; uint64_t d[14]; } st;
	_Static_assert(offsetof(__typeof__(st), mode) == 0x1c &&
		       offsetof(__typeof__(st), rmaj) == 0x80 && sizeof(st) == 256, "statx");

	if (S6(statx, fd, "", AT_EMPTY_PATH, 1 /* STATX_TYPE */, &st, 0) ||
	    (st.mode & 0170000) != 0020000)
		return 0;
	return (uint64_t)st.rmaj << 32 | st.rmin;
}

static int is_npu(int fd)
{
	if (npu_fake_is_dev)
		return npu_fake_is_dev(fd);
	if (!dev_rdev) {
		int f = S4(openat, AT_FDCWD, NPU_DEV, O_PATH | O_CLOEXEC, 0);

		if (f < 0)
			return 0;
		dev_rdev = fd_rdev(f);
		S3(close, f, 0, 0);
	}
	return dev_rdev && fd_rdev(fd) == dev_rdev;
}

static int is_dmabuf(int fd)
{
	char path[32] = "/proc/self/fd/", t[24];
	struct line l = { .n = 0 };
	long n;
	int i;

	dec(&l, fd);
	for (i = 0; i <= l.n; i++)
		path[14 + i] = i < l.n ? l.s[i] : 0;
	n = S4(readlinkat, AT_FDCWD, path, t, sizeof(t) - 1);
	if (n < 0)
		return 0;
	t[n] = 0;
	/* "/dmabuf:name", "anon_inode:dmabuf" on older kernels */
	for (i = 0; i + 6 <= n; i++)
		if (t[i] == 'd' && t[i + 1] == 'm' && t[i + 2] == 'a' && t[i + 3] == 'b' &&
		    t[i + 4] == 'u' && t[i + 5] == 'f')
			return 1;
	return 0;
}

static int armed(void)
{
	return !S3(faccessat, dirfd, "arm", 0);
}

/* ---- buffers ---- */

static void buf_drop(struct buf *b)
{
	if (b->map)
		S3(munmap, b->map, b->size, 0);
	if (b->own >= 0)
		S3(close, b->own, 0, 0);
	b->id = 0;
}

/* the driver looks for the fd and only warns if the address is another one */
static struct buf *buf_find(int npufd, int fd)
{
	for (int i = 0; i < MAX_BUFS; i++)
		if (bufs[i].id && bufs[i].npufd == npufd && bufs[i].fd == fd)
			return &bufs[i];
	return NULL;
}

/*
 * All clients share one NPU address space. So a buffer that overlaps a new one is
 * gone and we missed its end, unless it is the same dma-buf in another client.
 */
static void bufs_drop_stale(const struct buf *n)
{
	for (int i = 0; i < MAX_BUFS; i++) {
		struct buf *b = &bufs[i];

		if (!b->id || b == n || b->iova >= n->iova + n->size || n->iova >= b->iova + b->size)
			continue;
		if (b->npufd == n->npufd || b->iova != n->iova || b->size != n->size || !is_npu(b->npufd))
			buf_drop(b);
	}
}

static void buf_mapped(int npufd, const struct npu_map_buf *m)
{
	struct buf *b = buf_find(npufd, m->fd);
	long r = 0;
	int i;

	if (b)
		buf_drop(b);		/* we missed the end of the old one */
	for (i = 0; i < MAX_BUFS && bufs[i].id; i++)
		;
	if (i == MAX_BUFS) {
		say("err", "table", V(1), NULL);
		return;
	}
	b = &bufs[i];
	*b = (struct buf){ .id = ++next_buf, .npufd = npufd, .fd = m->fd, .iova = m->iova,
			   .size = m->size };
	/* a high number, so that the caller gets the fd numbers it would get anyway */
	b->own = S3(fcntl, m->fd, F_DUPFD_CLOEXEC, 512);
	if (b->own < 0)
		b->own = S3(fcntl, m->fd, F_DUPFD_CLOEXEC, 64);
	if (b->own >= 0 && (r = S3(lseek, b->own, 0, 2 /* SEEK_END */)) > 0)
		b->size = r;		/* the kernel maps the whole dma-buf */
	bufs_drop_stale(b);
	b->armed = armed();
	say("mapbuf", "seq", V(seq), "e", V(0), "npufd", V(npufd), "fd", V(m->fd), "req", V(m->size),
	    "size", b->size, "iova", b->iova, "buf", V(b->id), "armed", V(b->armed), NULL);
	if (b->armed && b->own >= 0) {
		r = S6(mmap, 0, b->size, PROT_READ, MAP_SHARED, b->own, 0);
		if (r < 0 && r > -4096)
			say("err", "mmapbuf", V(b->id), "e", ERR(r), NULL);
		else
			b->map = (void *)r;
	}
	for (i = 0; i < MAX_CPUMAPS; i++)
		if (cpumaps[i].len && !cpumaps[i].buf && cpumaps[i].fd == m->fd) {
			cpumaps[i].buf = b->id;
			say("mmap", "buf", V(b->id), "addr", cpumaps[i].addr, "len", cpumaps[i].len,
			    "prot", V(cpumaps[i].prot), NULL);
		}
}

static uint64_t checksum(const void *data, uint64_t n)
{
	const uint64_t *w = data;
	uint64_t h = 0xcbf29ce484222325ull;

	for (n /= 8; n--;) {
		h = (h ^ *w++) * 0x100000001b3ull;
		h ^= h >> 29;
	}
	return h;
}

/* returns the blob id, 0 if nothing was written */
static uint32_t blob_write(const void *data, uint64_t size, uint32_t buf)
{
	struct line name = { .n = 0 };
	uint64_t done = 0;
	long r = 0;
	int f;

	if (size > bytes_left) {
		say("err", "limit", V(buf), NULL);
		return 0;
	}
	put(&name, "blob-");
	dec(&name, pid);
	put(&name, "-");
	dec(&name, next_blob + 1);
	put(&name, ".bin");
	name.s[name.n] = 0;
	f = S4(openat, dirfd, name.s, O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, 0600);
	if (f < 0) {
		say("err", "blobopen", V(buf), "e", ERR(f), NULL);
		return 0;
	}
	while (done < size) {
		r = S3(write, f, (const char *)data + done, size - done);
		if (r <= 0)
			break;
		done += r;
	}
	S3(close, f, 0, 0);
	if (done < size) {
		say("err", "blobwrite", V(buf), "e", ERR(r), NULL);
		S3(unlinkat, dirfd, name.s, 0);
		return 0;
	}
	bytes_left -= size;
	return ++next_blob;
}

/* START and END always in pairs: ION may count them */
static void sync_buf(const struct buf *b, uint64_t flags)
{
	struct dma_buf_sync sync = { .flags = flags };

	if (!npu_fake_ioctl)
		S3(ioctl, b->own, DMA_BUF_IOCTL_SYNC, &sync);
}

/*
 * Buffers of all clients: a network can use an address that another client mapped.
 *
 * before: clean the CPU cache, so that the invalidate after the run cannot lose
 * data that the caller wrote and did not flush. START for writing only does not
 * invalidate. after: see what the NPU wrote.
 */
static void snapshot(int after, uint32_t s)
{
	int i, j;

	for (i = 0; i < MAX_BUFS; i++) {
		struct buf *b = &bufs[i];
		uint64_t sum;

		if (!b->id)
			continue;
		for (j = 0; j < i && !(bufs[j].id && bufs[j].iova == b->iova); j++)
			;
		if (j < i)
			continue;		/* the same dma-buf, mapped by two clients */
		if (!b->map) {
			say("snap", "seq", V(s), "post", V(after), "buf", V(b->id), "blob", V(0), NULL);
			continue;
		}
		if (after) {
			sync_buf(b, DMA_BUF_SYNC_START | DMA_BUF_SYNC_READ);
		} else {
			sync_buf(b, DMA_BUF_SYNC_START | DMA_BUF_SYNC_WRITE);
			sync_buf(b, DMA_BUF_SYNC_END | DMA_BUF_SYNC_WRITE);
		}
		sum = checksum(b->map, b->size);
		if (!b->blob || sum != b->sum) {
			b->blob = blob_write(b->map, b->size, b->id);
			b->sum = sum;
		}
		say("snap", "seq", V(s), "post", V(after), "buf", V(b->id), "blob", V(b->blob),
		    "sum", sum, NULL);
		if (after)
			sync_buf(b, DMA_BUF_SYNC_END | DMA_BUF_SYNC_READ);
	}
}

/* ---- ioctls ---- */

static long real_ioctl(int fd, unsigned long cmd, void *arg)
{
	return npu_fake_ioctl ? npu_fake_ioctl(fd, cmd, arg) : S3(ioctl, fd, cmd, arg);
}

static long do_load(int fd, void *arg, uint32_t s)
{
	static struct npu_load_patch p[NPU_MAX_PATCHES];
	struct npu_load_v2 q;
	int ok = peek(&q, (uintptr_t)arg, sizeof(q)), arm = armed(), have = 0, i;
	long r;

	if (ok && q.num_patches <= NPU_MAX_PATCHES)
		have = peek(p, q.patches, q.num_patches * sizeof(*p));
	if (arm)
		snapshot(0, s);
	r = real_ioctl(fd, NPU_IOC_LOAD_V2, arg);
	if (!ok) {
		say("err", "loadarg", V(s), "e", ERR(r), NULL);
		return r;
	}
	if (!r && !peek(&q, (uintptr_t)arg, sizeof(q)))
		say("err", "loadret", V(s), NULL);
	say("load", "seq", V(s), "e", ERR(r), "npufd", V(fd), "iova", q.iova, "fd", V(q.fd),
	    "size", V(q.size), "first", V(q.first_block_size), "flags", V(q.flags),
	    "prio", V(q.priority), "perf", V(q.perf_mode), "layers", V(q.num_layers),
	    "patches", V(q.num_patches), "rsv", V(q.reserved), "net", V(q.network),
	    "armed", V(arm), NULL);
	if (!have)
		say("err", "loadpatches", V(s), NULL);
	for (i = 0; have && i < (int)q.num_patches; i++)
		say("lpatch", "seq", V(s), "i", V(i), "value", V(p[i].value), "chunk", V(p[i].chunk_id),
		    "isize", V(p[i].instr_bytes), "vbits", V(p[i].var_bits),
		    "shift", V(p[i].shift_bits), "loc", V(p[i].loc_offset), NULL);
	if (arm)
		snapshot(1, s);
	if (!r && arm) {
		for (i = 0; i < MAX_NETS && nets[i].used; i++)
			;
		if (i < MAX_NETS) {
			nets[i].used = 1;
			nets[i].npufd = fd;
			nets[i].hdl = q.network;
		}
	}
	return r;
}

static long do_exec(int fd, void *arg, uint32_t s)
{
	static struct npu_exec_patch p[NPU_MAX_PATCHES];
	static uint8_t stats[NPU_MAX_STATS];
	struct npu_exec_v2 q;
	int ok = peek(&q, (uintptr_t)arg, sizeof(q)), arm = 0, have = 0, i;
	uint32_t blob = 0;
	long r;

	if (ok && q.num_patches <= NPU_MAX_PATCHES)
		have = peek(p, q.patches, q.num_patches * sizeof(*p));
	/* never for a network that was loaded while we were not armed */
	for (i = 0; ok && i < MAX_NETS; i++)
		if (nets[i].used && nets[i].hdl == q.network && nets[i].npufd == fd)
			arm = armed();
	if (arm)
		snapshot(0, s);
	r = real_ioctl(fd, NPU_IOC_EXEC_V2, arg);
	if (!ok) {
		say("err", "execarg", V(s), "e", ERR(r), NULL);
		return r;
	}
	if (!r)
		peek(&q, (uintptr_t)arg, sizeof(q));
	if (arm && !r && q.stats_size && q.stats_size <= NPU_MAX_STATS &&
	    peek(stats, q.stats, q.stats_size))
		blob = blob_write(stats, q.stats_size, 0);
	say("exec", "seq", V(s), "e", ERR(r), "npufd", V(fd), "net", V(q.network), "flags", V(q.flags),
	    "async", V(q.async), "stats", V(q.stats_size), "statsblob", V(blob),
	    "patches", V(q.num_patches), "rsv", V(q.reserved), "armed", V(arm), NULL);
	if (!have)
		say("err", "execpatches", V(s), NULL);
	for (i = 0; have && i < (int)q.num_patches; i++)
		say("epatch", "seq", V(s), "i", V(i), "iova", V(p[i].iova), "id", V(p[i].id), NULL);
	if (arm)
		snapshot(1, s);
	return r;
}

static void npufd_gone(int fd)
{
	int i;

	for (i = 0; i < MAX_BUFS; i++)
		if (bufs[i].id && bufs[i].npufd == fd)
			buf_drop(&bufs[i]);
	for (i = 0; i < MAX_NETS; i++)
		if (nets[i].npufd == fd)
			nets[i].used = 0;
}

static int known(uint32_t cmd)
{
	switch (cmd) {
	case NPU_IOC_GET_INFO: case NPU_IOC_MAP_BUF: case NPU_IOC_UNMAP_BUF: case NPU_IOC_UNLOAD:
	case NPU_IOC_LOAD_V2: case NPU_IOC_EXEC_V2: case NPU_IOC_SET_PROP: case NPU_IOC_GET_PROP:
		return 1;
	}
	return 0;
}

/* returns 0 or a negative errno, like the system call */
static long npu_ioctl(int fd, unsigned long cmd, void *arg)
{
	struct npu_map_buf m;
	struct npu_unmap_buf u;
	struct npu_prop p;
	struct npu_get_info in;
	uint32_t s, net;
	struct buf *b;
	int i, ok;
	long r;

	/* not ours: perhaps one that waits for an event, so never with the lock held */
	if (!known((uint32_t)cmd)) {
		r = real_ioctl(fd, cmd, arg);
		lock();
		say("other", "seq", V(++seq), "e", ERR(r), "cmd", V((uint32_t)cmd), NULL);
		unlock();
		return r;
	}
	/* A command waits for the firmware up to 20 s. The driver does not run them in parallel. */
	lock();
	if (fd < (int)sizeof(npufds))
		npufds[fd] = 1;
	s = ++seq;
	switch ((uint32_t)cmd) {
	case NPU_IOC_MAP_BUF:
		r = real_ioctl(fd, cmd, arg);
		if (!r && peek(&m, (uintptr_t)arg, sizeof(m)))
			buf_mapped(fd, &m);
		else
			say("err", "mapbuf", V(s), "e", ERR(r), NULL);
		break;
	case NPU_IOC_UNMAP_BUF:
		ok = peek(&u, (uintptr_t)arg, sizeof(u));
		r = real_ioctl(fd, cmd, arg);
		b = ok ? buf_find(fd, u.fd) : NULL;
		say("unmapbuf", "seq", V(s), "e", ERR(r), "iova", ok ? u.iova : 0,
		    "buf", V(b ? b->id : 0), NULL);
		if (b && !r)
			buf_drop(b);
		break;
	case NPU_IOC_LOAD_V2:
		r = do_load(fd, arg, s);
		break;
	case NPU_IOC_EXEC_V2:
		r = do_exec(fd, arg, s);
		break;
	case NPU_IOC_UNLOAD:
		ok = peek(&net, (uintptr_t)arg, sizeof(net));
		r = real_ioctl(fd, cmd, arg);
		say("unload", "seq", V(s), "e", ERR(r), "net", V(ok ? net : 0), NULL);
		for (i = 0; !r && ok && i < MAX_NETS; i++)
			if (nets[i].npufd == fd && nets[i].hdl == net)
				nets[i].used = 0;
		break;
	case NPU_IOC_SET_PROP:
	case NPU_IOC_GET_PROP:
		ok = peek(&p, (uintptr_t)arg, sizeof(p));
		r = real_ioctl(fd, cmd, arg);
		if ((uint32_t)cmd == NPU_IOC_GET_PROP && !r)
			ok = peek(&p, (uintptr_t)arg, sizeof(p));
		if (ok)
			say((uint32_t)cmd == NPU_IOC_GET_PROP ? "getprop" : "setprop", "seq", V(s),
			    "e", ERR(r), "id", V(p.id), "num", V(p.num), "net", V(p.network),
			    "p0", V(p.param[0]), "p1", V(p.param[1]), "p2", V(p.param[2]),
			    "p3", V(p.param[3]), "p4", V(p.param[4]), "p5", V(p.param[5]),
			    "p6", V(p.param[6]), "p7", V(p.param[7]), NULL);
		break;
	case NPU_IOC_GET_INFO:
		r = real_ioctl(fd, cmd, arg);
		if (!r && peek(&in, (uintptr_t)arg, sizeof(in)))
			say("info", "seq", V(s), "e", V(0), "fw", V(in.fw_version), "flags", V(in.flags), NULL);
		break;
	default:
		r = -ENOTTY_;		/* not reached, see known() */
	}
	unlock();
	return r;
}

static int wanted(int fd, unsigned long cmd)
{
	/* the first test costs nothing for all other ioctls of the process */
	return on && _IOC_TYPE(cmd) == 'n' && _IOC_NR(cmd) >= 1 && _IOC_NR(cmd) <= 11 &&
	       S3(getpid, 0, 0, 0) == pid && is_npu(fd);
}

/* ---- what the caller calls ---- */

API int ioctl(int fd, unsigned long cmd, ...)
{
	va_list ap;
	void *arg;

	va_start(ap, cmd);
	arg = va_arg(ap, void *);
	va_end(ap);
	/* bionic declares cmd as int: the upper half is not defined */
	cmd = (uint32_t)cmd;
	return ret_errno(wanted(fd, cmd) ? npu_ioctl(fd, cmd, arg) : S3(ioctl, fd, cmd, arg));
}

static int opened(long r, const char *path)
{
	if (on && r >= 0 && streq(path, NPU_DEV)) {
		lock();
		if (r < (long)sizeof(npufds))
			npufds[r] = 1;
		npufd_gone(r);		/* the number was used before and we missed the close */
		say("open", "npufd", V(r), NULL);
		unlock();
	}
	return ret_errno(r);
}

/* The harness has its own open(). It needs no record: ioctls are recognised by the fd. */
API int openat(int dir, const char *path, int flags, ...)
{
	va_list ap;
	int mode;

	va_start(ap, flags);
	mode = va_arg(ap, int);
	va_end(ap);
	return opened(S4(openat, dir, path, flags, flags & (O_CREAT | 020000000) ? mode : 0), path);
}

API int open(const char *path, int flags, ...)
{
	va_list ap;
	int mode;

	va_start(ap, flags);
	mode = va_arg(ap, int);
	va_end(ap);
	return opened(S4(openat, AT_FDCWD, path, flags, flags & (O_CREAT | 020000000) ? mode : 0), path);
}

API int __open_2(const char *path, int flags)
{
	return opened(S4(openat, AT_FDCWD, path, flags, 0), path);
}

API int close(int fd)
{
	if (on && fd >= 0 && fd < (int)sizeof(npufds) && npufds[fd]) {
		lock();
		if (is_npu(fd)) {
			say("close", "npufd", V(fd), NULL);
			npufd_gone(fd);
		}
		npufds[fd] = 0;
		unlock();
	}
	return ret_errno(S3(close, fd, 0, 0));
}

API void *mmap(void *addr, size_t len, int prot, int flags, int fd, long off)
{
	long r = S6(mmap, addr, len, prot, flags, fd, off);
	int i;

	if (on && fd >= 0 && !(r < 0 && r > -4096) && (flags & MAP_SHARED) && is_dmabuf(fd)) {
		lock();
		/* written to the trace when, and only if, this fd goes to MAP_BUF */
		for (i = 0; i < MAX_CPUMAPS && cpumaps[i].len; i++)
			;
		if (i < MAX_CPUMAPS) {
			cpumaps[i].addr = r;
			cpumaps[i].len = len;
			cpumaps[i].fd = fd;
			cpumaps[i].prot = prot;
			cpumaps[i].buf = 0;
		}
		unlock();
	}
	return (void *)ret_errno(r);
}

API int munmap(void *addr, size_t len)
{
	int i;

	for (i = 0; on && i < MAX_CPUMAPS; i++) {
		if (!cpumaps[i].len || cpumaps[i].addr != (uintptr_t)addr)
			continue;
		lock();
		if (cpumaps[i].len && cpumaps[i].buf)
			say("munmap", "buf", V(cpumaps[i].buf), "addr", V((uintptr_t)addr), "len", V(len), NULL);
		cpumaps[i].len = 0;
		unlock();
	}
	return ret_errno(S3(munmap, addr, len, 0));
}

#ifdef __LP64__
API int open64(const char *, int, ...) __attribute__((alias("open")));
API int openat64(int, const char *, int, ...) __attribute__((alias("openat")));
API void *mmap64(void *, size_t, int, int, int, long) __attribute__((alias("mmap")));
#endif

/* ---- ioctls that do not come through the functions above ---- */

static void on_sigsys(int sig, siginfo_t *si, void *ctx)
{
	ucontext_t *uc = ctx;
	(void)sig;

	/* SYS_SECCOMP, else somebody sent the signal: nothing sensible to do */
	if (si->si_code != 1)
		return;
#if defined(__aarch64__)
	{
		unsigned long long *r = (unsigned long long *)uc->uc_mcontext.regs;
		int fd = r[0];
		unsigned long cmd = (uint32_t)r[1];

		r[0] = wanted(fd, cmd) ? npu_ioctl(fd, cmd, (void *)r[2]) : S3(ioctl, fd, cmd, r[2]);
	}
#else
	{
		long long *g = (long long *)uc->uc_mcontext.gregs;
		int fd = g[8];				/* REG_RDI */
		unsigned long cmd = (uint32_t)g[9];	/* REG_RSI */

		g[13] = wanted(fd, cmd) ? npu_ioctl(fd, cmd, (void *)g[12])
					: S3(ioctl, fd, cmd, g[12]);
	}
#endif
}

#ifdef __x86_64__
asm(".text\nnpucap_restore: mov $15, %eax\n syscall\n");
extern void npucap_restore(void) __attribute__((visibility("hidden")));
#endif

static long trap_install(void)
{
	uint64_t ip = (uintptr_t)npucap_sys_ret;
#define LD(f)	BPF_STMT(BPF_LD | BPF_W | BPF_ABS, offsetof(struct seccomp_data, f))
#define ALLOW	BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_ALLOW)
#define JEQ(v, t, f) BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, (v), t, f)
	struct sock_filter f[] = {
		LD(arch), JEQ(AUDIT_ARCH_SELF, 1, 0), ALLOW,
		LD(nr), JEQ(__NR_ioctl, 1, 0), ALLOW,
		LD(args[1]),
		JEQ(NPU_IOC_MAP_BUF, 8, 0), JEQ(NPU_IOC_UNMAP_BUF, 7, 0),
		JEQ(NPU_IOC_LOAD_V2, 6, 0), JEQ(NPU_IOC_EXEC_V2, 5, 0),
		JEQ(NPU_IOC_UNLOAD, 4, 0), JEQ(NPU_IOC_SET_PROP, 3, 0),
		JEQ(NPU_IOC_GET_PROP, 2, 0), JEQ(NPU_IOC_GET_INFO, 1, 0), ALLOW,
		LD(instruction_pointer), JEQ((uint32_t)ip, 0, 2),
		BPF_STMT(BPF_LD | BPF_W | BPF_ABS, offsetof(struct seccomp_data, instruction_pointer) + 4),
		JEQ((uint32_t)(ip >> 32), 1, 0),
		BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_TRAP), ALLOW,
	};
	struct sock_fprog prog = { sizeof(f) / sizeof(*f), f };
	/* the kernel's struct, not the C library's */
	struct { void *handler; unsigned long flags; void *restorer; uint64_t mask; } sa = {
		.handler = (void *)on_sigsys,
		.flags = 4 /* SA_SIGINFO */ | 0x10000000 /* SA_RESTART */,
	};
	long r;

#ifdef __x86_64__
	sa.flags |= 0x04000000;		/* SA_RESTORER */
	sa.restorer = (void *)npucap_restore;
#endif
	r = S4(rt_sigaction, SIGSYS, &sa, 0, 8);
	if (!r)
		r = S6(prctl, PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0, 0);
	if (!r)
		r = S3(seccomp, SECCOMP_SET_MODE_FILTER, 0, &prog);
	return r;
}

/* out of the way: the caller gets the fd numbers it would get without us */
static int high(int fd)
{
	int r = S3(fcntl, fd, F_DUPFD_CLOEXEC, 500);

	if (r < 0)
		return fd;
	S3(close, fd, 0, 0);
	return r;
}

__attribute__((constructor)) static void npucap_init(int argc, char **argv, char **envp)
{
	const char *dir = NULL, *mb = NULL;
	struct line name = { .n = 0 };
	int trap = 0;
	long r = 0;

	(void)argc, (void)argv;
	for (; envp && *envp; envp++) {
		const char *e = *envp, *k = "NPUCAP_";

		while (*k && *e == *k)
			e++, k++;
		if (*k)
			continue;
		if (e[0] == 'D' && e[1] == 'I' && e[2] == 'R' && e[3] == '=')
			dir = e + 4;
		else if (e[0] == 'T' && e[1] == 'R' && e[2] == 'A' && e[3] == 'P' && e[4] == '=')
			trap = e[5] == '1';
		else if (e[0] == 'M' && e[1] == 'A' && e[2] == 'X' && e[3] == '_' && e[6] == '=')
			mb = e + 7;
	}
	if (!dir)
		return;
	if (mb)
		for (bytes_left = 0; *mb >= '0' && *mb <= '9'; mb++)
			bytes_left = bytes_left * 10 + ((uint64_t)(*mb - '0') << 20);
	pid = S3(getpid, 0, 0, 0);
	dirfd = S4(openat, AT_FDCWD, dir, O_DIRECTORY | O_RDONLY | O_CLOEXEC, 0);
	if (dirfd < 0)
		return;
	dirfd = high(dirfd);
	put(&name, "trace-");
	dec(&name, pid);
	put(&name, ".txt");
	name.s[name.n] = 0;
	logfd = S4(openat, dirfd, name.s, O_WRONLY | O_CREAT | O_APPEND | O_CLOEXEC, 0600);
	if (logfd < 0)
		return;
	logfd = high(logfd);
	if (S3(pipe2, copy, O_CLOEXEC, 0))
		return;
	copy[0] = high(copy[0]);
	copy[1] = high(copy[1]);
	r = trap ? trap_install() : 0;
	say("npucap", "v", V(1), "pid", V(pid), "trap", V(trap && !r), "e", ERR(r),
	    "errno", V(__errno || __errno_location), "armed", V(armed()), NULL);
	on = 1;
}
