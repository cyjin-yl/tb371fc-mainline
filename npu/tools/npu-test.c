// SPDX-License-Identifier: GPL-2.0-only
/*
 * Test for the Qualcomm SM8250 NPU driver. Needs only libc and the kernel's user
 * space headers, so it builds for glibc, musl and bionic:
 *
 *   aarch64-linux-gnu-gcc -static -O2 -Wall -I.. -o npu-test npu-test.c
 *   aarch64-linux-android30-clang -O2 -Wall -I.. -o npu-test npu-test.c
 *
 * Without options it tests limits, buffers and argument checks. None of that
 * starts the firmware. There is no compiled network, so running one is not
 * tested. If the driver was loaded with debug_map_at=N, it also puts buffers at
 * chosen NPU addresses (needs root).
 */
#include <err.h>
#include <errno.h>
#include <fcntl.h>
#include <inttypes.h>
#include <linux/dma-buf.h>
#include <linux/dma-heap.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <unistd.h>

#include "qcom_npu_accel.h"
#include "qcom_npu_debug.h"

static int fd = -1, failed;
static unsigned int debug_bits;	/* the driver parameter debug_map_at */

static int xioctl(int f, unsigned long req, void *arg)
{
	int ret;

	do
		ret = ioctl(f, req, arg);
	while (ret && errno == EINTR);
	return ret ? -errno : 0;
}

static void check(bool ok, const char *what)
{
	printf("%s %s\n", ok ? "ok  " : "FAIL", what);
	failed += !ok;
}

/* want: 0 or a positive errno */
static void expect(int ret, int want, const char *what)
{
	printf("%s %s", ret == -want ? "ok  " : "FAIL", what);
	if (ret != -want)
		printf(": got \"%s\", expected \"%s\"", strerror(-ret), strerror(want));
	putchar('\n');
	failed += ret != -want;
}

static int open_node(const char *path)
{
	char name[32] = "";
	struct drm_version v = { .name = name, .name_len = sizeof(name) - 1 };
	int f = open(path, O_RDWR | O_CLOEXEC);

	if (f < 0)
		return -errno;
	if (xioctl(f, DRM_IOCTL_VERSION, &v) || strcmp(name, "qcom-npu")) {
		close(f);
		return -ENODEV;
	}
	printf("%s: %s %d.%d\n", path, name, v.version_major, v.version_minor);
	return f;
}

static void find_node(char *path, size_t size)
{
	int i, ret;

	for (i = 0; i < 64; i++) {
		snprintf(path, size, "/dev/accel/accel%d", i);
		ret = open_node(path);
		if (ret >= 0) {
			fd = ret;
			return;
		}
		if (ret != -ENOENT && ret != -ENODEV)
			warnx("%s: %s", path, strerror(-ret));
	}
	errx(1, "no NPU found");
}

static int get_param(uint32_t param, uint32_t index, uint64_t *value)
{
	struct drm_qcom_npu_get_param p = { .param = param, .index = index };
	int ret = xioctl(fd, DRM_IOCTL_QCOM_NPU_GET_PARAM, &p);

	*value = p.value;
	return ret;
}

static int bo_create(uint64_t size, uint32_t flags, uint32_t *handle)
{
	struct drm_qcom_npu_bo_create c = { .size = size, .flags = flags };
	int ret = xioctl(fd, DRM_IOCTL_QCOM_NPU_BO_CREATE, &c);

	*handle = c.handle;
	return ret;
}

static int bo_info(uint32_t handle, struct drm_qcom_npu_bo_info *info)
{
	*info = (struct drm_qcom_npu_bo_info){ .handle = handle };
	return xioctl(fd, DRM_IOCTL_QCOM_NPU_BO_INFO, info);
}

static void bo_close(uint32_t handle)
{
	struct drm_gem_close c = { .handle = handle };

	expect(xioctl(fd, DRM_IOCTL_GEM_CLOSE, &c), 0, "close handle");
}

