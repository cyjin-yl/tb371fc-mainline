// SPDX-License-Identifier: GPL-2.0-only
/*
 * Qualcomm SM8250 NPU (NPU v2, "msm_npu" downstream) driver: power, firmware
 * and messages.
 *
 * Powers the block, lets TrustZone authenticate and start the firmware (PAS
 * 23) and talks to it through the HFI queues in TCM. The sequence and register
 * layout follow the GPL-2.0 downstream driver:
 *   Copyright (c) 2017-2021, The Linux Foundation. All rights reserved.
 */
#include <linux/bitfield.h>
#include <linux/dma-mapping.h>
#include <linux/firmware.h>
#include <linux/firmware/qcom/qcom_pas.h>
#include <linux/interconnect.h>
#include <linux/interrupt.h>
#include <linux/io.h>
#include <linux/iommu.h>
#include <linux/iopoll.h>
#include <linux/moduleparam.h>
#include <linux/of.h>
#include <linux/of_reserved_mem.h>
#include <linux/platform_device.h>
#include <linux/pm_domain.h>
#include <linux/pm_runtime.h>
#include <linux/seq_file.h>
#include <linux/soc/qcom/llcc-qcom.h>
#include <linux/soc/qcom/mdt_loader.h>
#include <linux/soc/qcom/qcom_aoss.h>
#include <linux/thermal.h>
#include <dt-bindings/power/qcom,rpmhpd.h>

#include "npu.h"

#define NPU_PAS_ID			23

/* core registers */
#define NPU_FW_CTRL_STATUS		0x100
#define   FW_MAIN_THREAD_READY		BIT(3)
#define   FW_PWR_NOTIFY_DONE		BIT(16)
#define   FW_PWR_NOTIFY_ERR		BIT(17)
#define NPU_HOST_CTRL_STATUS		0x104
#define   HOST_IPC_ADDRESS_READY	BIT(0)
#define NPU_HOST_CTRL_VALUE		0x108
#define NPU_FW_TO_HOST_EVENT		0x10c
#define NPU_FW_DEBUG_DATA		0x134

/* core registers: system cache slice of each kind of memory access */
#define NPU_CACHEMAP0_ATTR		0x800
#define NPU_CACHEMAP1_ATTR		0x830
#define   NPU_CACHEMAP_NUM		10	/* 5 for data, then 5 for metadata */
#define   NPU_CACHEMAP_SCID		GENMASK(4, 0)

/* clock controller block registers that belong to the NPU driver */
#define NPU_CC_CPC_RSC_CTRL		0x11c8
#define   RSC_BRINGUP_ACK_EN		BIT(0)
#define   RSC_SHUTDOWN_ACK_EN		BIT(1)
#define NPU_CC_GENERAL_IRQ_OWNER	0x6030
#define NPU_CC_ERROR_IRQ_STATUS		0x9010
#define NPU_CC_ERROR_IRQ_CLEAR		0x901c
#define NPU_CC_WDOG_BITE_IRQ_STATUS	0x9030
#define NPU_CC_GENERAL_IRQ_STATUS	0x9050
#define NPU_CC_GENERAL_IRQ_ENABLE	0x9058
#define NPU_CC_GENERAL_IRQ_CLEAR	0x905c
#define   RSC_SHUTDOWN_REQ		BIT(11)
#define   RSC_BRINGUP_REQ		BIT(12)

/* mode registers of the PLLs, which the clock controller driver owns: read only */
#define NPU_CC_PLL0_MODE		0x0
#define NPU_CC_PLL1_MODE		0x400
#define   PLL_UPDATE			BIT(22)	/* stays set if a new rate was not taken */
#define   PLL_LOCK_DET			BIT(31)

/* APSS shared block: doorbell to the NPU */
#define APSS_IPC_INTERRUPT_1		0x10
#define   APSS_IPC_NPU			BIT(6)

/* TCSR: power state of the NPU's CPC (the DSP core's power controller) */
#define   NPU_CPC_PWR_ON			BIT(0)

/* HFI queues */
#define IPC_TCM_OFFSET			0x18000
#define QTBL_VERSION			0x87654321
#define QHDR_TYPE			0x01010000

enum { Q_CMD_HIGH, Q_APPS_EXEC, Q_DSP_EXEC, Q_APPS_RSP, Q_DSP_RSP, Q_LOG, Q_NUM };

static const u32 npu_q_size[Q_NUM] = { 1024, 4096, 4096, 4096, 4096, 1024 };

struct npu_qtbl {
	u32 version, size, qhdr0_offset, qhdr_size, num_q, num_active_q;
};

struct npu_qhdr {
	u32 status, start_offset, type, q_size, pkt_size, drop_cnt;
	u32 rx_wm, tx_wm, rx_req, tx_req, rx_irq_status, tx_irq_status;
	u32 read_idx, write_idx;
};

#define PWR_PRE_NOTIFY			1
#define PWR_POST_NOTIFY			2
#define PWRLEVEL_OFF			0xffffffff

#define NPU_CMD_TIMEOUT_MS		20000	/* as downstream */
#define NPU_ACK_TIMEOUT_MS		5000

#define NPU_IDLE_MS			100	/* then the level goes down */
#define NPU_IDLE_MBPS			100

/* Clock sources with a rate that depends on the level. Many clocks share one. */
enum { RATE_FIXED, RATE_CORE, RATE_CAL, RATE_LMH, RATE_DSP, RATE_NUM };

struct npu_clk {
	const char *name;
	u8 rate;	/* only for one clock of each source */
};

static const struct npu_clk npu_clks[NPU_NUM_CLKS] = {
	{ "xo" }, { "core", RATE_CORE },
	/* cal_hm0 sets the PLL that feeds both, cal_hm1 only selects it */
	{ "cal_hm0", RATE_CAL }, { "cal_hm1", RATE_CAL },
	{ "cal_hm0_cdc" }, { "cal_hm1_cdc" },
	{ "axi" }, { "ahb" }, { "dma" },
	{ "llm", RATE_LMH }, { "llm_xo" },
	{ "llm_temp" }, { "llm_curr" },
	{ "dl_llm" }, { "isense" },
	{ "dpm" }, { "dpm_xo" }, { "dl_dpm" }, { "rsc_xo" },
	{ "dpm_temp" },
	{ "cal_hm0_dpm_ip" }, { "cal_hm1_dpm_ip" },
	{ "s2p" }, { "bwmon" },
	{ "cal_hm0_perf_cnt" }, { "cal_hm1_perf_cnt" }, { "bto_core" },
	{ "dsp_core", RATE_DSP },
};
#define NPU_CLK_CORE	1

/*
 * Power levels of SM8250 v2, from the downstream device tree. The names are those
 * of enum npu_power_level there.
 *
 * cx is the highest level that any of the clocks and PLLs needs in the rate_max
 * tables of the downstream clock driver, after its changes for v2. The clock
 * framework does not vote for voltage, so this driver must do it, in the right
 * order. mbps is the floor that the downstream driver gives to the memory for each
 * rate of cal_hm0 (qcom,npu-staticmap-mon), 4 bytes per cycle of the DDR clock.
 */
