// SPDX-License-Identifier: GPL-2.0-only
/*
 * npu-replay [-n] [-r RUN] [-b N] [-d NODE] DIR: run a recording of npucap on the
 * Linux accel driver.
 *   -n      stop before the load: place and fill the buffers only. Does not start the NPU
 *   -r RUN  only this run, the number that npucap-check prints
 *   -b N    speed: load once, one full check, N timed runs, another full check. Of the
 *           timed runs only some bytes are checked, spread over the output, so that the
 *           NPU does not go idle in between. The time is from the submit call to the
 *           return of the wait call.
 *
 * For every recorded run: put all buffers at their recorded NPU addresses with
 * their recorded contents, load the network, run it, compare every byte.
 *
 * Proof that the NPU did the work: before the run, each byte that the recorded run
 * changed in an input or output buffer is set to the complement of the value it
 * must get. If nothing is written there, every one of these bytes is wrong.
 *
 * Only wrong data lets the next run start. After any other failure the program ends,
 * so that a network that upset the NPU is not started again.
 */
#include <errno.h>
#include <fcntl.h>
#include <linux/sync_file.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <time.h>
#include <unistd.h>

#include "qcom_npu_accel.h"
#include "qcom_npu_debug.h"
#include "trace.h"

struct bo {
	uint32_t handle, buf;
	uint64_t size, iova;
	volatile uint8_t *map;
};

#define SAMPLES 4096
struct sample {
	volatile uint8_t *at;
	uint8_t want;
};

static int fd;
static bool dry;
static long bench;
static uint64_t run_ns;		/* time of the last run */

static int xioctl(unsigned long req, void *arg)
{
	int r;

	do
		r = ioctl(fd, req, arg);
	while (r && errno == EINTR);
	return r ? -errno : 0;
}

static uint64_t now_ns(void)
{
	struct timespec ts;

	clock_gettime(CLOCK_MONOTONIC, &ts);
	return ts.tv_sec * 1000000000ull + ts.tv_nsec;
}

static struct bo *bo_at(struct bo *b, int n, uint64_t iova)
{
	int i;

	for (i = 0; i < n; i++)
		if (b[i].iova == iova)
			return &b[i];
	return NULL;
}

/* write only what is different: the network must not be touched while it is loaded */
static uint64_t fill(struct bo *b, const uint8_t *p)
{
	uint64_t i, n = 0;

	for (i = 0; i < b->size; i++)
		if (b->map[i] != p[i]) {
			b->map[i] = p[i];
			n++;
		}
	return n;
}

/* what the CPU and the firmware left alone between the load and the run on Android */
static bool untouched(const struct t_ev *l, const struct t_snap *s)
{
	uint32_t i;

	for (i = 0; i < l->nsnap; i++)
		if (l->snap[i].buf == s->buf)
			return l->snap[i].post == s->pre;
	return false;
}

static int bo_make(struct bo *b, const struct trace *t, uint32_t buf)
{
	struct drm_qcom_npu_bo_create c = { .size = t->buf[buf].size };
	struct drm_qcom_npu_debug_map_at at = { .iova = t->buf[buf].iova };
	struct drm_qcom_npu_bo_info i = { 0 };
	int r;

	*b = (struct bo){ .buf = buf, .size = c.size, .iova = at.iova };
	r = xioctl(DRM_IOCTL_QCOM_NPU_BO_CREATE, &c);
	if (r) {
		printf("cannot allocate %#" PRIx64 " bytes: %s\n", b->size, strerror(-r));
		return -1;
	}
	b->handle = at.handle = i.handle = c.handle;
	r = xioctl(DRM_IOCTL_QCOM_NPU_DEBUG_MAP_AT, &at);
	if (r) {
		printf("cannot map buffer %u at %#" PRIx64 ": %s%s\n", buf, b->iova, strerror(-r),
		       r == -EPERM ? " (not root, or the driver was loaded without debug_map_at, see npucap-check)" :
		       r == -EINVAL ? " (driver without the debug ioctl, or the address is below its 2^debug_map_at)" : "");
		return -1;
	}
	r = xioctl(DRM_IOCTL_QCOM_NPU_BO_INFO, &i);
	if (r || i.iova != at.iova) {
		printf("buffer %u is at %#" PRIx64 ", not at %#" PRIx64 "\n", buf, (uint64_t)i.iova, b->iova);
		return -1;
	}
	b->map = mmap(NULL, b->size, PROT_READ | PROT_WRITE, MAP_SHARED, fd, i.mmap_offset);
	if (b->map == MAP_FAILED) {
		b->map = NULL;
		printf("cannot map buffer %u: %s\n", buf, strerror(errno));
		return -1;
	}
	return 0;
}

