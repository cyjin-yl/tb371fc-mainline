// SPDX-License-Identifier: GPL-2.0-only
/*
 * PID 1 of the QEMU guest: a thread that works like gnome-shell's main thread
 * (short bursts at 144 Hz, then a pause), two other apps and an RT thread, run
 * through a list of clamp settings. Prints one table row for each.
 *
 * The amounts of work are made up, and chosen so that the row without a clamp
 * looks like the tablet: about half of the time on little CPUs. The rows show where the scheduler puts the
 * threads and which clock they get; they do not predict frame rates.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <sched.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/mount.h>
#include <sys/reboot.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>
#include "clampsim.h"

#define CG "/sys/fs/cgroup/"
#define USER "user.slice/user-1000.slice/user@1000.service"
#define SHELL USER "/session.slice/shell.service"
#define APP USER "/app.slice/app.scope"
#define VBL 6944444LL
#define MS 1000000LL
#define TRANSITIONS 20

static int dev;
static unsigned int want_khz;

struct totals {
	unsigned long long little, big, prime, khz, slow, n;
};
static struct shared {
	volatile int run_others;
	struct totals rt, app;
} *sh;

static void put(const char *path, const char *val)
{
	int fd = open(path, O_WRONLY);

	if (fd < 0 || write(fd, val, strlen(val)) < 0)
		printf("FAILED: %s > %s: %s\n", val, path, strerror(errno));
	if (fd >= 0)
		close(fd);
}

static void get(const char *path, char *buf, int len)
{
	int fd = open(path, O_RDONLY), n = fd < 0 ? -1 : read(fd, buf, len - 1);

	buf[n > 0 ? n - (buf[n - 1] == '\n') : 0] = 0;
	if (fd >= 0)
		close(fd);
}

static long long now(void)
{
	struct timespec t;

	clock_gettime(CLOCK_MONOTONIC, &t);
	return t.tv_sec * 1000000000LL + t.tv_nsec;
}

static void sleep_until(long long t)
{
	struct timespec s = { t / 1000000000, t % 1000000000 };

	clock_nanosleep(CLOCK_MONOTONIC, TIMER_ABSTIME, &s, NULL);
}

static struct clampsim_work work(long long ns, struct totals *t)
{
	struct clampsim_work w = { .work_ns = ns, .want_khz = want_khz };

	if (ioctl(dev, CLAMPSIM_WORK, &w))
		perror("ioctl");
	t->little += w.little_ns;
	t->big += w.mid_ns + w.prime_ns;
	t->prime += w.prime_ns;
	t->khz += w.khz_ns;
	t->slow += w.slow_ns;
	t->n++;
	return w;
}

static void app(int n)
{
	long long t = now() + n * 3 * MS;

	put(CG APP "/cgroup.procs", "0");
	for (;;) {
		sleep_until(t += 12 * MS);
		if (sh->run_others)
			work(MS / 2, &sh->app);
	}
}

static void rt(void)
{
	struct sched_param p = { .sched_priority = 50 };
	long long t = now();

	if (sched_setscheduler(0, SCHED_FIFO, &p))
		perror("SCHED_FIFO");
	for (;;) {
		sleep_until(t += 4 * MS);
		if (sh->run_others)
			work(MS / 20, &sh->rt);
	}
}

static int cmp(const void *a, const void *b)
{
	long long x = *(long long *)a, y = *(long long *)b;

	return x < y ? 1 : x > y ? -1 : 0;
}

static double pct(unsigned long long a, unsigned long long b)
{
	return b ? 100.0 * a / b : 0;
}

/* One burst for each frame, for 220 ms, every 400 ms. */
static void measure(const char *name)
{
	static long long iv[4096], reach[4096];
	struct totals t = { 0 };
	int n = 0, late = 0, i, k, frame;
	long long start = now() + 50 * MS, sum = 0, low = 0;
	char idle[64], f[16];

	sh->rt = sh->app = (struct totals){ 0 };
	sh->run_others = 1;
	for (i = 0; i < TRANSITIONS; i++, start += 400 * MS) {
		long long flip = start, next;

		sleep_until(start);
		for (frame = 0; flip < start + 220 * MS; frame++) {
			struct clampsim_work w = work(frame == 0 ? 8 * MS :
						      frame % 8 == 0 ? 4 * MS : 12 * MS / 10, &t);

			reach[n] = w.reach_ns < 0 ? w.little_ns + w.mid_ns + w.prime_ns : w.reach_ns;
			late += reach[n] > MS;
			next = start + ((now() - start) / VBL + 1) * VBL;
			iv[n++] = next - flip;
			sum += next - flip;
			sleep_until(flip = next);
		}
	}
	sh->run_others = 0;
	sleep_until(now() + 300 * MS);
	idle[0] = 0;
	for (i = 0; i < 8; i += i ? 3 : 4) {
		char path[80];

		snprintf(path, sizeof(path), "/sys/devices/system/cpu/cpufreq/policy%d/scaling_cur_freq", i);
		get(path, f, sizeof(f));
		snprintf(idle + strlen(idle), sizeof(idle) - strlen(idle), "%s%d", i ? "/" : "",
			 atoi(f) / 1000);
	}
	qsort(iv, n, sizeof(*iv), cmp);
	qsort(reach, n, sizeof(*reach), cmp);
	k = (n + 99) / 100;
	for (i = 0; i < k; i++)
		low += iv[i];
	printf("| %s | %.0f %% | %.0f | %.0f %% | %d of %d | %.1f ms | %.0f %% | %.0f %% | %s | %.0f / %.0f |\n",
	       name, pct(t.little, t.little + t.big), 1.0 * t.khz / (t.little + t.big),
	       pct(t.slow, t.little + t.big), late, n, reach[0] / 1e6,
	       pct(sh->rt.prime, sh->rt.little + sh->rt.big),
	       pct(sh->app.little, sh->app.little + sh->app.big), idle,
	       1e9 * n / sum, 1e9 * k / low);
}