static const struct npu_level {
	const char *name;
	u32 fw;			/* the number that the firmware knows */
	u32 cx;
	u32 mbps;
	u32 rate[RATE_NUM];	/* as in the tables of the clock driver */
} npu_levels[] = {
#define LEVEL(_name, _fw, _cx, _ddr, _core, _cal, _lmh, _dsp) {		\
	.name = _name, .fw = _fw, .cx = RPMH_REGULATOR_LEVEL_##_cx,	\
	.mbps = 4 * (_ddr), .rate = { [RATE_CORE] = _core,		\
	[RATE_CAL] = _cal, [RATE_LMH] = _lmh, [RATE_DSP] = _dsp } }
	LEVEL("LOWSVS", 1, LOW_SVS, 451, 100000000, 300000000, 100000000, 300000000),
	LEVEL("SVS", 2, SVS, 768, 200000000, 406000000, 200000000, 400000000),
	LEVEL("SVS_L1", 3, SVS_L1, 1555, 333333333, 533000000, 214285714, 500000000),
	LEVEL("NOM", 4, NOM, 1804, 428571429, 730000000, 300000000, 660000000),
	LEVEL("TURBO", 6, TURBO, 2092, 500000000, 920000000, 300000000, 800000000),
	LEVEL("TURBO_L1", 7, TURBO_L1, 2736, 500000000, 1000000000, 300000000, 800000000),
};
#define NPU_LEVEL_PLL1	2	/* from here on the core and LMH clocks use PLL1 */

/*
 * The downstream driver reads a fuse that says how fast this chip may run. We do
 * not, so everything above NOM needs a decision by root.
 */
static unsigned int max_level = 4;

static unsigned int npu_level_index(unsigned int fw)
{
	unsigned int i = ARRAY_SIZE(npu_levels) - 1;

	while (i && npu_levels[i].fw > fw)
		i--;
	return i;
}

static int npu_max_level_set(const char *val, const struct kernel_param *kp)
{
	unsigned int fw;
	int ret = kstrtouint(val, 0, &fw);

	if (ret)
		return ret;
	if (fw && npu_levels[npu_level_index(fw)].fw != fw)
		return -EINVAL;
	WRITE_ONCE(max_level, fw);
	return 0;
}

static const struct kernel_param_ops npu_max_level_ops = {
	.set = npu_max_level_set,
	.get = param_get_uint,
};
module_param_cb(max_level, &npu_max_level_ops, &max_level, 0600);
MODULE_PARM_DESC(max_level,
		 "Highest power level: 1, 2, 3, 4, 6 or 7 (default 4). 6 and 7 can be more than this chip is made for. 0: no levels, lowest rates, but high voltage, from the next start of the firmware on");

static bool sys_cache;
module_param(sys_cache, bool, 0600);
MODULE_PARM_DESC(sys_cache, "Use the system cache, from the next start of the firmware on (default N)");

/* While the NPU is this hot, stay at or below a level. In mC, hottest first. */
static const struct { int temp; unsigned int level; } npu_heat[] = {
	{ 95000, 0 /* LOWSVS */ }, { 85000, 2 /* SVS_L1 */ },
};

#define NPU_HEAT_HYST	5000

/* ---- power ---- */

static int npu_set_cx(struct qcom_npu *npu, u32 cx)
{
	return dev_pm_genpd_set_performance_state(npu->pds->pd_devs[0], cx);
}

/* Too little bandwidth is only slow, so nobody needs the result */
static void npu_set_bw(struct qcom_npu *npu, u32 mbps)
{
	int ret = icc_set_bw(npu->mem_path, MBps_to_icc(mbps), MBps_to_icc(mbps));

	if (ret)
		dev_warn_ratelimited(npu->dev, "no %u MB/s: %d\n", mbps, ret);
}

static int npu_set_rate(struct qcom_npu *npu, int i, unsigned long rate)
{
	struct clk *clk = npu->clks[i].clk;
	unsigned long real = clk_get_rate(clk);
	int ret = 0;

	/* a PLL is never exact; do not make it lock again for nothing */
	if (abs_diff(real, rate) > rate / 1000) {
		ret = clk_set_rate(clk, rate);
		real = clk_get_rate(clk);
	}
	if (!ret && abs_diff(real, rate) <= rate / 1000)
		return 0;
	dev_err(npu->dev, "%s: wanted %lu Hz, got %lu Hz, error %d\n",
		npu_clks[i].name, rate, real, ret);
	return ret ?: -EIO;
}

static bool npu_pll_ok(struct qcom_npu *npu, u32 reg)
{
	return (readl(npu->cc + reg) & (PLL_LOCK_DET | PLL_UPDATE)) == PLL_LOCK_DET;
}

/*
 * The clock framework ignores errors of a PLL and then reports the rate that was
 * asked for, so look at the PLLs too. The one of the DSP is not in our registers;
 * if that one fails, the firmware does not answer.
 */
static int npu_set_clocks(struct qcom_npu *npu, unsigned int level)
{
	const struct npu_level *l = &npu_levels[level];
	int i, ret;

	/* after an error some clocks can have the new rate: npu_power_on() needs to know */
	npu->level = max(npu->level, level);
	for (i = 0; i < ARRAY_SIZE(npu_clks); i++) {
		if (!npu_clks[i].rate)
			continue;
		ret = npu_set_rate(npu, i, l->rate[npu_clks[i].rate]);
		if (ret)
			return ret;
	}
	if (!npu_pll_ok(npu, NPU_CC_PLL0_MODE) ||
	    (level >= NPU_LEVEL_PLL1 && !npu_pll_ok(npu, NPU_CC_PLL1_MODE))) {
		dev_err(npu->dev, "PLL not locked at level %s\n", l->name);
		return -EIO;
	}
	npu->level = level;
	return 0;
}

/*
 * After a reset of the clock controller, preparing PLL1 writes registers that also
 * belong to the cal_hm clocks. Do that while they are still off, and with CX high
 * enough for the calibration of the PLL.
 */
static int npu_prepare_pll1(struct qcom_npu *npu)
{
	struct clk *core = npu->clks[NPU_CLK_CORE].clk;
	int ret = clk_enable(core);

	if (ret)
		return ret;
	ret = npu_set_rate(npu, NPU_CLK_CORE, npu_levels[NPU_LEVEL_PLL1].rate[RATE_CORE]);
	if (!ret && !npu_pll_ok(npu, NPU_CC_PLL1_MODE))
		ret = -EIO;
	if (ret)
		dev_err(npu->dev, "no PLL1, only the two lowest levels\n");
	npu_set_rate(npu, NPU_CLK_CORE, npu_levels[0].rate[RATE_CORE]);
	clk_disable(core);
	return ret;
}

/* As the downstream driver. The cache is an extra, go on without it on errors. */
static void npu_sys_cache_on(struct qcom_npu *npu)
{
	struct llcc_slice_desc *llcc;
	u32 val;
	int i;

	if (!READ_ONCE(sys_cache))
		return;
	llcc = llcc_slice_getd(LLCC_NPU);
	if (IS_ERR_OR_NULL(llcc)) {
		dev_warn_once(npu->dev, "no system cache\n");
		return;
	}
	val = readl(npu->core + NPU_CACHEMAP0_ATTR) & ~NPU_CACHEMAP_SCID;
	val |= FIELD_PREP(NPU_CACHEMAP_SCID, llcc_get_slice_id(llcc));
	for (i = 0; i < NPU_CACHEMAP_NUM; i++) {
		writel(val, npu->core + NPU_CACHEMAP0_ATTR + i * 4);
		writel(val, npu->core + NPU_CACHEMAP1_ATTR + i * 4);
	}
	if (llcc_slice_activate(llcc)) {
		dev_warn_once(npu->dev, "cannot use the system cache\n");
		llcc_slice_putd(llcc);
		return;
	}
	npu->llcc = llcc;
}

