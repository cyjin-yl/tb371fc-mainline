// SPDX-License-Identifier: GPL-2.0
/*
 * pcsample: read every CPU's sampled program counter from outside the core,
 * through the external PMU interface (FEAT_PCSRv8p2: PMPCSR). On ARMv8.2
 * cores such as Cortex-A55/A77 PC sampling lives in the PMU page, not in the
 * debug page (EDPCSR), so coresight-cpu-debug cannot report it.
 *
 * It reuses the "arm,coresight-cpu-debug" DT nodes: their reg is the core's
 * debug page; the PMU page is 0x20000 above it (debug 0x10000, CTI 0x20000,
 * PMU 0x30000, ETM 0x40000 in each core's 1 MiB window). Read
 * /sys/kernel/debug/pcsample to sample all cores; a panic also prints them.
 * DEBUG ONLY.
 */
#include <linux/clk.h>
#include <linux/cpumask.h>
#include <linux/debugfs.h>
#include <linux/io.h>
#include <linux/module.h>
#include <linux/of.h>
#include <linux/of_address.h>
#include <linux/panic_notifier.h>
#include <linux/seq_file.h>
#include <linux/smp.h>

#define EDPRSR		0x314	/* debug page: processor status, bit 0 = powered up */
#define PMPCSR_LO	0x200	/* PMU page: PC sample, reading the low word latches */
#define PMPCSR_HI	0x204
#define PMCID1SR	0x208
#define PMVIDSR		0x20c
#define PMLAR		0xfb0
#define PMDEVID		0xfc8
#define CIDR1		0xff4

struct core {
	void __iomem *dbg, *pmu;
	struct clk *clk;
	u32 cidr1, devid;
	bool ok;
};
static struct core cores[NR_CPUS];
static struct dentry *dir;

static void sample(int cpu, char *buf, size_t len)
{
	struct core *c = &cores[cpu];
	u32 prsr, lo, hi, cid, vid;

	if (!c->ok) {
		snprintf(buf, len, "cpu%d: no PMU page", cpu);
		return;
	}
	prsr = readl_relaxed(c->dbg + EDPRSR);
	if (!(prsr & 1)) {
		snprintf(buf, len, "cpu%d: powered down (EDPRSR %08x)", cpu, prsr);
		return;
	}
	lo = readl_relaxed(c->pmu + PMPCSR_LO);
	hi = readl_relaxed(c->pmu + PMPCSR_HI);
	cid = readl_relaxed(c->pmu + PMCID1SR);
	vid = readl_relaxed(c->pmu + PMVIDSR);
	if (lo == 0xffffffff && hi == 0xffffffff) {
		/* prohibited (e.g. Secure state without SPNIDEN), halted or in reset */
		snprintf(buf, len, "cpu%d: no sample (prohibited/secure/halted) EDPRSR %08x", cpu, prsr);
		return;
	}
	/* PMPCSR[63] NS, [62:61] EL, [55:0] PC */
	snprintf(buf, len, "cpu%d: pc %016llx %s EL%u ctx %08x vmid %08x EDPRSR %08x (%pS)",
		 cpu, ((u64)(hi & 0x00ffffff) << 32 | lo) | ((hi & 0x00800000) ? 0xff00000000000000ULL : 0),
		 (hi >> 31) ? "NS" : "S", (hi >> 29) & 3, cid, vid, prsr,
		 (void *)(((u64)(hi & 0x00ffffff) << 32 | lo) | ((hi & 0x00800000) ? 0xff00000000000000ULL : 0)));
}

static void probe_on_cpu(void *arg)
{
	struct core *c = arg;

	/* a CoreSight component reads CIDR1 class 9 (0x90) */
	c->cidr1 = readl_relaxed(c->pmu + CIDR1);
	if ((c->cidr1 & 0xf0) != 0x90)
		return;
	writel_relaxed(0xc5acce55, c->pmu + PMLAR);
	c->devid = readl_relaxed(c->pmu + PMDEVID);
	c->ok = true;
}

static int pcsample_show(struct seq_file *m, void *v)
{
	char buf[200];
	int cpu, i;

	for (i = 0; i < 4; i++)
		for_each_possible_cpu(cpu) {
			sample(cpu, buf, sizeof(buf));
			seq_printf(m, "%s\n", buf);
		}
	return 0;
}
DEFINE_SHOW_ATTRIBUTE(pcsample);

static int on_panic(struct notifier_block *nb, unsigned long e, void *p)
{
	char buf[200];
	int cpu, i;

	for (i = 0; i < 3; i++)
		for_each_possible_cpu(cpu) {
			sample(cpu, buf, sizeof(buf));
			pr_emerg("pcsample: %s\n", buf);
		}
	return NOTIFY_DONE;
}
static struct notifier_block panic_nb = { .notifier_call = on_panic, .priority = INT_MAX };

static int __init pcsample_init(void)
{
	struct device_node *np, *cn;
	struct resource r;
	int cpu, n = 0;

	for_each_compatible_node(np, NULL, "arm,coresight-cpu-debug") {
		struct core *c;

		cn = of_parse_phandle(np, "cpu", 0);
		cpu = cn ? of_cpu_node_to_id(cn) : -1;
		of_node_put(cn);
		if (cpu < 0 || cpu >= NR_CPUS || of_address_to_resource(np, 0, &r))
			continue;
		c = &cores[cpu];
		c->clk = of_clk_get(np, 0);
		if (IS_ERR(c->clk) || clk_prepare_enable(c->clk)) {
			pr_warn("pcsample: cpu%d: no apb_pclk\n", cpu);
			c->clk = NULL;
			continue;
		}
		c->dbg = ioremap(r.start, SZ_4K);
		c->pmu = ioremap(r.start + 0x20000, SZ_4K);
		if (!c->dbg || !c->pmu)
			continue;
		/*
		 * Probe the page from the core itself: while it runs this
		 * callback it is powered up, so its PMU page is accessible.
		 */
		smp_call_function_single(cpu, probe_on_cpu, c, 1);
		if (!c->ok) {
			pr_warn("pcsample: cpu%d: %pa+0x20000 is not a CoreSight page (CIDR1 %08x)\n",
				cpu, &r.start, c->cidr1);
			continue;
		}
		pr_info("pcsample: cpu%d: PMU page ok, PMDEVID %08x\n", cpu, c->devid);
		n++;
	}
	if (!n)
		return -ENODEV;
	dir = debugfs_create_file("pcsample", 0400, NULL, NULL, &pcsample_fops);
	atomic_notifier_chain_register(&panic_notifier_list, &panic_nb);
	return 0;
}

static void __exit pcsample_exit(void)
{
	int cpu;

	atomic_notifier_chain_unregister(&panic_notifier_list, &panic_nb);
	debugfs_remove(dir);
	for_each_possible_cpu(cpu) {
		struct core *c = &cores[cpu];

		if (c->dbg)
			iounmap(c->dbg);
		if (c->pmu)
			iounmap(c->pmu);
		if (c->clk) {
			clk_disable_unprepare(c->clk);
			clk_put(c->clk);
		}
	}
}

module_init(pcsample_init);
module_exit(pcsample_exit);
MODULE_DESCRIPTION("Sample CPU program counters through the external PMU (debug only)");
MODULE_LICENSE("GPL");
