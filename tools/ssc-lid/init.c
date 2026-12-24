/* SPDX-License-Identifier: AGPL-3.0-only */
/*
 * The only program in the test kernel: a sensor hub with a hall sensor, on the same QRTR
 * node as the driver. It checks what the driver asks and what the lid switch then says.
 */
#include <linux/input.h>
#include <linux/qrtr.h>
#include <poll.h>

#define DEV "/sys/bus/platform/devices/cover-switch"
#define DRV "/sys/bus/platform/drivers/qcom-ssc-lid/"
#define QIPCRTR 42

#define LOOKUP 0xababababababababULL
#define HALL 0x1234567890abcdefULL

static struct sockaddr_qrtr client;
static unsigned char msg[512];
static int failed, event_fd;

static void check(const char *what, int good)
{
	printf("%s: %s\n", good ? "good" : "BAD ", what);
	failed |= !good;
}

/* Starts the service, as the DSP does; closing the socket is its crash. */
static int start_hub(void)
{
	struct qrtr_ctrl_pkt p = { .cmd = QRTR_TYPE_NEW_SERVER, .server = { .service = 400, .instance = 1 } };
	struct sockaddr_qrtr a = { .sq_family = QIPCRTR };
	unsigned int n = sizeof(a);
	int s = __nolibc_syscall3(__NR_socket, QIPCRTR, 2, 0);

	__nolibc_syscall3(__NR_getsockname, s, &a, &n);
	p.server.node = a.sq_node;
	a.sq_port = 0;
	__nolibc_syscall3(__NR_bind, s, &a, sizeof(a));
	__nolibc_syscall3(__NR_getsockname, s, &a, &n);
	p.server.port = a.sq_port;
	a.sq_port = QRTR_PORT_CTRL;
	if (__nolibc_syscall6(__NR_sendto, s, &p, sizeof(p), 0, &a, sizeof(a)) != sizeof(p))
		printf("cannot announce the service\n");
	return s;
}

/* The next request of the driver, or 0 if there is none in time */
static int request(int s, int ms)
{
	struct pollfd p = { .fd = s, .events = POLLIN };
	struct sockaddr_qrtr from;
	unsigned int n = sizeof(from);
	int len;

	while (poll(&p, 1, ms) == 1) {
		len = __nolibc_syscall6(__NR_recvfrom, s, msg, sizeof(msg), 0, &from, &n);
		if (len < 0 || from.sq_port == QRTR_PORT_CTRL)
			continue;
		client = from;
		return len;
	}
	return 0;
}

static void answer(int s, const void *data, int len)
{
	if (__nolibc_syscall6(__NR_sendto, s, data, len, 0, &client, sizeof(client)) < 0)
		printf("nobody there to answer\n");
}

static void respond(int s, int error)
{
	unsigned char r[] = { 2, msg[1], msg[2], 0x20, 0, 7, 0, 2, 4, 0, !!error, 0, error, 0 };

	answer(s, r, sizeof(r));
}

static void event(int s, unsigned long long id, int msg_id, const void *payload, int len)
{
	unsigned char b[256] = { 4, 0, 0, 0x22, 0, 54 + len, 0, 1, 8, 0, 9, 0, 0, 0, 0, 0, 0, 0,
				 2, 40 + len, 0, 38 + len, 0, 0x0a, 18, 0x09 };

	memcpy(b + 26, &id, 8);
	b[34] = 0x11;
	memcpy(b + 35, &id, 8);
	b[43] = 0x12;
	b[44] = 16 + len;
	b[45] = 0x0d;
	memcpy(b + 46, &msg_id, 4);
	b[50] = 0x11;
	b[59] = 0x1a;
	b[60] = len;
	memcpy(b + 61, payload, len);
	answer(s, b, 61 + len);
}

static void list(int s, int with_sensor)
{
	unsigned long long id = HALL;
	unsigned char b[26] = { 0x0a, 4, 'h', 'a', 'l', 'l', 0x12, 18, 0x09 };

	memcpy(b + 9, &id, 8);
	b[17] = 0x11;
	memcpy(b + 18, &id, 8);
	event(s, LOOKUP, 768, b, with_sensor ? 26 : 6);
}