static void npu_sys_cache_off(struct qcom_npu *npu)
{
	if (!npu->llcc)
		return;
	if (llcc_slice_deactivate(npu->llcc))
		dev_warn(npu->dev, "system cache stays in use\n");
	llcc_slice_putd(npu->llcc);
	npu->llcc = NULL;
}

static int npu_power_on(struct qcom_npu *npu)
{
	int i, ret;

	if (npu->powered)
		return 0;

	ret = qmp_send(npu->qmp, "{class: bcm, res: npu_on, val: 1}");
	if (ret)
		return dev_err_probe(npu->dev, ret, "AOP refused the power vote\n");

	ret = icc_set_bw(npu->cfg_path, 1, 1);
	if (!ret)
		ret = icc_set_bw(npu->mem_path, MBps_to_icc(NPU_IDLE_MBPS),
				 MBps_to_icc(NPU_IDLE_MBPS));
	if (ret)
		goto err_icc;

	/*
	 * "cx" first, then the core GDSC. TURBO for the start of the firmware, as
	 * downstream, and for the calibration of the PLLs. After a crash the clocks
	 * come up at the rates of the last level.
	 */
	ret = npu_set_cx(npu, max_t(u32, RPMH_REGULATOR_LEVEL_TURBO,
				    npu_levels[npu->level].cx));
	if (ret)
		goto err_icc;
	for (i = 0; i < npu->pds->num_pds; i++) {
		ret = pm_runtime_resume_and_get(npu->pds->pd_devs[i]);
		if (ret)
			goto err_pds;
	}

	ret = reset_control_bulk_deassert(ARRAY_SIZE(npu->resets), npu->resets);
	if (ret)
		goto err_pds;

	ret = clk_bulk_prepare(ARRAY_SIZE(npu->clks), npu->clks);
	if (ret)
		goto err_resets;
	npu->fixed = !READ_ONCE(max_level);
	npu->level_limit = ARRAY_SIZE(npu_levels) - 1;
	if (npu_level_index(READ_ONCE(max_level)) < NPU_LEVEL_PLL1 || npu_prepare_pll1(npu))
		npu->level_limit = NPU_LEVEL_PLL1 - 1;
	ret = clk_bulk_enable(ARRAY_SIZE(npu->clks), npu->clks);
	if (ret)
		goto err_unprepare;
	ret = npu_set_clocks(npu, 0);
	if (ret)
		goto err_clks;

	npu_sys_cache_on(npu);
	npu->busy = false;
	npu->powered = true;
	return 0;

err_clks:
	clk_bulk_disable(ARRAY_SIZE(npu->clks), npu->clks);
err_unprepare:
	clk_bulk_unprepare(ARRAY_SIZE(npu->clks), npu->clks);
err_resets:
	reset_control_bulk_assert(ARRAY_SIZE(npu->resets), npu->resets);
err_pds:
	while (--i >= 0)
		pm_runtime_put_sync(npu->pds->pd_devs[i]);
	npu_set_cx(npu, 0);
err_icc:
	icc_set_bw(npu->mem_path, 0, 0);
	icc_set_bw(npu->cfg_path, 0, 0);
	qmp_send(npu->qmp, "{class: bcm, res: npu_on, val: 0}");
	return ret;
}

static void npu_power_off(struct qcom_npu *npu)
{
	int i;

	if (!npu->powered)
		return;

	npu->powered = false;
	npu_sys_cache_off(npu);
	clk_bulk_disable_unprepare(ARRAY_SIZE(npu->clks), npu->clks);
	reset_control_bulk_assert(ARRAY_SIZE(npu->resets), npu->resets);
	for (i = npu->pds->num_pds - 1; i >= 0; i--)
		pm_runtime_put_sync(npu->pds->pd_devs[i]);
	npu_set_cx(npu, 0);
	icc_set_bw(npu->mem_path, 0, 0);
	icc_set_bw(npu->cfg_path, 0, 0);
	qmp_send(npu->qmp, "{class: bcm, res: npu_on, val: 0}");
}

/* ---- queues ---- */

static void __iomem *npu_qhdr(struct qcom_npu *npu, int q)
{
	return npu->tcm + IPC_TCM_OFFSET + sizeof(struct npu_qtbl) +
	       q * sizeof(struct npu_qhdr);
}

#define qhdr_read(npu, q, f)	readl(npu_qhdr(npu, q) + offsetof(struct npu_qhdr, f))
#define qhdr_write(npu, q, f, v) writel(v, npu_qhdr(npu, q) + offsetof(struct npu_qhdr, f))

static u32 npu_q_start(int q)
{
	u32 off = sizeof(struct npu_qtbl) + Q_NUM * sizeof(struct npu_qhdr);

	while (q--)
		off += npu_q_size[q];
	return off;
}

static void npu_queues_init(struct qcom_npu *npu)
{
	struct npu_qtbl tbl = {
		.version = QTBL_VERSION,
		/* header size only, as downstream does */
		.size = sizeof(struct npu_qtbl) + Q_NUM * sizeof(struct npu_qhdr),
		.qhdr0_offset = sizeof(struct npu_qtbl),
		.qhdr_size = sizeof(struct npu_qhdr),
		.num_q = Q_NUM,
		.num_active_q = Q_NUM,
	};
	int q;

	__iowrite32_copy(npu->tcm + IPC_TCM_OFFSET, &tbl, sizeof(tbl) / 4);
	for (q = 0; q < Q_NUM; q++) {
		struct npu_qhdr hdr = {
			.status = 1,
			.start_offset = npu_q_start(q),
			.type = QHDR_TYPE | q,
			.q_size = npu_q_size[q],
			.rx_wm = 1,
			.tx_wm = 1,
			.rx_req = 1,
		};

		__iowrite32_copy(npu_qhdr(npu, q), &hdr, sizeof(hdr) / 4);
	}

	writel(npu->tcm_phys + IPC_TCM_OFFSET, npu->core + NPU_HOST_CTRL_VALUE);
	writel(HOST_IPC_ADDRESS_READY, npu->core + NPU_HOST_CTRL_STATUS);
	readl(npu->core + NPU_HOST_CTRL_STATUS);
}

static void npu_doorbell(struct qcom_npu *npu)
{
	writel(APSS_IPC_NPU, npu->apss + APSS_IPC_INTERRUPT_1);
}

/* Indices and queue sizes are word aligned, and the indices were checked. */
static u32 npu_q_next(u32 idx, u32 size)
{
	idx += sizeof(u32);
	return idx == size ? 0 : idx;
}

static int npu_send(struct qcom_npu *npu, int q, struct npu_cmd *cmd)
{
	void __iomem *data = npu->tcm + IPC_TCM_OFFSET + npu_q_start(q);
	u32 *p = (u32 *)cmd, size = npu_q_size[q];
	u32 rd = qhdr_read(npu, q, read_idx);
	u32 wr = qhdr_read(npu, q, write_idx);
	u32 i, space, tries = 5;

	for (;;) {
		if (rd >= size || wr >= size || !IS_ALIGNED(rd | wr, 4))
			return -EIO;
		space = wr >= rd ? size - (wr - rd) : rd - wr;
		if (space > cmd->size)
			break;
		if (!tries--)
			return -ETIMEDOUT;
		/* ask to be told about free space, but do not depend on it */
		qhdr_write(npu, q, tx_req, 1);
		msleep(20);
		rd = qhdr_read(npu, q, read_idx);
	}

	for (i = 0; i < cmd->size / 4; i++) {
		writel(p[i], data + wr);
		wr = npu_q_next(wr, size);
	}
	qhdr_write(npu, q, tx_req, 0);
	qhdr_write(npu, q, write_idx, wr);
	if (qhdr_read(npu, q, rx_req) == 1)
		npu_doorbell(npu);
	return 0;
}

