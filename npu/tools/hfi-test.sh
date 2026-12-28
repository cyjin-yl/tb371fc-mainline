#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only
# Compile the driver's queue code with a RAM model of TCM. No device needed.
set -eu
cd "$(dirname "$0")/.."
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
{
	cat <<'EOF'
#include <assert.h>
#include <errno.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

typedef uint32_t u32;
#define __iomem
#define IS_ALIGNED(x, n) ((x) % (n) == 0)
#define dev_err(...) ((void)0)
#define msleep(ms) ((void)0)
EOF
	sed -n '/^#define NPU_IPC_BUF_WORDS/p; /^enum { MSG_SIZE/p; /^struct npu_cmd {/,/^};/p' npu.h
	sed -n '/^\/\* HFI queues \*\//,/^#define PWR_PRE_NOTIFY/p' npu_fw.c
	cat <<'EOF'
struct qcom_npu {
	void *tcm;
	u32 msg[NPU_IPC_BUF_WORDS];
};
static unsigned int bells, reads;
static void npu_doorbell(struct qcom_npu *npu) { (void)npu; bells++; }
static u32 readl(void *p) { reads++; return *(u32 *)p; }
static void writel(u32 v, void *p) { *(u32 *)p = v; }
EOF
	sed -n '/^static void __iomem \*npu_qhdr/,/^static void npu_queues_init/{ /^static void npu_queues_init/!p; }
		/^static u32 npu_q_next/,/^}/p
		/^static int npu_send(/,/^}/p
		/^static int npu_recv(/,/^}/p' npu_fw.c
	cat <<'EOF'
int main(void)
{
	static u32 tcm[(IPC_TCM_OFFSET + 32768) / 4];
	struct qcom_npu n = { .tcm = tcm };
	u32 words[NPU_IPC_BUF_WORDS];
	struct npu_cmd *cmd = (void *)words;
	unsigned int cases = 0;

	for (u32 i = 1; i < NPU_IPC_BUF_WORDS; i++)
		words[i] = 0xa5a50000 + i;
	for (int q = 0; q < Q_NUM; q++) {
		struct npu_qhdr *h = npu_qhdr(&n, q);
		u32 *ring = n.tcm + IPC_TCM_OFFSET + npu_q_start(q);
		u32 size = npu_q_size[q];
		const u32 lens[] = { 20, 40, 48, 256, size - 4 };

		for (u32 pos = 0; pos < size; pos += 4) {
			for (size_t j = 0; j < sizeof(lens) / sizeof(lens[0]); j++) {
				u32 len = lens[j], next = (pos + len) % size;

				*h = (struct npu_qhdr){ .read_idx = pos, .write_idx = pos,
						       .rx_req = j & 1 };
				bells = reads = 0;
				cmd->size = len;
				assert(npu_send(&n, q, cmd) == 0);
				assert(h->write_idx == next && h->read_idx == pos);
				assert(bells == (j & 1) && !h->tx_req);
				for (u32 i = 0; i < len / 4; i++)
					assert(ring[(pos / 4 + i) % (size / 4)] == words[i]);

				h->tx_req = j & 1;
				bells = reads = 0;
				assert(npu_recv(&n, q) == (int)(len / 4));
				assert(!memcmp(n.msg, words, len));
				assert(h->read_idx == next && h->rx_req == 1);
				assert(bells == (j & 1) && reads == len / 4 + 3);
				assert(npu_recv(&n, q) == 0);
				cases++;
			}
		}
		/* A second packet follows the first across the ring boundary. */
		h->read_idx = h->write_idx = size - 20;
		cmd->size = 20;
		assert(!npu_send(&n, q, cmd) && !npu_send(&n, q, cmd));
		assert(npu_recv(&n, q) == 5 && !h->rx_req);
		assert(npu_recv(&n, q) == 5 && h->rx_req);

		h->read_idx = 0;
		h->write_idx = 20;
		for (u32 len = 0; len <= size + 4; len++) {
			if (len == 20)
				continue;
			ring[0] = len;
			assert(npu_recv(&n, q) == -EIO && h->read_idx == 0);
		}
		h->read_idx = size;
		assert(npu_recv(&n, q) == -EIO && npu_send(&n, q, cmd) == -EIO);
		h->read_idx = 0;
		h->write_idx = 1;
		assert(npu_recv(&n, q) == -EIO && npu_send(&n, q, cmd) == -EIO);
		h->write_idx = size - cmd->size;
		assert(npu_send(&n, q, cmd) == -ETIMEDOUT && h->tx_req == 1);
	}
	printf("%u ring round trips, multi-packet and error cases passed\n", cases);
}
EOF
} > "$tmp/test.c"
${CC:-cc} -std=gnu11 -Wall -Wextra -Werror -O2 -fno-strict-aliasing ${CFLAGS:-} \
	"$tmp/test.c" -o "$tmp/test"
"$tmp/test"