static void hall(int s, int near, int status)
{
	unsigned char b[] = { 0x08, near, 0x10, status };

	event(s, HALL, 770, b, sizeof(b));
	usleep(200000);
}

/* QMI header 7, TLV and length 5, then the request; its message number is at 20. */
static int is_find(int len)
{
	return len == 61 && msg[3] == 0x20 && msg[12 + 21] == 0 && msg[12 + 22] == 2 &&
	       !memcmp(msg + 12 + 35, "\x0a\x04hall", 6);
}

static int is_enable(int len)
{
	unsigned long long id = HALL;

	return len == 51 && msg[3] == 0x20 && msg[12 + 21] == 2 && msg[12 + 22] == 2 &&
	       !memcmp(msg + 12 + 3, &id, 8);
}

static int lid(void)
{
	unsigned char sw[2] = { 0xff };

	ioctl(event_fd, _IOR('E', 0x1b, unsigned char[2]), sw);
	return sw[0];
}

static int wakeups(void)
{
	char b[16] = "";
	int f = open(DEV "/power/wakeup_count", O_RDONLY);

	read(f, b, 15);
	close(f);
	return atoi(b);
}

static void put(const char *file, const char *text)
{
	int f = open(file, O_WRONLY);

	if (f < 0 || write(f, text, strlen(text)) < 0)
		printf("cannot write %s\n", file);
	close(f);
}

int main(void)
{
	int s, n;

	mkdir("/dev", 0755);
	mkdir("/sys", 0755);
	mount("d", "/dev", "devtmpfs", 0, 0);
	mount("s", "/sys", "sysfs", 0, 0);
	event_fd = open("/dev/input/event0", O_RDONLY);
	check("the switch exists before the hub, open", event_fd >= 0 && lid() == 0);

	s = start_hub();
	check("asks for the hall sensor", is_find(request(s, 3000)));
	respond(s, 0);
	list(s, 0);
	check("waits while the hub has none", !request(s, 2000));
	check("asks again", is_find(request(s, 6000)));
	respond(s, 0);
	list(s, 1);
	check("enables the sensor", is_enable(request(s, 3000)));
	respond(s, 0);

	n = wakeups();
	hall(s, 1, 0);
	check("ignores an unreliable state", lid() == 0);
	hall(s, 1, 3);
	check("near is closed, no wakeup", lid() == 1 && wakeups() == n);
	hall(s, 0, 3);
	check("far is open, one wakeup", lid() == 0 && wakeups() == n + 1);
	hall(s, 1, 3);
	answer(s, "\4\0\0\x22\0\xff\0\2", 8);
	usleep(200000);
	check("a damaged message changes nothing", lid() == 1);
	check("then nothing more is asked", !request(s, 12000));

	close(s);
	usleep(500000);
	check("the DSP stops: open, no wakeup", lid() == 0 && wakeups() == n + 1);
	s = start_hub();
	check("it is back: asks for the sensor", is_find(request(s, 3000)));
	respond(s, 0);
	list(s, 1);
	check("enables it", is_enable(request(s, 3000)));
	respond(s, 3);
	check("refused: asks for the sensor again", is_find(request(s, 7000)));
	respond(s, 0);
	list(s, 1);
	check("enables it again", is_enable(request(s, 3000)));
	respond(s, 0);
	hall(s, 1, 3);
	check("works as before", lid() == 1);

	close(event_fd);
	for (n = 0; n < 5; n++) {
		put(DRV "unbind", "cover-switch");
		put(DRV "bind", "cover-switch");
		if (!is_find(request(s, 3000)))
			break;
	}
	check("unbound and bound five times", n == 5);

	printf("ALL-DONE, %s\n", failed ? "FAILED" : "passed");
	reboot(RB_POWER_OFF);
	return 0;
}