/*
 * Read one message into npu->msg. Returns the number of words, 0 if the queue is
 * empty. After an error the queue cannot be used any more.
 */
static int npu_recv(struct qcom_npu *npu, int q)
{
	u32 *buf = npu->msg;
	void __iomem *data = npu->tcm + IPC_TCM_OFFSET + npu_q_start(q);
	u32 size = npu_q_size[q];
	u32 rd = qhdr_read(npu, q, read_idx);
	u32 wr = qhdr_read(npu, q, write_idx);
	u32 i, len, avail;

	if (rd >= size || wr >= size || !IS_ALIGNED(rd | wr, 4))
		return -EIO;
	if (rd == wr) {
		qhdr_write(npu, q, rx_req, 1);
		/* a reply queued before rx_req was visible raises no interrupt */
		wr = qhdr_read(npu, q, write_idx);
		if (rd == wr)
			return 0;
		if (wr >= size || !IS_ALIGNED(wr, 4))
			return -EIO;
	}

	avail = wr >= rd ? wr - rd : size - rd + wr;
	len = readl(data + rd);
	if (len < MSG_ARG * sizeof(u32) || !IS_ALIGNED(len, 4) ||
	    len > sizeof(npu->msg) || len > avail) {
		dev_err(npu->dev, "queue %d: bad message length %u\n", q, len);
		return -EIO;
	}
	/* The validated length is the first word. Don't fetch it from TCM twice. */
	buf[MSG_SIZE] = len;
	rd = npu_q_next(rd, size);
	for (i = 1; i < len / 4; i++) {
		buf[i] = readl(data + rd);
		rd = npu_q_next(rd, size);
	}
	qhdr_write(npu, q, rx_req, rd == wr);
	qhdr_write(npu, q, read_idx, rd);
	if (qhdr_read(npu, q, tx_req) == 1)
		npu_doorbell(npu);
	return i;
}

/* ---- interrupts ---- */

/* The firmware is beyond help. Wakes every waiter, whoever is first recovers. */
static void npu_fault(struct qcom_npu *npu)
{
	WRITE_ONCE(npu->dead, true);
	complete(&npu->reply_done);
	complete(&npu->rsc_down);
	complete(&npu->rsc_up);
	queue_work(system_dfl_long_wq, &npu->recover_work);
}

static void npu_recover_work(struct work_struct *work)
{
	struct qcom_npu *npu = container_of(work, struct qcom_npu, recover_work);

	guard(mutex)(&npu->lock);
	if (READ_ONCE(npu->dead))
		npu_recover(npu);
}

/* Read all messages and hand the expected reply to npu_exec() */
static void npu_receive(struct qcom_npu *npu)
{
	u32 *msg = npu->msg;
	int words;

	guard(mutex)(&npu->rx_lock);
	while ((words = npu_recv(npu, Q_APPS_RSP)) > 0) {
		if (npu->want_type && msg[MSG_TYPE] == npu->want_type &&
		    msg[MSG_TRANS_ID] == npu->trans_id) {
			memcpy(npu->reply, msg, words * sizeof(u32));
			npu->reply_words = words;
			npu->want_type = 0;
			complete(&npu->reply_done);
		} else if (msg[MSG_TYPE] == IPC_MSG_GENERAL_NOTIFY) {
			/* id, number of parameters, network, parameters */
			if (words > MSG_ARG + 3 && msg[MSG_ARG] == NPU_NOTIFY_DCVS_MODE)
				WRITE_ONCE(npu->dcvs, msg[MSG_ARG + 3]);
			dev_dbg(npu->dev, "notification %#x\n",
				words > MSG_ARG ? msg[MSG_ARG] : 0);
		} else {
			/* for example the late reply to a command given up on */
			dev_info_ratelimited(npu->dev, "dropped message %#x status %#x id %u\n",
					     msg[MSG_TYPE], msg[MSG_STATUS],
					     msg[MSG_TRANS_ID]);
		}
	}
	if (words < 0)
		npu_fault(npu);
}

/*
 * The line is edge triggered. A new edge while the thread runs makes it run
 * again, which IRQF_ONESHOT would leave to the interrupt controller.
 */
static irqreturn_t npu_ipc_irq(int irq, void *data)
{
	return IRQ_WAKE_THREAD;
}

static irqreturn_t npu_ipc_thread(int irq, void *data)
{
	npu_receive(data);
	return IRQ_HANDLED;
}

static irqreturn_t npu_general_irq(int irq, void *data)
{
	struct qcom_npu *npu = data;
	u32 sts = readl(npu->cc + NPU_CC_GENERAL_IRQ_STATUS);
	u32 ack = readl(npu->cc + NPU_CC_CPC_RSC_CTRL);

	sts &= RSC_SHUTDOWN_REQ | RSC_BRINGUP_REQ;
	if (!sts)
		return IRQ_NONE;
	if (sts & RSC_SHUTDOWN_REQ)
		ack |= RSC_SHUTDOWN_ACK_EN;
	if (sts & RSC_BRINGUP_REQ)
		ack |= RSC_BRINGUP_ACK_EN;
	writel(ack, npu->cc + NPU_CC_CPC_RSC_CTRL);
	writel(sts, npu->cc + NPU_CC_GENERAL_IRQ_CLEAR);
	if (sts & RSC_SHUTDOWN_REQ)
		complete(&npu->rsc_down);
	if (sts & RSC_BRINGUP_REQ)
		complete(&npu->rsc_up);
	return IRQ_HANDLED;
}

static irqreturn_t npu_error_irq(int irq, void *data)
{
	struct qcom_npu *npu = data;
	u32 sts = readl(npu->cc + NPU_CC_ERROR_IRQ_STATUS);

	if (!sts)
		return IRQ_NONE;
	writel(sts, npu->cc + NPU_CC_ERROR_IRQ_CLEAR);
	dev_err_ratelimited(npu->dev, "error interrupt, status %#x\n", sts);
	npu_fault(npu);
	return IRQ_HANDLED;
}

static irqreturn_t npu_wdog_irq(int irq, void *data)
{
	struct qcom_npu *npu = data;
	u32 sts = readl(npu->cc + NPU_CC_WDOG_BITE_IRQ_STATUS);

	/* an edge from the last power off may be replayed when we enable it */
	if (!sts)
		return IRQ_NONE;
	dev_err_ratelimited(npu->dev, "firmware watchdog bite, status %#x\n", sts);
	WRITE_ONCE(npu->bitten, true);
	npu_fault(npu);
	return IRQ_HANDLED;
}

static void npu_irqs_on(struct qcom_npu *npu)
{
	u32 mask = RSC_SHUTDOWN_REQ | RSC_BRINGUP_REQ;
	int i;

	writel(mask, npu->cc + NPU_CC_GENERAL_IRQ_CLEAR);
	writel(readl(npu->cc + NPU_CC_GENERAL_IRQ_OWNER) | mask,
	       npu->cc + NPU_CC_GENERAL_IRQ_OWNER);
	writel(readl(npu->cc + NPU_CC_GENERAL_IRQ_ENABLE) | mask,
	       npu->cc + NPU_CC_GENERAL_IRQ_ENABLE);
	for (i = 0; i < IRQ_NUM; i++)
		enable_irq(npu->irq[i]);
}