static uint32_t *bo_map(const struct drm_qcom_npu_bo_info *info)
{
	void *p = mmap(NULL, info->size, PROT_READ | PROT_WRITE, MAP_SHARED, fd,
		       info->mmap_offset);

	if (p == MAP_FAILED)
		err(1, "mmap");
	return p;
}

static void fill(uint32_t *p, uint64_t size, uint32_t seed)
{
	uint64_t i;

	for (i = 0; i < size / 4; i++)
		p[i] = i * 2654435761u ^ seed;
}

static bool verify(const uint32_t *p, uint64_t size, uint32_t seed)
{
	uint64_t i;

	for (i = 0; i < size / 4; i++)
		if (p[i] != (uint32_t)(i * 2654435761u ^ seed))
			return false;
	return true;
}

static bool all_zero(const uint32_t *p, uint64_t size)
{
	uint64_t i;

	for (i = 0; i < size / 4; i++)
		if (p[i])
			return false;
	return true;
}

static void dmabuf_sync(int buf, uint64_t flags)
{
	struct dma_buf_sync s = { .flags = flags | DMA_BUF_SYNC_RW };

	expect(xioctl(buf, DMA_BUF_IOCTL_SYNC, &s), 0, "dma-buf sync");
}

static void show_params(void)
{
	static const struct {
		uint32_t id;
		const char *name;
	} params[] = {
		{ DRM_QCOM_NPU_PARAM_MAX_NETWORKS, "networks" },
		{ DRM_QCOM_NPU_PARAM_MAX_PATCHES, "patches" },
		{ DRM_QCOM_NPU_PARAM_MAX_BO_SIZE, "bytes in a buffer" },
		{ DRM_QCOM_NPU_PARAM_MAX_JOBS, "queued jobs" },
	};
	uint64_t v;
	size_t i;

	for (i = 0; i < sizeof(params) / sizeof(params[0]); i++) {
		expect(get_param(params[i].id, 0, &v), 0, "read limit");
		printf("     at most %" PRIu64 " %s\n", v, params[i].name);
	}
}

static void show_caps(void)
{
	uint64_t v;
	int i, ret;

	for (i = 0; i < 8; i++) {
		ret = get_param(DRM_QCOM_NPU_PARAM_FW_CAPS, i, &v);
		expect(ret, 0, "read firmware capability word");
		if (ret)
			return;
		printf("     word %d: %#" PRIx64 "\n", i, v);
	}
}

static void test_buffer(uint64_t size)
{
	struct drm_prime_handle prime = { .flags = DRM_CLOEXEC | DRM_RDWR };
	struct drm_qcom_npu_bo_info info;
	uint32_t handle, *p, *q;
	int ret;

	printf("buffer of %" PRIu64 " bytes\n", size);
	ret = bo_create(size, 0, &handle);
	expect(ret, 0, "create");
	if (ret)
		return;
	expect(bo_info(handle, &info), 0, "info");
	printf("     size %#" PRIx64 " iova %#" PRIx64 "\n", (uint64_t)info.size,
	       (uint64_t)info.iova);
	check(info.size >= size, "size is large enough");
	check(info.iova && info.iova + info.size <= 1ull << 32, "iova range is below 4 GiB");

	p = bo_map(&info);
	check(all_zero(p, info.size), "new buffer is zeroed");
	fill(p, info.size, handle);
	check(verify(p, info.size, handle), "pattern through the accel node");

	prime.handle = handle;
	expect(xioctl(fd, DRM_IOCTL_PRIME_HANDLE_TO_FD, &prime), 0, "export");
	q = mmap(NULL, info.size, PROT_READ | PROT_WRITE, MAP_SHARED, prime.fd, 0);
	if (q == MAP_FAILED)
		err(1, "mmap of the dma-buf");
	dmabuf_sync(prime.fd, DMA_BUF_SYNC_START);
	check(verify(q, info.size, handle), "pattern through the dma-buf");
	dmabuf_sync(prime.fd, DMA_BUF_SYNC_END);

	/* the mappings and the dma-buf keep the memory */
	bo_close(handle);
	check(verify(p, info.size, handle), "pattern after closing the handle");
	munmap(p, info.size);
	fill(q, info.size, 7);

	expect(xioctl(fd, DRM_IOCTL_PRIME_FD_TO_HANDLE, &prime), 0, "import again");
	munmap(q, info.size);
	close(prime.fd);
	expect(bo_info(prime.handle, &info), 0, "info");
	p = bo_map(&info);
	check(verify(p, info.size, 7), "pattern after the import");
	munmap(p, info.size);
	bo_close(prime.handle);
}

