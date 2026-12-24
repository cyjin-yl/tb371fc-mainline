// SPDX-License-Identifier: AGPL-3.0-only
// Answers the file services of the secure-world program with files in /store.
// Layout learned from its questions: word 0 command, path in 256 bytes at 4.
#define SERVICE_LEN 524288
#define FP_DIR "/data/vendor_de/0/fpdata/"

/* the file in /store for a path of the program; 0 if it is not one of ours */
static int store_path(const unsigned char *p, char *out, int n)
{
	int len = strlen(FP_DIR), i;
	if (memcmp(p, FP_DIR, len)) return 0;
	for (i = len; i < 256 && p[i]; i++)
		if (!((p[i] | 32) >= 'a' && (p[i] | 32) <= 'z') && !(p[i] >= '0' && p[i] <= '9') && p[i] != '_' && p[i] != '.') return 0;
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

/* FP_ANSWER=N: where the contents start in the answer to a read */
static void serve(uint32_t id, unsigned char *b)
{
	uint32_t *w = (uint32_t *)b, cmd = w[0], at = w[0x104 / 4], len = w[0x108 / 4], more = w[0x10c / 4];
	const char *e = getenv("FP_ANSWER"); int data = e ? atoi(e) : 8;
	static unsigned char contents[SERVICE_LEN];
	int32_t ret = -1; char path[320];
	int ours = store_path(b + 4, path, sizeof(path));

	b[259] = 0;
	dprintf(2, "SERVICE %x command %x %s words %x %x %x\n", id, cmd, ours ? path : (char *)b + 4, at, len, more);
	if (id == 10 && cmd == 0x202) ret = ours && !access(path, 0) ? 3 : -1;	/* open; nothing uses the number */
	else if (id == 10 && cmd == 0x209) ret = 0;	/* close */
	else if (id == 0x7000 && ours && cmd == 0 && len <= SERVICE_LEN - 0x110) ret = store_read(path, at, contents, len);
	else if (id == 0x7000 && ours && cmd == 1 && !at && len <= SERVICE_LEN - 0x110) ret = store_write(path, b + 0x110, len) ? -1 : (int)len;
	else if (id == 0x7000 && ours && cmd == 2) ret = unlink(path);
	else dprintf(2, " not known\n");
	memset(b, 0, 0x110);
	w[0] = cmd; w[1] = ret;
	if (id == 10 && cmd == 0x21c) w[1] = 2;	/* errno */
	if (id == 0x7000 && cmd == 0 && ret > 0) {
		if (data >= 0) memcpy(b + data, contents, ret);
		else for (int i = -data; i + ret < 0x8000; i += ret) memcpy(b + i, contents, ret);	/* everywhere */
	}
	dprintf(2, " answered %d\n", ret);
}