static void npu_irqs_off(struct qcom_npu *npu)
{
	u32 mask = RSC_SHUTDOWN_REQ | RSC_BRINGUP_REQ;
	int i;

	for (i = 0; i < IRQ_NUM; i++)
		disable_irq(npu->irq[i]);
	writel(readl(npu->cc + NPU_CC_GENERAL_IRQ_ENABLE) & ~mask,
	       npu->cc + NPU_CC_GENERAL_IRQ_ENABLE);
	writel(readl(npu->cc + NPU_CC_GENERAL_IRQ_OWNER) & ~mask,
	       npu->cc + NPU_CC_GENERAL_IRQ_OWNER);
	writel(mask, npu->cc + NPU_CC_GENERAL_IRQ_CLEAR);
}

/* ---- firmware ---- */

void npu_cmd_init(struct npu_cmd *cmd, u32 type, u32 args)
{
	cmd->size = struct_size(cmd, arg, args);
	cmd->type = type;
	cmd->flags = 0;
}

/*
 * The firmware acknowledges in a register, not with a message. An error interrupt
 * does not end the wait: the firmware may still be able to power down.
 * -EREMOTEIO means that it refused, any other error that it does not work.
 */
static int npu_notify_power(struct qcom_npu *npu, u32 level, u32 when)
{
	DEFINE_RAW_FLEX(struct npu_cmd, cmd, arg, 2);
	u32 val;
	int ret;

	npu_cmd_init(cmd, IPC_CMD_NOTIFY_PWR, 2);
	cmd->arg[0] = level;
	cmd->arg[1] = when;

	val = readl(npu->core + NPU_FW_CTRL_STATUS);
	writel(val & ~(FW_PWR_NOTIFY_DONE | FW_PWR_NOTIFY_ERR),
	       npu->core + NPU_FW_CTRL_STATUS);
	readl(npu->core + NPU_FW_CTRL_STATUS);

	scoped_guard(mutex, &npu->rx_lock)
		cmd->trans_id = ++npu->trans_id;
	ret = npu_send(npu, Q_CMD_HIGH, cmd);
	if (ret)
		return ret;
	ret = readl_poll_timeout(npu->core + NPU_FW_CTRL_STATUS, val,
				 (val & (FW_PWR_NOTIFY_DONE | FW_PWR_NOTIFY_ERR)) ||
				 READ_ONCE(npu->bitten),
				 100, NPU_ACK_TIMEOUT_MS * 1000);
	if (ret)
		return ret;
	if (val & FW_PWR_NOTIFY_ERR)
		return -EREMOTEIO;
	return val & FW_PWR_NOTIFY_DONE ? 0 : -EIO;
}

/*
 * Tell the firmware about a power change and wait for the DSP's power
 * controller to ask for it. That request is acknowledged by npu_general_irq().
 */
static int npu_change_power(struct qcom_npu *npu, u32 level, u32 when,
			    struct completion *rsc)
{
	int ret;

	writel(RSC_BRINGUP_ACK_EN | RSC_SHUTDOWN_ACK_EN,
	       npu->cc + NPU_CC_CPC_RSC_CTRL);
	reinit_completion(rsc);
	ret = npu_notify_power(npu, level, when);
	if (ret)
		return ret;
	/* a fault before reinit_completion() did not leave a wake-up behind */
	if (!READ_ONCE(npu->dead) &&
	    !wait_for_completion_timeout(rsc, msecs_to_jiffies(NPU_ACK_TIMEOUT_MS)))
		return -ETIMEDOUT;
	return READ_ONCE(npu->dead) ? -EIO : 0;
}

/*
 * PAS shutdown resets the NPU clock controller. Switch the clocks and the GDSC
 * off first, so that the clock driver saves its RCG settings before they are
 * lost. TrustZone still needs the path to memory.
 */
static void npu_pas_stop(struct qcom_npu *npu)
{
	int ret;

	npu_power_off(npu);
	npu_set_bw(npu, NPU_IDLE_MBPS);
	ret = qcom_pas_shutdown(NPU_PAS_ID);
	if (ret)
		dev_err(npu->dev, "PAS shutdown failed: %d\n", ret);
	icc_set_bw(npu->mem_path, 0, 0);
	npu->state = NPU_UNLOADED;
	npu->caps_valid = false;
}

/* Power up and prepare everything the firmware reads when it starts */
static int npu_prepare(struct qcom_npu *npu)
{
	int ret = npu_power_on(npu);

	if (ret)
		return ret;
	/* the block may have been left powered, start from known registers */
	writel(RSC_BRINGUP_ACK_EN | RSC_SHUTDOWN_ACK_EN,
	       npu->cc + NPU_CC_CPC_RSC_CTRL);
	writel(0, npu->core + NPU_FW_CTRL_STATUS);
	writel(0, npu->core + NPU_HOST_CTRL_VALUE);
	writel(0, npu->core + NPU_FW_TO_HOST_EVENT);
	writel(0, npu->core + NPU_HOST_CTRL_STATUS);
	npu_queues_init(npu);
	npu->dead = false;
	npu->bitten = false;
	npu->dcvs = 0;
	return 0;
}

/*
 * Stop a firmware that does not behave. The order matters: ask it to power down
 * if it can still listen, else give the DSP time to finish its own crash
 * handling; interrupts off; clocks and GDSC off; PAS shutdown. Only then nothing
 * accesses the buffers any more and they can go. The next user starts it again.
 */
void npu_recover(struct qcom_npu *npu)
{
	u32 val;

	lockdep_assert_held(&npu->lock);
	if (npu->state != NPU_ENABLED)
		return;

	dev_warn(npu->dev, "stopping the firmware, status %#x, debug %#x\n",
		 readl(npu->core + NPU_FW_CTRL_STATUS),
		 readl(npu->core + NPU_FW_DEBUG_DATA));
	WRITE_ONCE(npu->dead, true);
	if (READ_ONCE(npu->bitten) ||
	    npu_notify_power(npu, PWRLEVEL_OFF, PWR_PRE_NOTIFY) ||
	    readl_poll_timeout(npu->cpc, val, !(val & NPU_CPC_PWR_ON), 10000, 500000))
		msleep(500);
	npu_irqs_off(npu);
	npu->dead = false;
	npu_pas_stop(npu);
	npu_networks_lost(npu);
}

/* ---- power levels ---- */

/*
 * Change the clocks between the two notifications that the firmware wants. With an
 * error the firmware does not work any more. It may end at a lower level than asked.
 */
static int npu_change_clocks(struct qcom_npu *npu, unsigned int level)
{
	int ret;

	ret = npu_notify_power(npu, npu_levels[level].fw, PWR_PRE_NOTIFY);
	if (ret == -EREMOTEIO) {
		dev_warn(npu->dev, "firmware refuses level %s\n", npu_levels[level].name);
		if (level > npu->level) {
			npu->level_limit = npu->level;
			return 0;
		}
		/* down is always safe */
	} else if (ret) {
		return ret;
	}

	if (npu_set_clocks(npu, level)) {
		/* nobody knows what runs at which rate now */
		npu->level_limit = 0;
		ret = npu_set_clocks(npu, 0);
		if (ret)
			return ret;
		dev_warn(npu->dev, "staying at the lowest level\n");
		ret = npu_notify_power(npu, npu_levels[0].fw, PWR_PRE_NOTIFY);
		if (ret && ret != -EREMOTEIO)
			return ret;
	}
	ret = npu_notify_power(npu, npu_levels[npu->level].fw, PWR_POST_NOTIFY);
	return ret == -EREMOTEIO ? 0 : ret;
}

