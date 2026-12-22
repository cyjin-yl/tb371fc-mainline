// SPDX-License-Identifier: GPL-2.0-only
/*
 * npucap-run -s SNAP [-e NAME=VALUE]... -- PROGRAM [ARG]...
 *
 * Start PROGRAM as the process it replaces was running: same user, groups,
 * capabilities, umask, oom score and environment, read from SNAP/status,
 * SNAP/environ and SNAP/oom_score_adj (copies of the files in /proc/PID).
 * The SELinux domain stays that of the caller. That is on purpose: there is no
 * domain change, so the dynamic linker does not drop LD_PRELOAD.
 */
#define _GNU_SOURCE
#include <err.h>
#include <fcntl.h>
#include <grp.h>
#include <linux/capability.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/prctl.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <unistd.h>

static char *slurp(const char *dir, const char *name, size_t *len)
{
	static char path[600];
	char *p = calloc(1, 65537);
	FILE *f;

	snprintf(path, sizeof(path), "%s/%s", dir, name);
	f = fopen(path, "r");
	if (!f || !p)
		err(1, "%s", path);
	*len = fread(p, 1, 65536, f);
	fclose(f);
	return p;
}

static const char *field(const char *status, const char *name)
{
	const char *p = strstr(status, name);

	if (!p || (p != status && p[-1] != '\n'))
		errx(1, "no %s in status", name);
	return p + strlen(name);
}

int main(int argc, char **argv)
{
	const char *snap = NULL, *p;
	char *status, *env, *e, *oom, *q;
	struct __user_cap_header_struct h = { .version = _LINUX_CAPABILITY_VERSION_3 };
	struct __user_cap_data_struct d[2];
	gid_t groups[256];
	size_t n, envn;
	uint64_t caps, bnd;
	int opt, ng = 0, i, fd, um;
	unsigned int uid, gid;

	while ((opt = getopt(argc, argv, "+s:e:")) != -1)
		if (opt == 's')
			snap = optarg;
		else if (opt != 'e')
			return 64;
	if (!snap || optind >= argc)
		errx(64, "usage: %s -s SNAP [-e NAME=VALUE]... -- PROGRAM [ARG]...", argv[0]);

	status = slurp(snap, "status", &n);
	env = slurp(snap, "environ", &envn);
	oom = slurp(snap, "oom_score_adj", &n);
	uid = strtoul(field(status, "Uid:"), NULL, 10);
	gid = strtoul(field(status, "Gid:"), NULL, 10);
	caps = strtoull(field(status, "CapEff:"), NULL, 16);
	bnd = strtoull(field(status, "CapBnd:"), NULL, 16);
	um = strtoul(field(status, "Umask:"), NULL, 8);
	for (p = field(status, "Groups:"); ng < 256; p = q) {
		while (*p == ' ' || *p == '\t')
			p++;
		if (*p < '0' || *p > '9')
			break;
		groups[ng++] = strtoul(p, &q, 10);
	}

	fd = open("/proc/self/oom_score_adj", O_WRONLY | O_CLOEXEC);
	if (fd < 0 || write(fd, oom, n) < 0)
		warn("oom_score_adj");
	close(fd);
	setsid();
	umask(um);
	if (chdir("/"))
		err(1, "/");
	if (setgroups(ng, groups))
		err(1, "setgroups");
	for (i = 0; i < 64; i++)
		if (!(bnd >> i & 1) && prctl(PR_CAPBSET_READ, i, 0, 0, 0) == 1 &&
		    prctl(PR_CAPBSET_DROP, i, 0, 0, 0))
			err(1, "bounding set");
	if (prctl(PR_SET_KEEPCAPS, 1, 0, 0, 0) || setresgid(gid, gid, gid) || setresuid(uid, uid, uid))
		err(1, "user %u group %u", uid, gid);
	if (uid) {
		for (i = 0; i < 2; i++)
			d[i].effective = d[i].permitted = d[i].inheritable = caps >> 32 * i;
		if (syscall(SYS_capset, &h, d))
			err(1, "capset");
		for (i = 0; i < 64; i++)
			if ((caps >> i & 1) && prctl(PR_CAP_AMBIENT, PR_CAP_AMBIENT_RAISE, i, 0, 0))
				err(1, "ambient capability %d", i);
	}

	clearenv();
	for (e = env; e < env + envn; e += strlen(e) + 1)
		if (strchr(e, '='))
			putenv(e);
	optind = 1;
	while ((opt = getopt(argc, argv, "+s:e:")) != -1)
		if (opt == 'e')
			putenv(optarg);
	fd = open("/dev/null", O_RDONLY);
	dup2(fd, 0);
	if (fd > 0)
		close(fd);
	execv(argv[optind], argv + optind);
	err(1, "%s", argv[optind]);
}
