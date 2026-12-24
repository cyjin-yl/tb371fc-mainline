/* SPDX-License-Identifier: AGPL-3.0-only */
/* The only program in the test kernel: crash the DSP while clients use it in every way. */
#include <misc/fastrpc.h>

#define SC(m, i, o) ((m) << 24 | (i) << 16 | (o) << 8)
#define NODE "/dev/fastrpc-sdsp"
#define HOST "/sys/devices/platform/frtest/"
#define ANSWERED 5
#define NEVER_ANSWERED 3	/* frtest.c */

static char in[16384], out[16384];

static void crash(void)
{
	int f = open(HOST "crash", O_WRONLY);

	if (f < 0 || write(f, "1", 1) < 0)
		printf("cannot crash the DSP\n");
	close(f);
}

static void check(void)
{
	char b[64];
	int f = open(HOST "check", O_RDONLY), n = read(f, b, 63);

	close(f);
	b[n > 0 ? n : 0] = 0;
	printf("freed pages in the no-map region: %s", b);
}

static int invoke(int fd, int handle)
{
	struct fastrpc_invoke_args a[2] = {
		{ (unsigned long)in, sizeof(in), -1, 0 }, { (unsigned long)out, sizeof(out), -1, 0 },
	};
	struct fastrpc_invoke v = { handle, SC(2, 1, 1), (unsigned long)a };

	return ioctl(fd, FASTRPC_IOCTL_INVOKE, &v) ? -errno : 0;
}

/* One crash with calls waiting and running, a buffer of the DSP, and from round 2 a shared one */
static void round_of(int r)
{
	struct fastrpc_req_mmap m = { .fd = -1, .flags = 0x1000, .size = 65536 };
	struct fastrpc_alloc_dma_buf d = { .fd = -1, .size = 32768 }, small = { .size = 4096 };
	struct fastrpc_mem_map mm = { .length = 32768 };
	char *p = MAP_FAILED;
	int i, st, e, n, late[3], fd = open(NODE, O_RDWR);
	pid_t kids[4];

	e = ioctl(fd, FASTRPC_IOCTL_INIT_ATTACH_SNS, 0);
	printf("== round %d: attach %d, mmap %d\n", r, e, ioctl(fd, FASTRPC_IOCTL_MMAP, &m));
	if (r >= 2) {
		e = ioctl(fd, FASTRPC_IOCTL_ALLOC_DMA_BUFF, &d);
		p = mmap(0, d.size, PROT_READ | PROT_WRITE, MAP_SHARED, d.fd, 0);
		if (p != MAP_FAILED)
			memset(p, 0x5a, d.size);
		mm.fd = d.fd;
		printf("shared buffer %d, mapped for the DSP %d\n", e, ioctl(fd, FASTRPC_IOCTL_MEM_MAP, &mm));
	}
	for (i = 0; i < 4; i++) {
		kids[i] = fork();
		if (kids[i])
			continue;
		for (n = 0; !(e = invoke(fd, i < 2 ? NEVER_ANSWERED : ANSWERED)); n++)
			;
		printf("%d calls, then %d\n", n, e);
		exit(0);
	}
	usleep(300000);
	if (r & 1) {
		kill(kids[0], SIGTERM);
		usleep(50000);
	}
	crash();
	for (i = 0; i < 4; i++)
		waitpid(kids[i], &st, 0);
	late[0] = invoke(fd, ANSWERED);
	late[1] = ioctl(fd, FASTRPC_IOCTL_MMAP, &m);
	late[2] = ioctl(fd, FASTRPC_IOCTL_ALLOC_DMA_BUFF, &small);
	printf("after the crash: call %d, mmap %d, shared buffer %d\n", late[0], late[1], late[2]);
	if (p != MAP_FAILED) {
		for (i = 0; i < 32768 && p[i] == 0x5a; i++)
			;
		printf("shared buffer: %s\n", i == 32768 ? "intact" : "CHANGED");
		munmap(p, 32768);
	}
	if (r & 1)
		close(fd);
	if (d.fd >= 0)
		close(d.fd);
	if (!(r & 1))
		close(fd);
	usleep(200000);
	check();
}

/* Clients that come and go while the DSP crashes again and again */
static void churn(int r)
{
	pid_t kids[4];
	int i, n, st;

	for (i = 0; i < 4; i++) {
		kids[i] = fork();
		if (kids[i])
			continue;
		for (n = 0; n < 150; n++) {
			struct fastrpc_req_mmap m = { .fd = -1, .flags = 0x1000, .size = 65536 };
			struct fastrpc_alloc_dma_buf d = { .fd = -1, .size = 32768 };
			struct fastrpc_mem_map mm = { .length = 32768 };
			int fd = open(NODE, O_RDWR);

			if (fd < 0) {
				usleep(1000);
				continue;
			}
			ioctl(fd, FASTRPC_IOCTL_INIT_ATTACH_SNS, 0);
			ioctl(fd, FASTRPC_IOCTL_MMAP, &m);
			if (!ioctl(fd, FASTRPC_IOCTL_ALLOC_DMA_BUFF, &d)) {
				mm.fd = d.fd;
				ioctl(fd, FASTRPC_IOCTL_MEM_MAP, &mm);
			}
			invoke(fd, ANSWERED);
			if (n & 1)
				close(fd);
			if (d.fd >= 0)
				close(d.fd);
			if (!(n & 1))
				close(fd);
		}
		exit(0);
	}
	for (i = 0; i < 6; i++) {
		usleep(20000 + r * 1500);
		crash();
	}
	for (i = 0; i < 4; i++)
		waitpid(kids[i], &st, 0);
}

int main(void)
{
	int r, i;

	mkdir("/sys", 0755);
	mkdir("/dev", 0755);
	mount("sys", "/sys", "sysfs", 0, 0);
	mount("dev", "/dev", "devtmpfs", 0, 0);
	i = open("/dev/console", O_RDWR);
	dup2(i, 0);
	dup2(i, 1);
	dup2(i, 2);
	for (r = 0; r < 6; r++)
		round_of(r);
	for (r = 0; r < 25; r++)
		churn(r);
	usleep(300000);
	check();
	printf("ALL-DONE\n");
	reboot(RB_POWER_OFF);
	return 0;
}
