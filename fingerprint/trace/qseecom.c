// SPDX-License-Identifier: AGPL-3.0-only
// Our own libQSEEComAPI.so (interface: AOSP QSEEComAPI.h). Without a device it
// only prints what would be sent and answers with zeros.
#include "bionic.h"
struct handle { unsigned char *buf; };
struct fd_info { struct { int32_t fd; uint32_t off; } d[4]; };
static void dump(const char *t, const unsigned char *p, unsigned n)
{
	dprintf(2, "%s len %u:", t, n);
	for (unsigned i = 0; i + 4 <= n && i < 192; i += 4) dprintf(2, " %x", *(const uint32_t *)(p + i));
	dprintf(2, "\n");
}
int QSEECom_start_app(struct handle **h, const char *path, const char *name, uint32_t size)
{
	dprintf(2, "QSEE start %s %s buffer %u\n", path, name, size);
	*h = calloc(1, 4096); (*h)->buf = calloc(1, size + 4096); return 0;
}
int QSEECom_shutdown_app(struct handle **h) { dprintf(2, "QSEE stop\n"); *h = 0; return 0; }
int QSEECom_send_cmd(struct handle *h, void *s, uint32_t sl, void *r, uint32_t rl)
{
	dprintf(2, "QSEE cmd at %ld answer at %ld len %u\n", (long)((unsigned char *)s - h->buf), (long)((unsigned char *)r - h->buf), rl);
	dump(" send", s, sl); memset(r, 0, rl); return 0;
}
int QSEECom_send_modified_cmd(struct handle *h, void *s, uint32_t sl, void *r, uint32_t rl, struct fd_info *f)
{
	for (int i = 0; i < 4; i++) {
		if (f->d[i].fd <= 0) continue;
		dprintf(2, "QSEE fd %d at %u\n", f->d[i].fd, f->d[i].off);
		uint32_t *m = mmap(0, 4096, 3, 1, f->d[i].fd, 0);	/* PROT_READ | PROT_WRITE, MAP_SHARED */
		if (m != (void *)-1) { dump(" buffer", (void *)m, 192); munmap(m, 4096); }
	}
	return QSEECom_send_cmd(h, s, sl, r, rl);
}
int QSEECom_set_bandwidth(struct handle *h, _Bool on) { return 0; }