static void test_foreign_buffer(void)
{
	struct dma_heap_allocation_data a = {
		.len = 1 << 20,
		.fd_flags = O_RDWR | O_CLOEXEC,
	};
	struct drm_prime_handle prime = { 0 };
	struct drm_qcom_npu_bo_info info;
	int heap = open("/dev/dma_heap/system", O_RDONLY | O_CLOEXEC);
	uint32_t *p, *q;
	int ret;

	printf("buffer of another driver\n");
	if (heap < 0) {
		printf("skip /dev/dma_heap/system: %s\n", strerror(errno));
		return;
	}
	ret = xioctl(heap, DMA_HEAP_IOCTL_ALLOC, &a);
	close(heap);
	expect(ret, 0, "allocate from the system heap");
	if (ret)
		return;
	prime.fd = a.fd;
	ret = xioctl(fd, DRM_IOCTL_PRIME_FD_TO_HANDLE, &prime);
	expect(ret, 0, "import");
	if (!ret) {
		expect(bo_info(prime.handle, &info), 0, "info");
		printf("     size %#" PRIx64 " iova %#" PRIx64 "\n",
		       (uint64_t)info.size, (uint64_t)info.iova);
		check(info.size == a.len && info.iova &&
		      info.iova + info.size <= 1ull << 32, "size and iova");
		p = mmap(NULL, a.len, PROT_READ | PROT_WRITE, MAP_SHARED, a.fd, 0);
		if (p == MAP_FAILED)
			err(1, "mmap of the heap buffer");
		dmabuf_sync(a.fd, DMA_BUF_SYNC_START);
		fill(p, a.len, 3);
		q = bo_map(&info);
		check(verify(q, a.len, 3), "pattern through the accel node");
		dmabuf_sync(a.fd, DMA_BUF_SYNC_END);
		munmap(q, a.len);
		munmap(p, a.len);
		bo_close(prime.handle);
	}
	close(a.fd);
}

static int map_at(uint32_t handle, uint64_t iova)
{
	struct drm_qcom_npu_debug_map_at m = { .handle = handle, .iova = iova };

	return xioctl(fd, DRM_IOCTL_QCOM_NPU_DEBUG_MAP_AT, &m);
}

static uint64_t bo_iova(uint32_t handle)
{
	struct drm_qcom_npu_bo_info info;

	return bo_info(handle, &info) ? 0 : info.iova;
}

