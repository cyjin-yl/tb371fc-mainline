/* SPDX-License-Identifier: GPL-2.0-only */
/* Reads the traces of npucap. Used by npucap-check and npu-replay. */
#ifndef TRACE_H
#define TRACE_H

#include <dirent.h>
#include <err.h>
#include <inttypes.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>

#define T_MAX_BUFS	1024
#define T_MAX_SNAPS	256
#define T_MAX_PATCHES	160

struct t_buf {
	uint64_t size, iova;
};

struct t_snap {
	uint32_t buf, pre, post;	/* blob ids, 0: not recorded */
};

/* a load or a run */
struct t_ev {
	bool exec, armed;
	uint32_t seq, e, net, flags, npatch, npatch_seen, nsnap;
	uint64_t iova;					/* load */
	uint32_t first, layers, prio, perf, fd_size;	/* load */
	uint32_t stats, async;				/* run */
	struct t_ev *load;				/* run: its network */
	bool unloaded;					/* load */
	union {
		uint32_t load[6];
		struct { uint64_t iova; uint32_t id; } exec;
	} patch[T_MAX_PATCHES];
	struct t_snap snap[T_MAX_SNAPS];
};

struct trace {
	char dir[512];
	int pid;
	struct t_buf buf[T_MAX_BUFS];			/* index is the id */
	struct t_ev *ev[256];
	int nev, nerr, nother, nprop;
};

static inline uint64_t t_get(const char *line, const char *key, bool *found)
{
	size_t n = strlen(key);
	const char *p = line;

	while ((p = strchr(p, ' '))) {
		p++;
		if (!strncmp(p, key, n) && p[n] == '=') {
			if (found)
				*found = true;
			return strtoull(p + n + 1, NULL, 16);
		}
	}
	if (found)
		*found = false;
	return 0;
}
#define G(key) t_get(line, key, NULL)

static inline struct t_ev *t_ev_get(struct trace *t, uint32_t seq)
{
	int i;

	for (i = 0; i < t->nev; i++)
		if (t->ev[i]->seq == seq)
			return t->ev[i];
	if (t->nev == 256)
		errx(1, "too many loads and runs in the trace");
	t->ev[t->nev] = calloc(1, sizeof(struct t_ev));
	if (!t->ev[t->nev])
		err(1, "trace");
	t->ev[t->nev]->seq = seq;
	return t->ev[t->nev++];
}

static inline struct trace *t_read(const char *dir, int pid)
{
	struct trace *t = calloc(1, sizeof(*t));
	char path[600], line[600];
	struct t_ev *ev;
	uint32_t i;
	int j;
	FILE *f;

	snprintf(t->dir, sizeof(t->dir), "%s", dir);
	t->pid = pid;
	snprintf(path, sizeof(path), "%s/trace-%d.txt", dir, pid);
	f = fopen(path, "r");
	if (!f)
		err(1, "%s", path);
	while (fgets(line, sizeof(line), f)) {
		char kind[16] = "";

		sscanf(line, "%15s", kind);
		if (!strcmp(kind, "err")) {
			printf("recorder: %s", line);
			t->nerr++;
		} else if (!strcmp(kind, "other")) {
			t->nother++;
		} else if (!strcmp(kind, "setprop") && !G("e")) {
			t->nprop++;
		} else if (!strcmp(kind, "mapbuf")) {
			i = G("buf");
			if (i >= T_MAX_BUFS)
				errx(1, "too many buffers in the trace");
			t->buf[i].size = G("size");
			t->buf[i].iova = G("iova");
		} else if (!strcmp(kind, "snap")) {
			uint32_t b = G("buf");

			ev = t_ev_get(t, G("seq"));
			for (i = 0; i < ev->nsnap && ev->snap[i].buf != b; i++)
				;
			if (i == T_MAX_SNAPS || b >= T_MAX_BUFS)
				errx(1, "too many buffers in the trace");
			if (i == ev->nsnap)
				ev->nsnap++;
			ev->snap[i].buf = b;
			*(G("post") ? &ev->snap[i].post : &ev->snap[i].pre) = G("blob");
		} else if (!strcmp(kind, "load") || !strcmp(kind, "exec")) {
			ev = t_ev_get(t, G("seq"));
			ev->exec = *kind == 'e';
			ev->e = G("e");
			ev->net = G("net");
			ev->flags = G("flags");
			ev->npatch = G("patches");
			ev->armed = G("armed");
			ev->iova = G("iova");
			ev->first = G("first");
			ev->layers = G("layers");
			ev->prio = G("prio");
			ev->perf = G("perf");
			ev->stats = G("stats");
			ev->async = G("async");
			for (j = 0; ev->exec && j < t->nev; j++)
				if (!t->ev[j]->exec && !t->ev[j]->e && !t->ev[j]->unloaded &&
				    t->ev[j]->net == ev->net)
					ev->load = t->ev[j];
		} else if (!strcmp(kind, "lpatch") || !strcmp(kind, "epatch")) {
			static const char *const k[] = { "value", "chunk", "isize", "vbits", "shift", "loc" };

			ev = t_ev_get(t, G("seq"));
			i = G("i");
			if (i >= T_MAX_PATCHES)
				errx(1, "bad patch index");
			ev->npatch_seen++;
			if (*kind == 'l') {
				for (j = 0; j < 6; j++)
					ev->patch[i].load[j] = G(k[j]);
			} else {
				ev->patch[i].exec.iova = G("iova");
				ev->patch[i].exec.id = G("id");
			}
		} else if (!strcmp(kind, "unload") && !G("e")) {
			for (j = 0; j < t->nev; j++)
				if (!t->ev[j]->exec && t->ev[j]->net == G("net"))
					t->ev[j]->unloaded = true;
		}
	}
	fclose(f);
	return t;
}

/* The one trace in dir that has loads; NULL if there is none */
static inline struct trace *t_open(const char *dir)
{
	struct trace *t, *found = NULL;
	struct dirent *e;
	DIR *d = opendir(dir);
	int pid;

	if (!d)
		err(1, "%s", dir);
	while ((e = readdir(d))) {
		if (sscanf(e->d_name, "trace-%d.txt", &pid) != 1)
			continue;
		t = t_read(dir, pid);
		if (!t->nev)
			continue;
		if (found)
			errx(1, "%s: more than one process used the NPU", dir);
		found = t;
	}
	closedir(d);
	return found;
}

static inline uint8_t *t_blob(const struct trace *t, uint32_t id, uint64_t size)
{
	uint8_t *p = malloc(size);
	char path[600];
	FILE *f;

	snprintf(path, sizeof(path), "%s/blob-%d-%u.bin", t->dir, t->pid, id);
	f = fopen(path, "rb");
	if (!f)
		err(1, "%s", path);
	if (!p || fread(p, 1, size, f) != size || fgetc(f) != EOF)
		errx(1, "%s: not %" PRIu64 " bytes", path, size);
	fclose(f);
	return p;
}

static inline bool t_is_patched(const struct trace *t, const struct t_ev *x, uint32_t buf)
{
	uint32_t i;

	for (i = 0; i < x->npatch; i++)
		if (x->patch[i].exec.iova == t->buf[buf].iova)
			return true;
	return false;
}

/* everything that a replay needs is there */
static inline bool t_complete(const struct t_ev *v)
{
	uint32_t i;

	if (!v->armed || !v->nsnap || v->npatch_seen != v->npatch)
		return false;
	for (i = 0; i < v->nsnap; i++)
		if (!v->snap[i].pre || !v->snap[i].post)
			return false;
	return true;
}
#endif
