// SPDX-License-Identifier: GPL-2.0-only
/*
 * npucap-check DIR         is the recording complete, and what does a replay need?
 * npucap-check DIR DIR2    also: which words of the network moved with the buffers?
 *
 * DIR holds one trace of npucap and, from nnprobe -o, in-N.bin and out-N.bin.
 * Exit status 0: the recording is good enough to leave Android.
 */
#include "trace.h"

static void *find(const uint8_t *h, size_t hn, const uint8_t *n, size_t nn)
{
	size_t i;

	for (i = 0; nn && i + nn <= hn; i++)
		if (h[i] == n[0] && !memcmp(h + i, n, nn))
			return (void *)(h + i);
	return NULL;
}

/* do the test data appear in this buffer as they are? */
static int find_known(const struct trace *t, const char *what, const uint8_t *p, size_t size)
{
	char path[600];
	uint8_t *k;
	struct stat st;
	FILE *f;
	void *at;
	int i, hit = 0;

	for (i = 1; i < 10; i++) {
		snprintf(path, sizeof(path), "%s/%s-%d.bin", t->dir, what, i);
		f = fopen(path, "rb");
		if (!f)
			continue;
		k = NULL;
		if (!fstat(fileno(f), &st) && (k = malloc(st.st_size)) &&
		    fread(k, 1, st.st_size, f) == (size_t)st.st_size &&
		    (at = find(p, size, k, st.st_size))) {
			printf("    holds %s-%d.bin at offset 0x%zx\n", what, i,
			       (size_t)((uint8_t *)at - p));
			hit = i;
		}
		free(k);
		fclose(f);
	}
	return hit;
}

/*
 * The driver wants all recorded addresses at 2^N or above, and picks its own ones for
 * the same buffers below that. It rounds each up to a power of two. All buffers of the
 * trace count, a single run needs fewer.
 */
static void replay_limit(const struct trace *t)
{
	uint64_t min = UINT64_MAX, max = 0, sum = 0, r;
	int i, n = 31;

	for (i = 0; i < T_MAX_BUFS; i++) {
		if (!t->buf[i].size)
			continue;
		if (t->buf[i].iova < min)
			min = t->buf[i].iova;
		if (t->buf[i].iova + t->buf[i].size > max)
			max = t->buf[i].iova + t->buf[i].size;
		for (r = 4096; r < t->buf[i].size; r *= 2)
			;
		sum += r;
	}
	if (!sum)
		return;
	while (n >= 24 && min < 1ull << n)
		n--;
	printf("lowest buffer address %#" PRIx64 ": ", min);
	if (max > 1ull << 32)
		printf("but the highest ends at %#" PRIx64 ", above 4 GiB, no replay with this driver\n", max);
	else if (n < 24)
		printf("too low for a replay with this driver\n");
	else
		printf("for a replay load the driver with debug_map_at=%d%s\n", n,
		       sum >= 1ull << n ? " (its own addresses may not fit below that)" : "");
}

/* the stock driver takes buffer starts only, and so does ours. If not, say it now. */
static void starts_at_buffer(const struct trace *t, const struct t_ev *v, uint64_t iova)
{
	uint32_t j;

	for (j = 0; j < v->nsnap; j++)
		if (t->buf[v->snap[j].buf].iova == iova)
			return;
	printf("  note: no buffer starts at %#" PRIx64 ", npu-replay cannot do that yet\n", iova);
}