/* Only the page tables are tested: nothing but a network reads through them */
static void test_map_at(void)
{
	const uint64_t start = 1ull << debug_bits, end = 1ull << 32, size = 2 << 20;
	struct drm_qcom_npu_debug_map_at pad = { .pad = 1, .iova = start };
	struct drm_qcom_npu_bo_info info;
	uint32_t a, b, c, *p;
	int i, ret;

	printf("chosen NPU addresses\n");
	expect(bo_create(size, 0, &a), 0, "create a buffer");
	if (!debug_bits) {
		expect(map_at(a, 0x80000000), EPERM, "driver without debug_map_at");
		bo_close(a);
		return;
	}
	expect(bo_create(size, 0, &b), 0, "create a buffer");
	expect(bo_create(4096, 0, &c), 0, "create a buffer");
	check(bo_iova(a) < start && bo_iova(b) < start && bo_iova(c) < start,
	      "automatic addresses are below 2^N");
	pad.handle = a;
	expect(xioctl(fd, DRM_IOCTL_QCOM_NPU_DEBUG_MAP_AT, &pad), EINVAL, "padding set");
	expect(map_at(12345, start), ENOENT, "unknown handle");
	expect(map_at(a, start + 1), EINVAL, "not aligned");
	expect(map_at(a, 0), EINVAL, "address 0");
	expect(map_at(a, start - 4096), EINVAL, "below 2^N");
	expect(map_at(a, end - size + 4096), EINVAL, "end above 4 GiB");
	expect(map_at(a, end), EINVAL, "start at 4 GiB");
	expect(map_at(a, UINT64_MAX - 4095), EINVAL, "last page of 2^64");

	expect(map_at(a, end - size), 0, "the last 2 MiB");
	check(bo_iova(a) == end - size, "buffer is there");
	expect(map_at(a, start), EBUSY, "a second address");
	expect(map_at(b, end - size), EBUSY, "same place");
	expect(map_at(b, end - 2 * size + 4096), EBUSY, "overlap at the end");
	expect(map_at(c, end - 4096), EBUSY, "overlap inside");
	check(bo_iova(b) < start && bo_iova(c) < start, "refused buffers did not move");
	expect(map_at(b, end - 2 * size), 0, "right below it");
	expect(map_at(c, start), 0, "at 2^N");

	bo_info(a, &info);
	p = bo_map(&info);
	fill(p, size, 9);
	check(verify(p, size, 9), "pattern through the accel node");
	munmap(p, size);
	bo_close(a);
	expect(map_at(c, end - 4096), EBUSY, "one address for a buffer");
	bo_close(c);
	bo_close(b);

	/* the pages are other ones each time, a mapping that stayed would show up */
	for (i = ret = 0; i < 50 && !ret; i++) {
		ret = bo_create(size + i * 4096, 0, &a);
		if (!ret)
			ret = map_at(a, end - (64ull << 20) + i * 4096);
		if (!ret && bo_iova(a) != end - (64ull << 20) + i * 4096)
			ret = -EIO;
		if (!ret) {
			struct drm_gem_close cl = { .handle = a };

			ret = xioctl(fd, DRM_IOCTL_GEM_CLOSE, &cl);
		}
	}
	expect(ret, 0, "50 times map and free");
}

static int load(struct drm_qcom_npu_load l)
{
	return xioctl(fd, DRM_IOCTL_QCOM_NPU_LOAD, &l);
}

static int submit(struct drm_qcom_npu_submit s)
{
	return xioctl(fd, DRM_IOCTL_QCOM_NPU_SUBMIT, &s);
}

/* "with" is a valid request with one field changed */
#define EXPECT_WITH(call, want, good, field, val) do {			\
	__typeof__(good) with = good;					\
									\
	with.field = val;						\
	expect(call(with), want, #call " with " #field " = " #val);	\
} while (0)

