// SPDX-License-Identifier: GPL-2.0-only
/*
 * Two small libraries that take the place of Android ones, so that the stock library starts
 * without the rest of Android: liblog.so (-DLOG), which writes to stderr, and libcdsprpc.so,
 * whose functions always fail. So no program can reach the compute DSP either.
 */
#include <stdarg.h>
#include <stdio.h>

#ifdef LOG
int __android_log_print(int prio, const char *tag, const char *fmt, ...)
{
	va_list ap;

	fprintf(stderr, "log %d %s: ", prio, tag ? tag : "");
	va_start(ap, fmt);
	vfprintf(stderr, fmt ? fmt : "", ap);
	va_end(ap);
	fputc('\n', stderr);
	return 1;
}
#else
static int refuse(const char *what)
{
	fprintf(stderr, "stub: %s refused\n", what);
	return -1;
}

int remote_handle64_open(const char *name, unsigned long long *h) { (void)name; (void)h; return refuse("remote open"); }
int remote_handle64_close(unsigned long long h) { (void)h; return refuse("remote close"); }
int remote_handle64_invoke(unsigned long long h, unsigned int sc, void *a) { (void)h; (void)sc; (void)a; return refuse("remote invoke"); }
int remote_handle64_control(unsigned int r, void *d, unsigned int n) { (void)r; (void)d; (void)n; return refuse("remote control"); }
/* looked up by name; the library does not start without them */
int remote_mmap64(void) { return refuse("remote mmap"); }
int remote_munmap64(void) { return refuse("remote munmap"); }
int remote_handle_control(void) { return refuse("remote handle control"); }
int remote_session_control(void) { return refuse("remote session control"); }
#endif