static int submit_wait(uint32_t net, struct drm_qcom_npu_submit_patch *p, uint32_t n, uint32_t flags)
{
	struct drm_syncobj_create so = { 0 };
	struct drm_syncobj_destroy sd = { 0 };
	struct drm_syncobj_wait w = { .count_handles = 1 };
	struct drm_syncobj_handle h = { .flags = DRM_SYNCOBJ_HANDLE_TO_FD_FLAGS_EXPORT_SYNC_FILE, .fd = -1 };
	struct drm_qcom_npu_submit s = { .network = net, .flags = flags, .patches = (uintptr_t)p,
					 .num_patches = n };
	struct sync_file_info fi = { 0 };
	int r;

	r = xioctl(DRM_IOCTL_SYNCOBJ_CREATE, &so);
	if (r)
		return r;
	s.out_syncobj = h.handle = sd.handle = so.handle;
	w.handles = (uintptr_t)&so.handle;
	run_ns = now_ns();
	r = xioctl(DRM_IOCTL_QCOM_NPU_SUBMIT, &s);
	if (r)
		goto out;
	w.timeout_nsec = run_ns + 30000000000ll;
	r = xioctl(DRM_IOCTL_SYNCOBJ_WAIT, &w);
	run_ns = now_ns() - run_ns;
	if (!r)
		r = xioctl(DRM_IOCTL_SYNCOBJ_HANDLE_TO_FD, &h);
	if (!r) {
		r = ioctl(h.fd, SYNC_IOC_FILE_INFO, &fi) ? -errno : fi.status == 1 ? 0 :
		    fi.status < 0 ? fi.status : -EIO;
		close(h.fd);
	}
out:
	xioctl(DRM_IOCTL_SYNCOBJ_DESTROY, &sd);
	return r;
}

/* one run with all bytes checked. The same results as replay() */
static int once(struct trace *t, struct t_ev *x, struct bo *bo, uint32_t net,
		struct drm_qcom_npu_submit_patch *sp, bool first)
{
	struct t_ev *l = x->load;
	uint64_t k, marked = 0, kept = 0, wrong = 0, scratch = 0, diff;
	uint8_t *p, *post;
	uint32_t j;
	int r, ret;

	for (j = 0; j < x->nsnap; j++) {
		/* later runs find the other buffers as the last one left them */
		if (!first && !t_is_patched(t, x, x->snap[j].buf))
			continue;
		p = t_blob(t, x->snap[j].pre, bo[j].size);
		if (!t_is_patched(t, x, x->snap[j].buf) && untouched(l, &x->snap[j])) {
			/*
			 * Leave it as our own load made it: the firmware may keep
			 * something there that belongs to this load only.
			 */
			for (k = diff = 0; k < bo[j].size; k++)
				diff += bo[j].map[k] != p[k];
			if (diff)
				printf("  note: after the load, %" PRIu64 " bytes of buffer %u are not as recorded\n",
				       diff, bo[j].buf);
			free(p);
			continue;
		}
		if (t_is_patched(t, x, x->snap[j].buf)) {
			post = t_blob(t, x->snap[j].post, bo[j].size);
			for (k = 0; k < bo[j].size; k++)
				if (p[k] != post[k]) {
					p[k] = ~post[k];
					marked++;
				}
			free(post);
		}
		k = fill(&bo[j], p);
		if (k && bo[j].iova == x->load->iova)
			printf("  note: %" PRIu64 " bytes of the loaded network had to be changed before the run\n", k);
		free(p);
	}
	printf("  %s, run\n", first ? "loaded" : "once more");
	r = submit_wait(net, sp, x->npatch, x->flags);
	if (r) {
		printf("  run failed: %s%s\n", strerror(-r),
		       r == -EINVAL && x->flags ? " (the recording has run flags, does the driver take them?)" : "");
		return 2;
	}