static void clamp(const char *parents, const char *session, const char *shell)
{
	put(CG "user.slice/cpu.uclamp.min", parents);
	put(CG "user.slice/user-1000.slice/cpu.uclamp.min", parents);
	put(CG USER "/cpu.uclamp.min", parents);
	put(CG USER "/session.slice/cpu.uclamp.min", session);
	put(CG SHELL "/cpu.uclamp.min", shell);
}

int main(void)
{
	static const char *const dirs[] = {
		"user.slice", "user.slice/user-1000.slice", USER,
		USER "/session.slice", USER "/app.slice", SHELL, APP,
	};
	const char *rt_default = "/proc/sys/kernel/sched_util_clamp_min_rt_default";
	char path[256], buf[64];
	unsigned int i;

	mkdir("/proc", 0755);
	mkdir("/sys", 0755);
	mkdir("/dev", 0755);
	mount("devtmpfs", "/dev", "devtmpfs", 0, NULL);
	i = open("/dev/console", O_RDWR);
	dup2(i, 0), dup2(i, 1), dup2(i, 2);
	setvbuf(stdout, NULL, _IOLBF, 0);
	mount("proc", "/proc", "proc", 0, NULL);
	mount("sysfs", "/sys", "sysfs", 0, NULL);
	mount("cgroup2", CG, "cgroup2", 0, NULL);

	put(CG "cgroup.subtree_control", "+cpu");
	for (i = 0; i < sizeof(dirs) / sizeof(*dirs); i++) {
		snprintf(path, sizeof(path), CG "%s", dirs[i]);
		if (mkdir(path, 0755))
			perror(path);
		if (i < 5) {
			strcat(path, "/cgroup.subtree_control");
			put(path, "+cpu");
		}
	}
	for (i = 0; i < 8; i++) {
		snprintf(path, sizeof(path), "/sys/devices/system/cpu/cpu%d/cpu_capacity", i);
		get(path, buf, sizeof(buf));
		printf("%s%s", i ? " " : "capacity ", buf);
	}
	get("/sys/devices/system/cpu/cpufreq/policy4/schedutil/rate_limit_us", buf, sizeof(buf));
	printf("; rate_limit_us %s", buf);
	get("/proc/sys/kernel/sched_energy_aware", buf, sizeof(buf));
	printf("; sched_energy_aware %s\n", buf);

	dev = open("/dev/clampsim", O_RDWR);
	want_khz = 2100000;
	sh = mmap(NULL, sizeof(*sh), PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
	for (i = 0; i < 2; i++)
		if (!fork())
			app(i);
	if (!fork())
		rt();
	if (!fork()) {
		put(CG SHELL "/cgroup.procs", "0");
		printf("| setting | shell on little CPUs | its mean MHz | its time below 2.1 GHz or on a little CPU "
		       "| bursts slow for over 1 ms | longest | RT on CPU7 | apps on little CPUs "
		       "| MHz left after a pause | model fps, mean / 1 %% low |\n");
		printf("| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |\n");
		measure("no clamp");
		clamp("0", "0", "75");
		measure("shell 75, all parents 0, RT default 1024");
		put(rt_default, "128");
		clamp("75", "0", "75");
		measure("shell 75, session.slice 0, RT default 128");
		clamp("75", "75", "0");
		measure("shell 0, RT default 128");
		clamp("75", "75", "50");
		measure("shell 50, RT default 128");
		clamp("75", "75", "60");
		measure("shell 60, RT default 128");
		clamp("75", "75", "75");
		measure("**shell 75, RT default 128**");
		put(rt_default, "1024");
		measure("shell 75, RT default 1024");
		printf("DONE\n");
		exit(0);
	}
	wait(NULL);
	reboot(RB_POWER_OFF);
	return 0;
}