static int check(struct trace *t)
{
	int i, loads = 0, runs = 0, bad = 0, known = 0, differ = 0;
	uint8_t *first_out = NULL;
	uint64_t first_size = 0;
	uint32_t j;

	for (i = 0; i < t->nev; i++) {
		struct t_ev *v = t->ev[i];
		bool ok = !v->e && t_complete(v);

		if (!v->exec) {
			printf("load %u: %s, network %#x at %#" PRIx64 ", first block %u bytes, %u layers, %u patches, flags %#x, priority %u, perf mode %u\n",
			       v->seq, ok ? "complete" : v->e ? "failed" : "incomplete", v->net, v->iova,
			       v->first, v->layers, v->npatch, v->flags, v->prio, v->perf);
			for (j = 0; j < v->nsnap; j++)
				printf("  buffer %u: %#" PRIx64 " size %#" PRIx64 "%s%s\n", v->snap[j].buf,
				       t->buf[v->snap[j].buf].iova, t->buf[v->snap[j].buf].size,
				       t->buf[v->snap[j].buf].iova == v->iova ? " (network)" : "",
				       v->snap[j].pre != v->snap[j].post ? " (written by the load)" : "");
			starts_at_buffer(t, v, v->iova);
			loads += ok;
			bad += !ok;
			continue;
		}
		printf("run %u: %s, network %#x, %u patches, flags %#x, stats %u\n", v->seq,
		       ok ? "complete" : v->e ? "failed" : "incomplete", v->net, v->npatch, v->flags, v->stats);
		if (v->async)
			printf("  note: asynchronous was asked for, the public stock driver ignores that\n");
		for (j = 0; j < v->npatch_seen && j < T_MAX_PATCHES; j++)
			starts_at_buffer(t, v, v->patch[j].exec.iova);
		if (!v->load) {
			printf("  its load is not in the trace\n");
			ok = false;
		}
		bad += !ok;
		if (!ok)
			continue;
		runs++;
		for (j = 0; j < v->nsnap; j++) {
			struct t_buf *b = &t->buf[v->snap[j].buf];
			bool patched = t_is_patched(t, v, v->snap[j].buf);
			uint8_t *pre = t_blob(t, v->snap[j].pre, b->size);
			uint8_t *post = t_blob(t, v->snap[j].post, b->size);
			uint64_t k, n = 0, lo = 0, hi = 0;

			for (k = 0; k < b->size; k++)
				if (pre[k] != post[k]) {
					lo = n++ ? lo : k;
					hi = k;
				}
			if (patched || n) {
				printf("  buffer %u: %#" PRIx64 " size %#" PRIx64 "%s", v->snap[j].buf,
				       b->iova, b->size, patched ? " (patched)" : "");
				if (n)
					printf(", NPU changed %" PRIu64 " bytes in 0x%" PRIx64 "-0x%" PRIx64,
					       n, lo, hi);
				putchar('\n');
			}
			if (patched && n) {
				find_known(t, "out", post, b->size);
				if (first_out && (first_size != b->size || memcmp(first_out, post, b->size)))
					differ = 1;
				if (!first_out) {
					first_out = post;
					first_size = b->size;
					post = NULL;
				}
			}
			if (patched && find_known(t, "in", pre, b->size))
				known = 1;
			free(pre);
			free(post);
		}
	}
	printf("%d loads and %d runs complete, %d not, %d recorder errors, %d unknown ioctls\n", loads,
	       runs, bad, t->nerr, t->nother);
	replay_limit(t);
	if (t->nprop)
		printf("note: %d properties were set (setprop in the trace), a replay does not set them\n", t->nprop);
	if (!known)
		printf("note: no run input holds the test data as they are (another layout, or not our network)\n");
	if (!differ)
		printf("note: no two different outputs\n");
	return loads && runs >= 2 && !bad && !t->nerr && differ;
}

static struct t_ev *last_net(struct trace *t)
{
	struct t_ev *l = NULL;
	int i;

	for (i = 0; i < t->nev; i++)
		if (t->ev[i]->exec && t->ev[i]->load && t_complete(t->ev[i]->load))
			l = t->ev[i]->load;
	return l;
}

static uint8_t *net_blob(struct trace *t, struct t_ev *l, uint64_t *size)
{
	uint32_t j;

	for (j = 0; j < l->nsnap; j++)
		if (t->buf[l->snap[j].buf].iova == l->iova) {
			*size = t->buf[l->snap[j].buf].size;
			return t_blob(t, l->snap[j].pre, *size);
		}
	return NULL;
}

/* offset of v in a buffer of this load, or -1 */
static int64_t in_buf(struct trace *t, struct t_ev *l, uint32_t v)
{
	uint32_t j;

	for (j = 0; j < l->nsnap; j++) {
		struct t_buf *b = &t->buf[l->snap[j].buf];

		if (v >= b->iova && v - b->iova < b->size)
			return v - b->iova;
	}
	return -1;
}

static void compare(struct trace *a, struct trace *b)
{
	struct t_ev *la = last_net(a), *lb = last_net(b);
	uint64_t sa = 0, sb = 0, i, moved = 0, other = 0;
	uint8_t *pa, *pb;

	if (!la || !lb || !(pa = net_blob(a, la, &sa)) || !(pb = net_blob(b, lb, &sb)) || sa != sb) {
		printf("compare: no two networks of the same size\n");
		return;
	}
	for (i = 0; i + 4 <= sa; i += 4) {
		uint32_t x, y;
		int64_t ox, oy;

		memcpy(&x, pa + i, 4);
		memcpy(&y, pb + i, 4);
		if (x == y)
			continue;
		ox = in_buf(a, la, x);
		oy = in_buf(b, lb, y);
		if (ox >= 0 && ox == oy) {
			if (moved++ < 32)
				printf("  address at 0x%" PRIx64 ": %#x -> %#x\n", i, x, y);
		} else if (other++ < 32) {
			printf("  other at 0x%" PRIx64 ": %#x -> %#x\n", i, x, y);
		}
	}
	printf("compare: network at %#" PRIx64 " and %#" PRIx64 ", %" PRIu64 " words are addresses that moved, %" PRIu64 " other words differ\n",
	       la->iova, lb->iova, moved, other);
}

int main(int argc, char **argv)
{
	struct trace *t[2] = { 0 };
	int i, ok = 1;

	if (argc < 2 || argc > 3)
		errx(64, "usage: %s DIR [DIR2]", argv[0]);
	for (i = 0; i < argc - 1; i++) {
		printf("== %s\n", argv[i + 1]);
		t[i] = t_open(argv[i + 1]);
		if (!t[i])
			printf("no load and no run in the trace\n");
		ok &= t[i] && check(t[i]);
	}
	if (t[0] && t[1])
		compare(t[0], t[1]);
	printf("%s\n", ok ? "PASS: complete recording" : "FAIL: not enough for a replay");
	return !ok;
}
