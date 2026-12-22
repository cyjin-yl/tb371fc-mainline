// SPDX-License-Identifier: GPL-2.0-only
/*
 * Preloaded library that plays the device in user space:
 *  - /dev/msm_npu as the hooks that npucap.so looks for (npu_fake_*), buffers are memfds;
 *  - /dev/accel/accel0 with the ioctls of the Linux driver and the proposed debug one.
 * FAKE_NPU_DEAD=1: runs report success but write nothing.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <linux/sync_file.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/syscall.h>
#include <unistd.h>

#include "../msm_npu_abi.h"
#include "../replay_debug.h"
#include "qcom_npu_accel.h"
#include "toy.h"

static struct { int used, fd; uint64_t iova, size; void *map; } b[64];
static unsigned int next = 0xffff0000u;
static uint32_t nets[8];
static int npu = -1, accel = -1, dead;

static void *xlat(void *ctx, unsigned int iova, unsigned int n)
{
	int i;

	(void)ctx;
	for (i = 0; i < 64; i++)
		if (b[i].used && iova >= b[i].iova && iova - b[i].iova + (uint64_t)n <= b[i].size)
			return (char *)b[i].map + (iova - b[i].iova);
	return NULL;
}

static int add(int fd, uint64_t iova)
{
	int i;

	for (i = 0; i < 64 && b[i].used; i++)
		;
	if (i == 64)
		return -1;
	b[i].size = lseek(fd, 0, SEEK_END);
	/* system calls: npucap.so holds its lock here and hooks the functions */
	b[i].map = (void *)syscall(SYS_mmap, NULL, b[i].size, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0L);
	if (b[i].map == MAP_FAILED)
		return -1;
	next -= (b[i].size + 0xffff) & ~0xffffull;
	b[i].iova = iova ? iova : next;
	b[i].fd = fd;
	b[i].used = 1;
	return i;
}

static int dummy(const char *name)
{
	dead = getenv("FAKE_NPU_DEAD") != NULL;
	return memfd_create(name, MFD_CLOEXEC);
}

int npu_fake_open(void)
{
	return npu = dummy("npu");
}

int npu_fake_is_dev(int fd)
{
	return fd >= 0 && fd == npu;
}

static long load(uint32_t iova, uint32_t *net)
{
	int i;

	for (i = 0; i < 8 && nets[i]; i++)
		;
	if (i == 8 || toy_check(NULL, xlat, iova))
		return -EIO;
	nets[i] = iova;
	*net = i;		/* 0 is a valid handle here, to be nasty */
	return 0;
}

static long run(uint32_t net, uint32_t in, uint32_t out)
{
	if (net >= 8 || !nets[net])
		return -EINVAL;
	return dead ? 0 : toy_run(NULL, xlat, nets[net], in, out) ? -EIO : 0;
}

long npu_fake_ioctl(int fd, unsigned long cmd, void *arg)
{
	uint32_t in = 0, out = 0, j;
	int i;
	(void)fd;

	/* a kernel would answer EFAULT; any address this low is a bad pointer */
	if ((uintptr_t)arg < 4096)
		return -EFAULT;
	switch ((uint32_t)cmd) {
	case NPU_IOC_MAP_BUF: {
		struct npu_map_buf *m = arg;

		if (m->fd < 0 || (i = add(m->fd, 0)) < 0)
			return -ENOMEM;
		m->iova = b[i].iova;
		return 0;
	}
	case NPU_IOC_UNMAP_BUF: {
		struct npu_unmap_buf *u = arg;

		for (i = 0; i < 64; i++)
			if (b[i].used && b[i].iova == u->iova) {
				syscall(SYS_munmap, b[i].map, b[i].size);
				b[i].used = 0;
				return 0;
			}
		return -EINVAL;
	}
	case NPU_IOC_LOAD_V2: {
		struct npu_load_v2 *l = arg;

		return l->num_patches ? load(l->iova, &l->network) : -EINVAL;
	}
	case NPU_IOC_EXEC_V2: {
		struct npu_exec_v2 *x = arg;
		struct npu_exec_patch *p = (void *)(uintptr_t)x->patches;

		for (j = 0; j < x->num_patches; j++)
			*(p[j].id == TOY_IN ? &in : &out) = p[j].iova;
		if (x->stats_size)
			memset((void *)(uintptr_t)x->stats, 0x11, x->stats_size);
		return run(x->network, in, out);
	}
	case NPU_IOC_UNLOAD:
		nets[*(uint32_t *)arg & 7] = 0;
		return 0;
	case NPU_IOC_GET_INFO:
		*(struct npu_get_info *)arg = (struct npu_get_info){ 0x1000, 5 };
		return 0;
	case NPU_IOC_SET_PROP:
		return 0;
	case NPU_IOC_GET_PROP:
		((struct npu_prop *)arg)->param[0] = 3;
		return 0;
	}
	return -ENOTTY;
}

