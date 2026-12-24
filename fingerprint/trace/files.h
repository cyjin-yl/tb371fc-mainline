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

static void serve(uint32_t id, unsigned char *b)
{
	uint32_t *w = (uint32_t *)b, cmd = w[0], len = w[0x108 / 4];
	int32_t ret = -1; char path[320];
	int ours = store_path(b + 4, path, sizeof(path));

	b[259] = 0;
	dprintf(2, "SERVICE %x command %x %s words %x %x %x\n", id, cmd, ours ? path : (char *)b + 4, w[0x104 / 4], len, w[0x10c / 4]);
	if (ours && id == 0x7000 && cmd == 1 && len <= SERVICE_LEN - 0x110) ret = store_write(path, b + 0x110, len);
	else if (ours && id == 10 && cmd == 0x202) ret = access(path, 0);
	else dprintf(2, " not known\n");
	memset(b, 0, 0x110);
	w[0] = cmd; w[1] = ret;
	dprintf(2, " answered %d\n", ret);
}
