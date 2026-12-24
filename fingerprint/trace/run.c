// SPDX-License-Identifier: AGPL-3.0-only
// Opens the stock fingerprint module through its public interface (AOSP fingerprint.h).
#include "bionic.h"
struct dev;
struct module { uint32_t tag; uint16_t mv, hv; const char *id, *name, *author;
	struct { int (*open)(const struct module *, const char *, struct dev **); } *methods; void *dso; uint64_t res[25]; };
struct dev { uint32_t tag, version; struct module *m; uint64_t res[12]; int (*close)(struct dev *);
	void *notify; int (*set_notify)(struct dev *, void (*)(const uint32_t *));
	uint64_t (*pre_enroll)(struct dev *); int (*enroll)(struct dev *, const void *, uint32_t, uint32_t);
	int (*post_enroll)(struct dev *); uint64_t (*auth_id)(struct dev *); int (*cancel)(struct dev *);
	int (*enumerate)(struct dev *); int (*remove)(struct dev *, uint32_t, uint32_t);
	int (*set_group)(struct dev *, uint32_t, const char *); int (*authenticate)(struct dev *, uint64_t, uint32_t); };
static void notify(const uint32_t *m) { dprintf(2, "NOTIFY %d (1 acquired, 3 enrolling, 5 authenticated, -1 error) data %x %x %x\n", (int)m[0], m[2], m[3], m[4]); }
int main(int argc, char **argv, char **envp)
{
	void *l = dlopen("fingerprint.default.so", 2);
	if (!l) { dprintf(2, "dlopen: %s\n", dlerror()); return 1; }
	struct module *m = dlsym(l, "HMI");
	dprintf(2, "module %s | %s | %s api %x\n", m->id, m->name, m->author, m->mv);
	if (argc > 1 && !strcmp(argv[1], "load")) return 0;
	struct dev *d = 0;
	int r = m->methods->open(m, "fingerprint", &d);
	dprintf(2, "open = %d dev %p version %x\n", r, d, d ? d->version : 0);
	if (r || !d) return 1;
	dprintf(2, "set_notify = %d\n", d->set_notify(d, notify));
	if (argc > 3 && !strcmp(argv[3], "auth")) {
		dprintf(2, "set_group = %d\n", d->set_group(d, 0, "/data"));
		dprintf(2, "authenticate = %d\n", d->authenticate(d, 1, 0));
	}
	if (argc > 3 && !strcmp(argv[3], "enroll")) {
		// AOSP hw_auth_token.h. The signature stays empty: we have none.
		struct __attribute__((packed)) { uint8_t version; uint64_t challenge, user, id; uint32_t type; uint64_t time; uint8_t hmac[32]; } t;
		memset(&t, 0, sizeof(t));
		dprintf(2, "set_group = %d\n", d->set_group(d, 0, "/data"));
		t.challenge = d->pre_enroll(d);
		dprintf(2, "pre_enroll %s\n", t.challenge ? "gave a challenge" : "gave 0");
		t.type = 1u << 24;	/* password, big endian */
		dprintf(2, "enroll = %d\n", d->enroll(d, &t, 0, 600));
	}
	if (argc > 4) {	/* steps after that: cN cancel and wait N s, a auth, e enumerate, rN remove finger N */
		for (int i = 4; i < argc; i++) {
			sleep(2); dprintf(2, "STEP %s\n", argv[i]);
			if (argv[i][0] == 'c') dprintf(2, "cancel = %d\n", d->cancel(d));
			if (argv[i][0] == 'a') dprintf(2, "authenticate = %d\n", d->authenticate(d, 1, 0));
			if (argv[i][0] == 'g') dprintf(2, "set_group = %d\n", d->set_group(d, 0, "/data"));
			if (argv[i][0] == 'p') dprintf(2, "post_enroll = %d\n", d->post_enroll(d));
			if (argv[i][0] == 'i') dprintf(2, "auth_id %s\n", d->auth_id(d) ? "not 0" : "0");
			if (argv[i][0] == 'e') dprintf(2, "enumerate = %d\n", d->enumerate(d));
			if (argv[i][0] == 'r') dprintf(2, "remove = %d\n", d->remove(d, 0, atoi(argv[i] + 1)));
		}
	}
	sleep(argc > 2 ? atoi(argv[2]) : 2);
	dprintf(2, "close = %d\n", d->close(d));
	return 0;
}
typedef void (*fn)(void);
static fn none[] = { (fn)-1, 0 };
void __libc_init(void *, void (*)(void), int (*)(int, char **, char **), void *);
__attribute__((used)) static void start_c(void *raw) { struct { fn *a, *b, *c; } s = { none, none, none }; __libc_init(raw, 0, main, &s); }
__asm__(".globl _start\n_start: mov x29, #0\n mov x30, #0\n mov x0, sp\n b start_c\n");