/* ---- the Linux side, for npu-replay ---- */

int open(const char *path, int flags, ...)
{
	va_list ap;
	int mode, i;

	va_start(ap, flags);
	mode = va_arg(ap, int);
	va_end(ap);
	if (strcmp(path, "/dev/accel/accel0"))
		return syscall(SYS_openat, AT_FDCWD, path, flags, mode);
	/* a new client finds nothing of the last one */
	for (i = 0; i < 64; i++)
		if (b[i].used) {
			syscall(SYS_munmap, b[i].map, b[i].size);
			close(b[i].fd);
			b[i].used = 0;
		}
	memset(nets, 0, sizeof(nets));
	return accel = dummy("accel");
}

static long accel_ioctl(unsigned long cmd, void *arg)
{
	uint32_t in = 0, out = 0, j;
	uint64_t at;
	int i, k;

	switch (cmd) {
	case DRM_IOCTL_QCOM_NPU_BO_CREATE: {
		struct drm_qcom_npu_bo_create *c = arg;
		int f = memfd_create("bo", MFD_CLOEXEC);

		c->size = (c->size + 4095) & ~4095ull;
		if (ftruncate(f, c->size) || (i = add(f, 0)) < 0)
			return -ENOMEM;
		c->handle = i + 1;
		return 0;
	}
	case DRM_IOCTL_QCOM_NPU_DEBUG_MAP_AT:
		at = ((struct drm_qcom_npu_debug_map_at *)arg)->iova;
		i = ((struct drm_qcom_npu_debug_map_at *)arg)->handle - 1;
		if (at & 4095 || at + b[i].size > 1ull << 32)
			return -EINVAL;
		for (k = 0; k < 64; k++)
			if (k != i && b[k].used && at < b[k].iova + b[k].size && b[k].iova < at + b[i].size)
				return -EBUSY;
		b[i].iova = at;
		return 0;
	case DRM_IOCTL_QCOM_NPU_BO_INFO: {
		struct drm_qcom_npu_bo_info *n = arg;

		n->size = b[n->handle - 1].size;
		n->iova = b[n->handle - 1].iova;
		n->mmap_offset = (uint64_t)n->handle << 32;
		return 0;
	}
	case DRM_IOCTL_QCOM_NPU_LOAD: {
		struct drm_qcom_npu_load *l = arg;

		return l->flags ? -EINVAL : load(b[l->handle - 1].iova, &l->network);
	}
	case DRM_IOCTL_QCOM_NPU_SUBMIT: {
		struct drm_qcom_npu_submit *s = arg;
		struct drm_qcom_npu_submit_patch *p = (void *)(uintptr_t)s->patches;

		for (j = 0; j < s->num_patches; j++)
			*(p[j].id == TOY_IN ? &in : &out) = b[p[j].handle - 1].iova;
		return s->flags ? -EINVAL : run(s->network, in, out);
	}
	case DRM_IOCTL_SYNCOBJ_CREATE:
	case DRM_IOCTL_SYNCOBJ_WAIT:
	case DRM_IOCTL_SYNCOBJ_DESTROY:
		return 0;
	case DRM_IOCTL_SYNCOBJ_HANDLE_TO_FD:
		((struct drm_syncobj_handle *)arg)->fd = memfd_create("sync", MFD_CLOEXEC);
		return 0;
	}
	return -ENOTTY;
}

int ioctl(int fd, unsigned long cmd, ...)
{
	va_list ap;
	void *arg;
	long r;

	va_start(ap, cmd);
	arg = va_arg(ap, void *);
	va_end(ap);
	if (accel >= 0 && cmd == SYNC_IOC_FILE_INFO) {
		((struct sync_file_info *)arg)->status = 1;
		return 0;
	}
	if (accel >= 0 && fd == accel)
		r = accel_ioctl(cmd, arg);
	else if (npu >= 0 && fd == npu)
		r = npu_fake_ioctl(fd, cmd, arg);	/* without npucap.so in front */
	else
		return syscall(SYS_ioctl, fd, cmd, arg);
	if (r < 0) {
		errno = -r;
		return -1;
	}
	return r;
}

void *mmap(void *a, size_t n, int prot, int flags, int fd, off_t off)
{
	if (accel >= 0 && fd == accel) {
		fd = b[(off >> 32) - 1].fd;
		off = 0;
	}
	return (void *)syscall(SYS_mmap, a, n, prot, flags, fd, off);
}