	for (j = 0; j < x->nsnap; j++) {
		bool patched = t_is_patched(t, x, x->snap[j].buf);

		if (!first && !patched)
			continue;
		p = t_blob(t, x->snap[j].pre, bo[j].size);
		post = t_blob(t, x->snap[j].post, bo[j].size);
		for (k = 0; k < bo[j].size; k++) {
			uint8_t v = bo[j].map[k];

			if (v == post[k])
				continue;
			if (!patched)
				scratch++;
			else if (p[k] != post[k] && v == (uint8_t)~post[k])
				kept++;
			else if (!wrong++)
				printf("  first wrong byte: buffer %u offset %#" PRIx64 ", %#x and not %#x\n",
				       bo[j].buf, k, v, post[k]);
		}
		free(p);
		free(post);
	}
	ret = !marked || kept || wrong;
	printf("%s run %u: %" PRIu64 " marked bytes, %" PRIu64 " still marked, %" PRIu64 " wrong; %" PRIu64 " different in other buffers\n",
	       ret ? "FAIL" : "ok  ", x->seq, marked, kept, wrong, scratch);
	return ret;
}

static int cmp_u64(const void *a, const void *b)
{
	uint64_t x = *(const uint64_t *)a, y = *(const uint64_t *)b;

	return x < y ? -1 : x > y;
}

static int timed(struct trace *t, struct t_ev *x, struct bo *bo, uint32_t net,
		 struct drm_qcom_npu_submit_patch *sp)
{
	static struct sample smp[SAMPLES];
	uint64_t k, total = 0, seen = 0, sum = 0, *ns = calloc(bench, sizeof(*ns));
	int pass, r, n = 0, ret = 2;
	uint8_t *p, *post;
	uint32_t j;
	long i;

	if (!ns)
		err(1, "memory");
	/* every so many of the bytes that a run changes */
	for (pass = 0; pass < 2; pass++)
		for (j = 0; j < x->nsnap; j++) {
			if (!t_is_patched(t, x, x->snap[j].buf))
				continue;
			p = t_blob(t, x->snap[j].pre, bo[j].size);
			post = t_blob(t, x->snap[j].post, bo[j].size);
			for (k = 0; k < bo[j].size; k++) {
				if (p[k] == post[k])
					continue;
				if (!pass)
					total++;
				else if (seen++ % (total / SAMPLES + 1) == 0 && n < SAMPLES)
					smp[n++] = (struct sample){ &bo[j].map[k], post[k] };
			}
			free(p);
			free(post);
		}

	for (i = 0; i < bench; i++) {
		int bad = 0;

		for (r = 0; r < n; r++)
			*smp[r].at = ~smp[r].want;
		r = submit_wait(net, sp, x->npatch, x->flags);
		if (r) {
			printf("  timed run %ld failed: %s\n", i, strerror(-r));
			goto out;
		}
		ns[i] = run_ns;
		sum += run_ns;
		for (r = 0; r < n; r++)
			bad += *smp[r].at != smp[r].want;
		if (bad) {
			printf("FAIL timed run %ld: %d of %d bytes wrong\n", i, bad, n);
			ret = 1;
			goto out;
		}
	}
	ret = 0;
	k = ns[0];
	qsort(ns, bench, sizeof(*ns), cmp_u64);
	printf("time run %u: %ld runs, %d bytes checked in each; ms: min %.3f median %.3f p95 %.3f max %.3f mean %.3f, first %.3f\n",
	       x->seq, bench, n, ns[0] / 1e6, ns[bench / 2] / 1e6, ns[(bench * 95 - 1) / 100] / 1e6,
	       ns[bench - 1] / 1e6, sum / 1e6 / bench, k / 1e6);
out:
	free(ns);
	return ret;
}

