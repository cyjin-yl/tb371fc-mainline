// SPDX-License-Identifier: AGPL-3.0-only
// Our own libQSEEComAPI.so (interface: AOSP QSEEComAPI.h). It prints what would
// be sent and answers with zeros. With FP_FD, the number of an open
// /dev/tb371fc-fp, it sends the commands listed in FP_ALLOW and refuses all others.
#include "bionic.h"
struct xfer { uint64_t req, rsp, data, service; uint32_t req_len, rsp_len, data_len, service_len, service_id, reserved; };	/* linux/tb371fc-fp.h */
#define FP_XFER 0xc0384671
#include "files.h"
#define DATA_LEN 1597440
#define CMD_ID 8	/* word of the request */
int ioctl(int, int, ...);
static int device(void) { const char *e = getenv("FP_FD"); return e ? atoi(e) : -1; }
static int allowed(uint32_t id)
{
	const char *e = getenv("FP_ALLOW"); char t[16];
	snprintf(t, sizeof(t), ",%u,", id);
	return e && strstr(e, t);
}
static int rec_n;
static void rec(const char *k, uint32_t id, const void *p, unsigned n)
{
	char f[200]; if (!getenv("FP_REC")) return;
	snprintf(f, sizeof(f), "/rec/%04d-%u-%s", rec_n, id, k);
	int fd = open(f, 01101, 0600); if (fd < 0) return; write(fd, p, n); close(fd);
}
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
	if (device() >= 0 && strcmp(name, "goodixfp")) return -1;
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
	uint32_t id = ((uint32_t *)s)[CMD_ID];
	if (f->d[0].fd <= 0 || f->d[0].off || f->d[1].fd > 0) { dprintf(2, "QSEE unexpected buffers\n"); return -1; }
	uint32_t *m = mmap(0, DATA_LEN, 3, 1, f->d[0].fd, 0);	/* PROT_READ | PROT_WRITE, MAP_SHARED */
	if (m == (void *)-1) return -1;
	dump(" send", s, sl); dump(" buffer", (void *)m, 192);
	int ret = 0; uint32_t dl = ((uint32_t *)s)[9]; if (dl > DATA_LEN) dl = DATA_LEN; rec_n++;
	uint32_t z = DATA_LEN / 4; while (z && !m[z - 1]) z--;
	dprintf(2, "QSEE last word in buffer that is not 0: %x, length %x\n", z * 4, dl);
	rec("req", id, s, sl); rec("in", id, m, dl);
	if (device() < 0) {
		memset(r, 0, rl);
	} else if (!allowed(id)) {
		dprintf(2, "QSEE command %u refused by us\n", id); ret = -1;
	} else {
		struct xfer x = { (uintptr_t)s, (uintptr_t)r, (uintptr_t)m, 0, sl, rl, DATA_LEN };
		static unsigned char service[SERVICE_LEN];
		if (getenv("FP_STORE")) { x.service = (uintptr_t)service; x.service_len = SERVICE_LEN; }
		while ((ret = ioctl(device(), FP_XFER, &x)) == 1) serve(x.service_id, service);
		dprintf(2, "QSEE command %u = %d errno %d service %x\n", id, ret, ret ? *__errno() : 0, x.service_id);
		rec("rsp", id, r, rl); rec("out", id, m, dl); dump(" answer", r, rl); dump(" buffer", (void *)m, 192);
	}
	munmap(m, DATA_LEN); return ret;
}
int QSEECom_set_bandwidth(struct handle *h, _Bool on) { return 0; }
