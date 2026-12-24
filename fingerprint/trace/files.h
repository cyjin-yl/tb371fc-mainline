// SPDX-License-Identifier: AGPL-3.0-only
// Answers the file services of the secure-world program with files in /store.
// Layout learned from its questions: word 0 command, path in 256 bytes at 4.
// Answer of 10: command, result. Of 0x7000: command, 0 or -1, count, contents.
#define SERVICE_LEN 524288
#define FP_DIR "/data/vendor_de/0/fpdata/"

/* the file in /store for a path of the program; 0 if it is not one of ours */
static int store_path(const unsigned char *p, char *out, int n)
{
	int len = strlen(FP_DIR), i;
	if (memcmp(p, FP_DIR, len)) return 0;
	for (i = len; i < 256 && p[i]; i++)
		if (!((p[i] | 32) >= 'a' && (p[i] | 32) <= 'z') && !(p[i] >= '0' && p[i] <= '9') && p[i] != '_' && p[i] != '-' && p[i] != '.') return 0;
	if (i == 256 || i == len || p[len] == '.') return 0;
	snprintf(out, n, "/store/%s", (const char *)p + len);
	return 1;
}

static int store_write(const char *path, const unsigned char *data, uint32_t len)
{
	char tmp[330];
	snprintf(tmp, sizeof(tmp), "%s.new", path);
	int fd = open(tmp, 01101, 0600);	/* O_WRONLY | O_CREAT | O_TRUNC */
	if (fd < 0) return -1;
	int ok = write(fd, data, len) == (long)len;
	close(fd);
	return ok && !rename(tmp, path) ? 0 : -1;
}

static int store_read(const char *path, uint32_t at, unsigned char *out, uint32_t len)
{
	int fd = open(path, 0);
	if (fd < 0) return -1;
	int n = lseek(fd, at, 0) == (long)at ? (int)read(fd, out, len) : -1;
	close(fd);
	return n;
}

static void serve(uint32_t id, unsigned char *b)
{
	uint32_t *w = (uint32_t *)b, cmd = w[0], at = w[0x104 / 4], len = w[0x108 / 4];
	static unsigned char contents[SERVICE_LEN];
	int32_t status = -1, count = 0; char path[320];
	int ours = store_path(b + 4, path, sizeof(path));

	b[259] = 0;
	dprintf(2, "SERVICE %x command %x", id, cmd);
	if (id == 10 && cmd == 0x209) {			/* close */
		status = 0;
	} else if (id == 10 && cmd == 0x21c) {		/* errno: no such file */
		status = 2;
	} else {
		dprintf(2, " %s at %x length %x", ours ? path : (char *)b + 4, at, len);
		if (id == 10 && cmd == 0x202)		/* open; the program does nothing with the number but close it */
			status = ours && !access(path, 0) ? 3 : -1;
		else if (id == 0x7000 && ours && cmd == 0 && len <= SERVICE_LEN - 12)
			count = store_read(path, at, contents, len), status = count < 0 ? -1 : 0;
		else if (id == 0x7000 && ours && cmd == 1 && !at && len <= SERVICE_LEN - 0x110)
			status = store_write(path, b + 0x110, len), count = status ? 0 : len;
		else if (id == 0x7000 && ours && cmd == 2)
			status = unlink(path);
		else
			dprintf(2, " not known");
	}
	memset(b, 0, 0x110);
	w[0] = cmd; w[1] = status;
	if (id == 0x7000 && count > 0) {
		w[2] = count;
		if (!cmd) memcpy(b + 12, contents, count);
	}
	dprintf(2, ": %d, %d\n", status, count);
}
