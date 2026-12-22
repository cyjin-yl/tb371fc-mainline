// SPDX-License-Identifier: GPL-2.0-only
/* First process of test/vm.sh: bad calls, then a recording, with and without trap mode. */
#include <fcntl.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mount.h>
#include <sys/reboot.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

static pid_t start(char *const argv[], const char *out, const char *dir, const char *trap, const char *raw)
{
	pid_t p = fork();

	if (p)
		return p;
	if (out)
		dup2(open(out, O_WRONLY | O_CREAT | O_TRUNC, 0600), 1);
	setenv("TOY_DIR", "/toy", 1);
	setenv("NNPROBE_LIB", "/libneuralnetworks.so", 1);
	if (raw)
		setenv("TOY_RAW", "1", 1);
	if (dir) {
		setenv("NPUCAP_DIR", dir, 1);
		setenv("NPUCAP_TRAP", trap, 1);
		setenv("LD_PRELOAD", "/npucap.so", 1);
	}
	execv(argv[0], argv);
	perror(argv[0]);
	_exit(99);
}

static int end(pid_t p)
{
	int s;

	waitpid(p, &s, 0);
	return WIFEXITED(s) ? WEXITSTATUS(s) : 128 + WTERMSIG(s);
}

static void cat(const char *path)
{
	char b[4096];
	int f = open(path, O_RDONLY), n;

	while (f >= 0 && (n = read(f, b, sizeof(b))) > 0)
		if (write(1, b, n) != n)
			break;
	close(f);
}

static int same(const char *a, const char *b)
{
	char x[4096] = "", y[4096] = "";
	int i = open(a, O_RDONLY), j = open(b, O_RDONLY);
	int r = read(i, x, 4095) > 0 && read(j, y, 4095) > 0 && !strcmp(x, y);

	/* the children print their next free fd number */
	close(i);
	close(j);
	return r;
}

int main(void)
{
	char *errs[] = { "/toy_hal", "errors", NULL }, *hal[] = { "/toy_hal", NULL };
	int t, r, bad = 0;
	pid_t p;

	mount("proc", "/proc", "proc", 0, NULL);
	mount("dev", "/dev", "devtmpfs", 0, NULL);
	dup2(open("/dev/console", O_RDWR), 0);
	dup2(0, 1);
	dup2(0, 2);
	setvbuf(stdout, NULL, _IONBF, 0);
	r = open("/fake_msm_npu.ko", O_RDONLY);
	if (syscall(SYS_finit_module, r, "", 0))
		perror("insmod");
	close(r);
	mkdir("/toy", 0700);
	mkfifo("/toy/req", 0600);
	mkfifo("/toy/resp", 0600);
	bad |= end(start(errs, "/plain", NULL, NULL, NULL));
	for (t = 0; t < 2; t++) {
		char dir[8] = "/a", arm[12], *trap = t ? "1" : "0", *raw = t ? "1" : NULL;
		char *probe[] = { "/nnprobe", "run", "-o", dir, NULL }, *check[] = { "/npucap-check", dir, NULL };

		dir[1] += t;
		mkdir(dir, 0700);
		if (t) {		/* without the filter: test 1 of run.sh */
			mkdir("/e", 0700);
			r = end(start(errs, "/hooked", "/e", trap, raw));
			r = r || !same("/plain", "/hooked");
			printf("TEST trap mode, bad calls look the same: %s\n", r ? "FAIL" : "ok");
			if (r)
				cat("/plain"), cat("/hooked");
			bad |= r;
		}
		snprintf(arm, sizeof(arm), "%s/arm", dir);
		close(open(arm, O_CREAT | O_WRONLY, 0600));
		p = start(hal, NULL, dir, trap, raw);
		r = end(start(probe, NULL, NULL, NULL, NULL));
		kill(p, SIGTERM);
		end(p);
		r |= end(start(check, NULL, NULL, NULL, NULL));
		printf("TEST trap=%s recording of a kernel device: %s\n", trap, r ? "FAIL" : "ok");
		bad |= r;
	}
	printf("TEST all: %s\n", bad ? "FAIL" : "ok");
	reboot(RB_AUTOBOOT);
	return 0;
}