/* 0: the same result as on Android, 1: another result, 2: it did not run to the end */
static int replay(const char *node, struct trace *t, struct t_ev *x)
{
	struct t_ev *l = x->load;
	struct drm_qcom_npu_load load = { .flags = l->flags, .first_block_size = l->first,
					  .num_layers = l->layers, .num_patches = l->npatch };
	struct drm_qcom_npu_load_patch lp[T_MAX_PATCHES];
	struct drm_qcom_npu_submit_patch sp[T_MAX_PATCHES] = { 0 };
	static struct bo bo[2 * T_MAX_SNAPS];
	uint8_t *p;
	struct bo *b;
	int n = 0, i, r, ret = 2;
	uint32_t j;

	fd = open(node, O_RDWR | O_CLOEXEC);	/* a new client: nothing is left from the last run */
	if (fd < 0)
		err(1, "%s", node);
	printf("run %u: network %#x\n", x->seq, x->net);
	for (j = 0; j < x->nsnap; j++)
		if (bo_make(&bo[n++], t, x->snap[j].buf))
			goto out;
	/* buffers that were gone again before the run, as long as their place is free */
	for (j = 0; j < l->nsnap; j++) {
		const struct t_buf *q = &t->buf[l->snap[j].buf];

		for (i = 0; i < n; i++)
			if (q->iova < bo[i].iova + bo[i].size && bo[i].iova < q->iova + q->size)
				break;
		if (i == n && bo_make(&bo[n++], t, l->snap[j].buf))
			goto out;
	}

	for (j = 0; j < l->nsnap; j++)
		for (i = 0; i < n; i++)
			if (bo[i].buf == l->snap[j].buf) {
				p = t_blob(t, l->snap[j].pre, bo[i].size);
				fill(&bo[i], p);
				free(p);
			}
	b = bo_at(bo, n, l->iova);
	if (!b) {
		printf("  no buffer starts at the address of the network\n");
		goto out;
	}
	load.handle = b->handle;
	for (j = 0; j < x->npatch; j++) {
		b = bo_at(bo, n, x->patch[j].exec.iova);
		if (!b) {
			printf("  no buffer starts at %#" PRIx64 "\n", x->patch[j].exec.iova);
			goto out;
		}
		sp[j].handle = b->handle;
		sp[j].id = x->patch[j].exec.id;
	}
	if (dry) {
		printf("ok   run %u: %d buffers placed, not loaded\n", x->seq, n);
		ret = 0;
		goto out;
	}
	for (j = 0; j < l->npatch; j++)
		memcpy(&lp[j], l->patch[j].load, sizeof(lp[j]));
	load.patches = (uintptr_t)lp;
	/* the last line on the screen says how far it came if the machine stops */
	printf("  %d buffers placed, load\n", n);
	r = xioctl(DRM_IOCTL_QCOM_NPU_LOAD, &load);
	if (r) {
		printf("  load failed: %s, firmware status %#x%s\n", strerror(-r), load.fw_status,
		       r == -EINVAL && l->flags ? " (the recording has load flags, does the driver take them?)" : "");
		goto out;
	}

	ret = once(t, x, bo, load.network, sp, true);
	if (!ret && bench)
		ret = timed(t, x, bo, load.network, sp) ?: once(t, x, bo, load.network, sp, false);
out:
	for (i = 0; i < n; i++)
		if (bo[i].map)
			munmap((void *)bo[i].map, bo[i].size);
	close(fd);		/* unloads, unmaps and frees everything */
	return ret;
}

int main(int argc, char **argv)
{
	const char *node = "/dev/accel/accel0";
	int opt, i, r = 0, runs = 0, bad = 0;
	long only = -1;
	struct trace *t;

	while ((opt = getopt(argc, argv, "nr:b:d:")) != -1) {
		switch (opt) {
		case 'n':
			dry = true;
			break;
		case 'r':
			only = strtol(optarg, NULL, 0);
			break;
		case 'b':
			bench = strtol(optarg, NULL, 0);
			if (bench < 1 || bench > 10000000)
				goto usage;
			break;
		case 'd':
			node = optarg;
			break;
		default:
			goto usage;
		}
	}
	if (optind != argc - 1)
		goto usage;
	setvbuf(stdout, NULL, _IOLBF, 0);
	t = t_open(argv[optind]);
	if (!t)
		errx(1, "nothing recorded");
	for (i = 0; i < t->nev; i++) {
		struct t_ev *x = t->ev[i];

		if (!x->exec || x->e || !x->load || (only >= 0 && x->seq != only))
			continue;
		if (!t_complete(x) || !t_complete(x->load)) {
			printf("run %u: skipped, the recording is not complete\n", x->seq);
			continue;
		}
		runs++;
		r = replay(node, t, x);
		bad += !!r;
		if (r > 1) {
			printf("stopped here: look at dmesg before the next try\n");
			break;
		}
	}
	if (dry) {
		printf("%s: %d of %d runs have their buffers in place, nothing was run\n",
		       runs && !bad ? "PASS" : "FAIL", runs - bad, runs);
		return !runs || bad;
	}
	printf("%s: %d of %d runs give the recorded result\n", runs && !bad ? "PASS" : "FAIL", runs - bad, runs);
	return !runs || bad;
usage:
	fprintf(stderr, "usage: %s [-n] [-r RUN] [-b N] [-d NODE] DIR\n", argv[0]);
	return 64;
}