static void test_arguments(void)
{
	static const struct drm_qcom_npu_load_patch lp[1];
	struct drm_qcom_npu_submit_patch sp[5] = { { 0 } }, bad[1] = { { 0 } };
	struct drm_syncobj_destroy destroy = { 0 };
	struct drm_syncobj_create sync = { 0 };
	struct drm_qcom_npu_unload u = { .network = 1 };
	struct drm_qcom_npu_bo_info info;
	struct drm_qcom_npu_submit s;
	struct drm_qcom_npu_load l;
	uint64_t max_bo, max_patches, v;
	uint32_t handle, h;

	printf("argument checks\n");
	expect(get_param(DRM_QCOM_NPU_PARAM_MAX_BO_SIZE, 0, &max_bo), 0, "read limit");
	expect(get_param(DRM_QCOM_NPU_PARAM_MAX_PATCHES, 0, &max_patches), 0, "read limit");
	expect(get_param(DRM_QCOM_NPU_PARAM_MAX_JOBS, 1, &v), EINVAL, "limit with an index");
	expect(get_param(DRM_QCOM_NPU_PARAM_FW_CAPS, 8, &v), EINVAL, "capability word 8");
	expect(get_param(1000, 0, &v), EINVAL, "unknown parameter");

	expect(bo_create(0, 0, &h), EINVAL, "empty buffer");
	expect(bo_create(max_bo + 1, 0, &h), EINVAL, "buffer over the limit");
	expect(bo_create(UINT64_MAX, 0, &h), EINVAL, "buffer of 2^64 - 1 bytes");
	expect(bo_create(4096, 1, &h), EINVAL, "buffer with unknown flags");
	expect(bo_info(12345, &info), ENOENT, "info for an unknown handle");
	info = (struct drm_qcom_npu_bo_info){ .handle = 1, .pad = 1 };
	expect(xioctl(fd, DRM_IOCTL_QCOM_NPU_BO_INFO, &info), EINVAL, "info with padding set");

	expect(bo_create(65536, 0, &handle), 0, "create a buffer");
	l = (struct drm_qcom_npu_load){
		.handle = handle, .first_block_size = 4096, .num_layers = 1,
		.patches = (uintptr_t)lp, .num_patches = 1,
	};
	if (!debug_bits)	/* else this is a valid request */
		EXPECT_WITH(load, EINVAL, l, flags, 1);
	EXPECT_WITH(load, EINVAL, l, pad, 1);
	EXPECT_WITH(load, EINVAL, l, offset, 4096);
	EXPECT_WITH(load, EINVAL, l, first_block_size, 0);
	EXPECT_WITH(load, EINVAL, l, first_block_size, 65537);
	EXPECT_WITH(load, EINVAL, l, num_layers, 0);
	EXPECT_WITH(load, EINVAL, l, num_patches, 0);
	EXPECT_WITH(load, EINVAL, l, num_patches, max_patches + 1);
	EXPECT_WITH(load, EINVAL, l, num_patches, UINT32_MAX);
	EXPECT_WITH(load, EFAULT, l, patches, 8);
	EXPECT_WITH(load, ENOENT, l, handle, 12345);

	expect(xioctl(fd, DRM_IOCTL_QCOM_NPU_UNLOAD, &u), ENOENT, "unload an unknown network");
	u.network = 0;
	expect(xioctl(fd, DRM_IOCTL_QCOM_NPU_UNLOAD, &u), ENOENT, "unload network 0");
	u.network = UINT32_MAX;
	expect(xioctl(fd, DRM_IOCTL_QCOM_NPU_UNLOAD, &u), ENOENT, "unload network 2^32 - 1");
	u.pad = 1;
	expect(xioctl(fd, DRM_IOCTL_QCOM_NPU_UNLOAD, &u), EINVAL, "unload with padding set");

	expect(xioctl(fd, DRM_IOCTL_SYNCOBJ_CREATE, &sync), 0, "create a syncobj");
	sp[0].handle = handle;
	s = (struct drm_qcom_npu_submit){
		.network = 1, .patches = (uintptr_t)sp, .num_patches = 1,
		.out_syncobj = sync.handle,
	};
	expect(submit(s), ENOENT, "submit without a network");
	EXPECT_WITH(submit, debug_bits ? ENOENT : EINVAL, s, flags, 1);
	EXPECT_WITH(submit, EINVAL, s, pad, 1);
	EXPECT_WITH(submit, EINVAL, s, num_patches, 0);
	EXPECT_WITH(submit, EINVAL, s, num_patches, max_patches + 1);
	EXPECT_WITH(submit, EFAULT, s, patches, 8);
	EXPECT_WITH(submit, ENOENT, s, out_syncobj, 0);
	EXPECT_WITH(submit, EINVAL, s, in_syncobj, sync.handle);
	EXPECT_WITH(submit, ENOENT, s, in_syncobj, 12345);
	bad[0].handle = 12345;
	EXPECT_WITH(submit, ENOENT, s, patches, (uintptr_t)bad);
	bad[0].handle = handle;
	bad[0].offset = 4096;
	EXPECT_WITH(submit, EINVAL, s, patches, (uintptr_t)bad);

	/* Exercise both sides of the on-stack patch limit without firmware. */
	for (uint32_t i = 1; i < 5; i++)
		sp[i].handle = handle;
	for (uint32_t n = 4; n <= 5; n++) {
		s.num_patches = n;
		expect(submit(s), ENOENT, "multiple buffers without a network");
		EXPECT_WITH(submit, EFAULT, s, patches, 8);
		sp[n - 1].offset = 4096;
		expect(submit(s), EINVAL, "nonzero offset in the last patch");
		sp[n - 1].offset = 0;
	}

	destroy.handle = sync.handle;
	expect(xioctl(fd, DRM_IOCTL_SYNCOBJ_DESTROY, &destroy), 0, "destroy the syncobj");
	bo_close(handle);
}