/*
 * More voltage comes before a higher rate, less voltage after a lower one. With an
 * error the firmware has been stopped and all networks are lost.
 */
static int npu_set_level(struct qcom_npu *npu, unsigned int level, bool busy)
{
	int ret = 0;

	lockdep_assert_held(&npu->lock);
	if (level > npu->level) {
		ret = npu_set_cx(npu, npu_levels[level].cx);
		if (ret) {
			dev_err(npu->dev, "no voltage for level %s: %d\n",
				npu_levels[level].name, ret);
			level = npu->level;
			npu->level_limit = level;
		}
	}
	if (busy && (!npu->busy || level > npu->level))
		npu_set_bw(npu, npu_levels[level].mbps);

	if (level != npu->level) {
		unsigned int old = npu->level;

		ret = npu_change_clocks(npu, level);
		if (ret) {
			dev_err(npu->dev, "cannot change from level %s to %s: %d\n",
				npu_levels[old].name, npu_levels[level].name, ret);
			npu_recover(npu);
			return ret;
		}
	}

	npu_set_cx(npu, npu_levels[npu->level].cx);
	if (busy || npu->busy)
		npu_set_bw(npu, busy ? npu_levels[npu->level].mbps : NPU_IDLE_MBPS);
	npu->busy = busy;
	return 0;
}

/* How far the temperature lets us go. Looked at before each job. */
static unsigned int npu_heat_limit(struct qcom_npu *npu)
{
	struct thermal_zone_device *tz = thermal_zone_get_zone_by_name("npu-thermal");
	unsigned int i;
	int temp;

	if (IS_ERR(tz) || thermal_zone_get_temp(tz, &temp)) {
		dev_warn_once(npu->dev, "no temperature, going slow\n");
		return 1;	/* SVS */
	}
	for (i = 0; i < ARRAY_SIZE(npu_heat); i++)
		if (temp >= npu_heat[i].temp -
			    (npu->heat && npu->heat <= i + 1 ? NPU_HEAT_HYST : 0))
			break;
	i = i < ARRAY_SIZE(npu_heat) ? i + 1 : 0;
	if (i != npu->heat)
		dev_info(npu->dev, "%d mC, %s\n", temp, i ? "slowing down" : "full speed again");
	npu->heat = i;
	return i ? npu_heat[i - 1].level : ARRAY_SIZE(npu_levels) - 1;
}

/*
 * Go to the level for jobs, for the holder of npu_get(). An error means that the
 * firmware was stopped; a job at a lower level than wanted is not an error.
 */
int npu_boost(struct qcom_npu *npu)
{
	unsigned int level = npu_level_index(READ_ONCE(max_level));
	u32 dcvs = READ_ONCE(npu->dcvs);

	lockdep_assert_held(&npu->lock);
	/* npu_exec() deals with a firmware that is broken or off */
	if (npu->state != NPU_ENABLED || READ_ONCE(npu->dead) || npu->fixed)
		return 0;

	level = min3(level, npu->level_limit, npu_heat_limit(npu));
	/* the firmware counts levels from 1; other values mean no limit */
	if (dcvs && dcvs <= ARRAY_SIZE(npu_levels))
		level = min(level, dcvs - 1);
	if (level == npu->level && npu->busy)
		return 0;
	return npu_set_level(npu, level, true);
}

/* Changing the level takes time, so wait a little for the next job */
void npu_boost_end(struct qcom_npu *npu)
{
	lockdep_assert_held(&npu->lock);
	npu->idle_at = jiffies + msecs_to_jiffies(NPU_IDLE_MS);
	mod_delayed_work(system_dfl_wq, &npu->idle_work, msecs_to_jiffies(NPU_IDLE_MS));
}

static void npu_idle_work(struct work_struct *work)
{
	struct qcom_npu *npu = container_of(work, struct qcom_npu, idle_work.work);

	guard(mutex)(&npu->lock);
	/* after a later job this work is queued again */
	if (npu->state == NPU_ENABLED && npu->busy && !npu->hold &&
	    !READ_ONCE(npu->dead) && time_after_eq(jiffies, npu->idle_at))
		npu_set_level(npu, 0, false);
}

/*
 * Power down and leave the firmware ready for a quick start. With a network loaded,
 * which only system suspend does, it is stopped completely instead: it might
 * remember the network after a warm start, but the buffer and the id get reused.
 */
void npu_fw_stop(struct qcom_npu *npu)
{
	u32 val;
	int ret;

	lockdep_assert_held(&npu->lock);
	if (npu->state != NPU_ENABLED)
		return;
	/* so that the next start finds low rates */
	if (npu->busy && !READ_ONCE(npu->dead) && npu_set_level(npu, 0, false))
		return;

	ret = READ_ONCE(npu->dead) ? -EIO :
	      npu_change_power(npu, PWRLEVEL_OFF, PWR_PRE_NOTIFY, &npu->rsc_down);
	/* the interrupt is only the request, wait for the power off */
	if (!ret)
		ret = readl_poll_timeout(npu->cpc, val,
					 !(val & NPU_CPC_PWR_ON) ||
					 READ_ONCE(npu->dead),
					 10000, NPU_ACK_TIMEOUT_MS * 1000);
	if (ret || READ_ONCE(npu->dead)) {
		dev_warn(npu->dev, "firmware did not power down: %d\n", ret);
		npu_recover(npu);
		return;
	}
	npu_irqs_off(npu);
	if (npu_networks_alive(npu)) {
		npu_pas_stop(npu);
		npu_networks_lost(npu);
	} else {
		npu_power_off(npu);
		npu->state = NPU_LOADED;
	}
}

/* Give the firmware back to TrustZone */
void npu_fw_unload(struct qcom_npu *npu)
{
	npu_fw_stop(npu);
	if (npu->state == NPU_LOADED)
		npu_pas_stop(npu);
}

static int npu_start_warm(struct qcom_npu *npu)
{
	int ret = npu_prepare(npu);

	if (ret)
		return ret;
	npu_irqs_on(npu);
	npu->state = NPU_ENABLED;
	ret = npu_change_power(npu, npu_levels[0].fw, PWR_POST_NOTIFY, &npu->rsc_up);
	if (ret)
		npu_recover(npu);
	return ret;
}

