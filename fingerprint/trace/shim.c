// SPDX-License-Identifier: AGPL-3.0-only
// Preloaded: library log to stderr, a pretend goodix device, no real sockets.
#include <sys/syscall.h>
#include "bionic.h"
static int dev = -1, ui = -1, nl = -1;
int __android_log_print(int prio, const char *tag, const char *fmt, ...)
{
	char b[1024]; va_list a; va_start(a, fmt); vsnprintf(b, sizeof(b), fmt, a); va_end(a);
	dprintf(2, "[%d] %s: %s\n", gettid(), tag, b); return 1;
}
int __android_log_write(int p, const char *tag, const char *m) { dprintf(2, "[%d] %s: %s\n", gettid(), tag, m); return 1; }
int open(const char *path, int flags, ...)
{
	va_list a; va_start(a, flags); int mode = va_arg(a, int); va_end(a);
	int fd;
	if (strstr(path, "goodix_fp") || strstr(path, "/gf")) {
		fd = dev = memfd_create("goodix", 0);
	} else if (strstr(path, "/dev/uinput")) {
		fd = ui = memfd_create("uinput", 0);
	} else {
		fd = syscall(SYS_openat, -100, path, flags, mode);
	}
	dprintf(2, "SHIM open %s %x = %d\n", path, flags, fd);
	return fd;
}
int ioctl(int fd, int req, void *arg)
{
	if (fd == dev && dev >= 0) {
		dprintf(2, "SHIM goodix ioctl %08x arg %lx\n", req, (long)arg);
		if (req == 0x6702 && getenv("FP_FD"))	/* reset */
			return syscall(SYS_ioctl, atoi(getenv("FP_FD")), 0x4670, 0);
		return 0;
	}
	if (fd == ui && ui >= 0)
		return 0;
	if (req == 0x40086200)	/* DMA_BUF_IOCTL_SYNC on a pretend ion buffer */
		return 0;
	int r = syscall(SYS_ioctl, fd, req, arg);
	dprintf(2, "SHIM ioctl fd %d %08x = %d\n", fd, req, r);
	return r;
}
int socket(int d, int t, int p)
{
	int s[2]; dprintf(2, "SHIM socket %d %d %d\n", d, t, p);
	if (socketpair(1, 2, 0, s)) return -1;
	nl = s[1]; return s[0];
}
int bind(int s, const void *a, unsigned l) { dprintf(2, "SHIM bind %d len %u\n", s, l); return 0; }
long sendmsg(int s, const void *m, int f) { dprintf(2, "SHIM sendmsg %d\n", s); return 64; }
int property_set(const char *k, const char *v) { dprintf(2, "SHIM property_set %s=%s\n", k, v); return 0; }