/*
 * A network of zeros. The firmware may refuse it, crash or time out; what matters
 * is that the driver survives it. If it accepts, that proves nothing: it may read
 * the network only when it runs.
 */
static void bad_load(void)
{
	static const struct drm_qcom_npu_load_patch lp[1];
	struct drm_qcom_npu_load l = {
		.first_block_size = 4096, .num_layers = 1,
		.patches = (uintptr_t)lp, .num_patches = 1,
	};
	struct drm_qcom_npu_unload u = { 0 };
	int ret;

	printf("invalid network\n");
	expect(bo_create(65536, 0, &l.handle), 0, "create a buffer");
	ret = xioctl(fd, DRM_IOCTL_QCOM_NPU_LOAD, &l);
	printf("     load: %s, network %u, firmware status %#x\n", strerror(-ret),
	       l.network, l.fw_status);
	check(!ret || ret == -EREMOTEIO || ret == -ETIMEDOUT || ret == -EIO,
	      "defined result");
	if (!ret) {
		u.network = l.network;
		expect(xioctl(fd, DRM_IOCTL_QCOM_NPU_UNLOAD, &u), 0, "unload");
	}
	bo_close(l.handle);
	printf("     the firmware must still answer, or start again\n");
	show_caps();
}

static void usage(void)
{
	fprintf(stderr,
		"usage: npu-test [-d node] [-f] [-L]\n"
		"  -d node  use this node instead of searching /dev/accel\n"
		"  -f       also start the firmware and read its capabilities\n"
		"  -L       also load an invalid network; can crash the firmware\n");
	exit(2);
}

int main(int argc, char **argv)
{
	bool caps = false, invalid = false;
	char path[64];
	FILE *f;
	int opt, ret;

	path[0] = '\0';
	while ((opt = getopt(argc, argv, "d:fL")) != -1) {
		switch (opt) {
		case 'd':
			snprintf(path, sizeof(path), "%s", optarg);
			break;
		case 'f':
			caps = true;
			break;
		case 'L':
			invalid = true;
			break;
		default:
			usage();
		}
	}
	if (optind != argc)
		usage();
	setvbuf(stdout, NULL, _IOLBF, 0);

	if (path[0]) {
		fd = open_node(path);
		if (fd < 0)
			errx(1, "%s: %s", path, strerror(-fd));
	} else {
		find_node(path, sizeof(path));
	}
	ret = open_node(path);
	expect(ret < 0 ? ret : 0, EBUSY, "second open");

	f = fopen("/sys/module/qcom_npu/parameters/debug_map_at", "r");
	if (f) {
		if (fscanf(f, "%u", &debug_bits) != 1)
			debug_bits = 0;
		fclose(f);
	}
	if (debug_bits && geteuid())
		errx(1, "the driver is in debug mode, run this as root");

	show_params();
	test_buffer(1);
	test_buffer(65536);
	test_buffer(16 << 20);
	test_foreign_buffer();
	test_arguments();
	test_map_at();
	if (caps)
		show_caps();
	if (invalid)
		bad_load();
	close(fd);
	printf("%s, %d failed\n", failed ? "FAILED" : "passed", failed);
	return !!failed;
}