static int npu_start_cold(struct qcom_npu *npu)
{
	const struct firmware *fw;
	phys_addr_t reloc;
	u32 val;
	int ret;

	ret = request_firmware(&fw, npu->fw_name, npu->dev);
	if (ret)
		return ret;
	ret = npu_prepare(npu);
	if (ret)
		goto out_fw;

	ret = qcom_mdt_pas_load(npu->pas, fw, npu->fw_name, &reloc);
	if (ret) {
		dev_err(npu->dev, "cannot load firmware: %d\n", ret);
		goto err_metadata;
	}
	ret = qcom_pas_prepare_and_auth_reset(npu->pas);
	if (ret) {
		dev_err(npu->dev, "firmware not accepted: %d\n", ret);
		goto err_metadata;
	}
	qcom_pas_metadata_release(npu->pas);

	ret = readl_poll_timeout(npu->core + NPU_FW_CTRL_STATUS, val,
				 val & FW_MAIN_THREAD_READY, 10000, 10000000);
	if (ret) {
		dev_err(npu->dev, "firmware not ready, status %#x, debug %#x\n",
			val, readl(npu->core + NPU_FW_DEBUG_DATA));
		npu_pas_stop(npu);
		goto out_fw;
	}

	npu_irqs_on(npu);
	npu->state = NPU_ENABLED;
	ret = npu_notify_power(npu, npu_levels[0].fw, PWR_POST_NOTIFY);
	if (ret) {
		dev_err(npu->dev, "power level not acknowledged: %d\n", ret);
		npu_recover(npu);
	}
	goto out_fw;

err_metadata:
	qcom_pas_metadata_release(npu->pas);
	npu_power_off(npu);
out_fw:
	release_firmware(fw);
	return ret;
}

static int npu_fw_start(struct qcom_npu *npu)
{
	ktime_t start = ktime_get();
	bool warm;
	int ret;

	/* the recovery work may not have run yet */
	if (npu->state == NPU_ENABLED && READ_ONCE(npu->dead))
		npu_recover(npu);
	if (npu->state == NPU_ENABLED)
		return 0;
	if (npu->state == NPU_LOADED && READ_ONCE(npu->force_cold))
		npu_fw_unload(npu);

	warm = npu->state == NPU_LOADED;
	if (warm) {
		ret = npu_start_warm(npu);
		if (ret) {
			dev_warn(npu->dev, "warm start failed: %d\n", ret);
			if (npu->state != NPU_UNLOADED)
				return ret;	/* no power */
			warm = false;
		}
	}
	if (!warm) {
		ret = npu_start_cold(npu);
		if (ret)
			return ret;
	}
	/* the start was done with more */
	if (!npu->fixed)
		npu_set_cx(npu, npu_levels[0].cx);
	dev_info(npu->dev, "firmware ready after %lld ms, %s start\n",
		 ktime_ms_delta(ktime_get(), start), warm ? "warm" : "cold");
	return 0;
}

/*
 * Lock the NPU with the firmware running. The runtime PM reference comes before
 * the lock, because the suspend callback takes the lock. It only keeps the
 * firmware from being stopped; starting it is up to us, since recovery and system
 * suspend stop it behind the back of runtime PM.
 */
int npu_get(struct qcom_npu *npu)
{
	int ret;

	for (;;) {
		ret = wait_event_interruptible(npu->resumed,
					       !READ_ONCE(npu->suspended));
		if (ret)
			return ret;
		ret = pm_runtime_resume_and_get(npu->dev);
		if (ret < 0)
			return ret;
		if (mutex_lock_interruptible(&npu->lock)) {
			ret = -ERESTARTSYS;
			break;
		}
		if (!npu->suspended) {
			ret = npu_fw_start(npu);
			if (!ret)
				return 0;
			mutex_unlock(&npu->lock);
			break;
		}
		mutex_unlock(&npu->lock);
		pm_runtime_put_autosuspend(npu->dev);
	}
	pm_runtime_put_autosuspend(npu->dev);
	return ret;
}

void npu_put(struct qcom_npu *npu)
{
	mutex_unlock(&npu->lock);
	pm_runtime_put_autosuspend(npu->dev);
}

/*
 * Send a command and wait for its reply, which is left in npu->reply. Returns the
 * number of words, at least min_words. After an error the firmware has been
 * stopped, so it does not use any buffer, and all networks are lost.
 */
int npu_exec(struct qcom_npu *npu, struct npu_cmd *cmd, u32 reply, u32 min_words)
{
	unsigned int timeout = NPU_CMD_TIMEOUT_MS;
	int ret, words;

	lockdep_assert_held(&npu->lock);
	if (npu->state != NPU_ENABLED)
		return -EIO;

	if (READ_ONCE(npu->inject_timeout)) {
		WRITE_ONCE(npu->inject_timeout, false);
		dev_info(npu->dev, "ignoring the reply to the next command\n");
		reply = 0;
		timeout = 100;
	}

	reinit_completion(&npu->reply_done);
	scoped_guard(mutex, &npu->rx_lock) {
		cmd->trans_id = ++npu->trans_id;
		npu->want_type = reply;
		npu->reply_words = 0;
	}
	ret = READ_ONCE(npu->dead) ? -EIO : npu_send(npu, Q_APPS_EXEC, cmd);
	/* if nothing came, look once more in case a doorbell was lost */
	if (!ret && !wait_for_completion_timeout(&npu->reply_done,
						 msecs_to_jiffies(timeout)))
		npu_receive(npu);
	scoped_guard(mutex, &npu->rx_lock) {
		npu->want_type = 0;
		words = npu->reply_words;
	}
	if (words && words >= min_words)
		return words;

	if (!ret)
		ret = words || READ_ONCE(npu->dead) ? -EIO : -ETIMEDOUT;
	dev_err(npu->dev, "command %#x failed: %d\n", cmd->type, ret);
	npu_recover(npu);
	return ret;
}

/* Returns the number of words in npu->reply; its status says if they are valid */
int npu_get_property(struct qcom_npu *npu, u32 id)
{
	DEFINE_RAW_FLEX(struct npu_cmd, cmd, arg, 3 + NPU_NUM_CAPS);

	npu_cmd_init(cmd, IPC_CMD_GET_PROPERTY, 3 + NPU_NUM_CAPS);
	cmd->arg[0] = id;
	cmd->arg[1] = NPU_NUM_CAPS;
	return npu_exec(npu, cmd, IPC_MSG_GET_PROPERTY_DONE, MSG_ARG);
}

int npu_ping(struct qcom_npu *npu)
{
	DEFINE_RAW_FLEX(struct npu_cmd, cmd, arg, 1);
	int ret;

	npu_cmd_init(cmd, IPC_CMD_LOOPBACK, 1);
	cmd->arg[0] = 0x0a5a5a5a;
	ret = npu_exec(npu, cmd, IPC_MSG_LOOPBACK_DONE, MSG_ARG + 1);
	if (ret < 0)
		return ret;
	return !npu->reply[MSG_STATUS] && npu->reply[MSG_ARG] == cmd->arg[0] ? 0 : -EIO;
}

void npu_state_print(struct qcom_npu *npu, struct seq_file *s)
{
	static const char * const names[] = { "unloaded", "loaded", "enabled" };
	int i;

	guard(mutex)(&npu->lock);
	seq_printf(s, "firmware %s powered %d dead %d suspended %d client %d jobs %d\n",
		   names[npu->state], npu->powered, READ_ONCE(npu->dead),
		   npu->suspended, atomic_read(&npu->client), atomic_read(&npu->num_jobs));
	for (i = 0; i < NPU_MAX_NETWORKS; i++)
		if (npu->networks[i].used)
			seq_printf(s, "network %d handle %#x %s\n", i + 1,
				   npu->networks[i].hdl,
				   npu->networks[i].alive ? "loaded" : "lost");
	if (!npu->powered)
		return;
	seq_printf(s, "level %s (%u) fixed %d busy %d limit %s heat %u dcvs %#x system cache %d\n",
		   npu_levels[npu->level].name, npu_levels[npu->level].fw, npu->fixed, npu->busy,
		   npu_levels[npu->level_limit].name, npu->heat, READ_ONCE(npu->dcvs),
		   !!npu->llcc);
	for (i = 0; i < 16; i++)
		seq_printf(s, "gpr%-2d %08x%s", i, readl(npu->core + 0x100 + i * 4),
			   i % 4 == 3 ? "\n" : "  ");
	for (i = 0; i < Q_NUM; i++)
		seq_printf(s, "queue %d type %08x rd %u wr %u rx_req %u tx_req %u\n", i,
			   qhdr_read(npu, i, type), qhdr_read(npu, i, read_idx),
			   qhdr_read(npu, i, write_idx), qhdr_read(npu, i, rx_req),
			   qhdr_read(npu, i, tx_req));
	/* the settings in the hardware, not what the clock framework remembers */
	seq_printf(s, "rcg core %08x lmh %08x cal_hm0 %08x cal_hm1 %08x xo cbcr %08x\n",
		   readl(npu->cc + 0x1014), readl(npu->cc + 0x1064),
		   readl(npu->cc + 0x1104), readl(npu->cc + 0x1144),
		   readl(npu->cc + 0x1410));
	seq_printf(s, "pll0 mode %08x pll1 mode %08x\n",
		   readl(npu->cc + NPU_CC_PLL0_MODE), readl(npu->cc + NPU_CC_PLL1_MODE));
	for (i = 0; i < ARRAY_SIZE(npu_clks); i++)
		seq_printf(s, "%-18s %lu\n", npu_clks[i].name,
			   clk_get_rate(npu->clks[i].clk));
}

/* ---- resources ---- */

static void npu_qmp_put(void *data)
{
	qmp_put(data);
}

int npu_fw_init(struct qcom_npu *npu)
{
	static const struct {
		const char *name;
		irq_handler_t handler, thread;
	} irqs[IRQ_NUM] = {
		[IRQ_IPC] = { "ipc", npu_ipc_irq, npu_ipc_thread },
		[IRQ_GENERAL] = { "general", npu_general_irq },
		[IRQ_ERROR] = { "error", npu_error_irq },
		[IRQ_WDOG] = { "wdog", npu_wdog_irq },
	};
	static const char * const pd_names[] = { "cx", "core" };
	static const struct dev_pm_domain_attach_data pd_data = {
		.pd_names = pd_names,
		.num_pd_names = 2,
		.pd_flags = PD_FLAG_NO_DEV_LINK,
	};
	struct device *dev = npu->dev;
	struct platform_device *pdev = to_platform_device(dev);
	struct iommu_domain *domain = iommu_get_domain_for_dev(dev);
	struct resource *res, mem;
	int i, ret;

	/*
	 * A network can contain any address. Without translation that would be
	 * physical memory, for everyone who may open the accel node.
	 */
	if (!domain || !(domain->type & __IOMMU_DOMAIN_PAGING))
		return dev_err_probe(dev, -EINVAL,
				     "needs an IOMMU that translates (iommu.passthrough=0)\n");
	if (!qcom_pas_is_available())
		return -EPROBE_DEFER;

	mutex_init(&npu->lock);
	mutex_init(&npu->net_lock);
	mutex_init(&npu->rx_lock);
	init_completion(&npu->reply_done);
	init_completion(&npu->rsc_down);
	init_completion(&npu->rsc_up);
	init_waitqueue_head(&npu->resumed);
	INIT_WORK(&npu->recover_work, npu_recover_work);
	INIT_DELAYED_WORK(&npu->idle_work, npu_idle_work);

	res = platform_get_resource_byname(pdev, IORESOURCE_MEM, "tcm");
	npu->tcm = devm_ioremap_resource(dev, res);
	if (IS_ERR(npu->tcm))
		return PTR_ERR(npu->tcm);
	npu->tcm_phys = res->start;
	npu->core = devm_platform_ioremap_resource_byname(pdev, "core");
	if (IS_ERR(npu->core))
		return PTR_ERR(npu->core);
	/* shared with the clock controller driver: map without claiming */
	res = platform_get_resource_byname(pdev, IORESOURCE_MEM, "cc");
	npu->cc = res ? devm_ioremap(dev, res->start, resource_size(res)) : NULL;
	res = platform_get_resource_byname(pdev, IORESOURCE_MEM, "apss");
	npu->apss = res ? devm_ioremap(dev, res->start, resource_size(res)) : NULL;
	/* one register inside the TCSR block that the hwspinlock driver claims */
	res = platform_get_resource_byname(pdev, IORESOURCE_MEM, "cpc");
	npu->cpc = res ? devm_ioremap(dev, res->start, resource_size(res)) : NULL;
	if (!npu->cc || !npu->apss || !npu->cpc)
		return dev_err_probe(dev, -EINVAL, "missing registers\n");

	ret = of_property_read_string(dev->of_node, "firmware-name", &npu->fw_name);
	if (ret)
		return dev_err_probe(dev, ret, "no firmware-name\n");

	ret = of_reserved_mem_region_to_resource(dev->of_node, 0, &mem);
	if (ret)
		return dev_err_probe(dev, ret, "no memory region\n");
	npu->pas = devm_qcom_pas_context_alloc(dev, NPU_PAS_ID, mem.start,
					       resource_size(&mem));
	if (IS_ERR(npu->pas))
		return PTR_ERR(npu->pas);

	for (i = 0; i < ARRAY_SIZE(npu_clks); i++)
		npu->clks[i].id = npu_clks[i].name;
	ret = devm_clk_bulk_get(dev, ARRAY_SIZE(npu->clks), npu->clks);
	if (ret)
		return dev_err_probe(dev, ret, "clocks\n");

	npu->resets[0].id = "dpm_temp";
	npu->resets[1].id = "llm_temp";
	npu->resets[2].id = "llm_curr";
	ret = devm_reset_control_bulk_get_exclusive(dev, ARRAY_SIZE(npu->resets),
						    npu->resets);
	if (ret)
		return dev_err_probe(dev, ret, "resets\n");

	npu->mem_path = devm_of_icc_get(dev, "npu-mem");
	if (IS_ERR(npu->mem_path))
		return dev_err_probe(dev, PTR_ERR(npu->mem_path), "npu-mem path\n");
	npu->cfg_path = devm_of_icc_get(dev, "cpu-cfg");
	if (IS_ERR(npu->cfg_path))
		return dev_err_probe(dev, PTR_ERR(npu->cfg_path), "cpu-cfg path\n");

	npu->qmp = qmp_get(dev);
	if (IS_ERR(npu->qmp))
		return dev_err_probe(dev, PTR_ERR(npu->qmp), "AOP mailbox\n");
	ret = devm_add_action_or_reset(dev, npu_qmp_put, npu->qmp);
	if (ret)
		return ret;

	ret = devm_pm_domain_attach_list(dev, &pd_data, &npu->pds);
	if (ret < 0)
		return dev_err_probe(dev, ret, "power domains\n");

	for (i = 0; i < IRQ_NUM; i++) {
		npu->irq[i] = platform_get_irq_byname(pdev, irqs[i].name);
		if (npu->irq[i] < 0)
			return npu->irq[i];
		ret = devm_request_threaded_irq(dev, npu->irq[i], irqs[i].handler,
						irqs[i].thread, IRQF_NO_AUTOEN,
						dev_name(dev), npu);
		if (ret)
			return dev_err_probe(dev, ret, "%s irq\n", irqs[i].name);
	}
	return 0;
}
