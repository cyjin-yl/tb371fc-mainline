// SPDX-License-Identifier: GPL-2.0-only
/*
 * Qualcomm SM8250 NPU (NPU v2, "msm_npu" downstream): bring-up driver.
 *
 * Powers the block, lets TrustZone authenticate and start the firmware (PAS
 * 23) and talks to it through the HFI queues in TCM. The sequence and register
 * layout follow the GPL-2.0 downstream driver:
 *   Copyright (c) 2017-2021, The Linux Foundation. All rights reserved.
 *
 * There is no user interface for running networks yet, only debugfs:
 *   npu/power  1/0: power the block without starting firmware
 *   npu/boot   1/0: start or stop the firmware
 *   npu/ping   write: send a loopback command and wait for the reply
 *   npu/props  ask the firmware for its version and capabilities
 *   npu/state  registers and queue indices
 */
#include <linux/bitfield.h>
#include <linux/clk.h>
#include <linux/completion.h>
#include <linux/debugfs.h>
#include <linux/delay.h>
#include <linux/dma-mapping.h>
#include <linux/firmware.h>
#include <linux/firmware/qcom/qcom_pas.h>
#include <linux/interconnect.h>
#include <linux/interrupt.h>
#include <linux/io.h>
#include <linux/iopoll.h>
#include <linux/module.h>
#include <linux/of_reserved_mem.h>
#include <linux/platform_device.h>
#include <linux/pm_domain.h>
#include <linux/pm_runtime.h>
#include <linux/reset.h>
#include <linux/soc/qcom/mdt_loader.h>
#include <linux/soc/qcom/qcom_aoss.h>
#include <dt-bindings/power/qcom,rpmhpd.h>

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

/* APSS shared block: doorbell to the NPU */
#define APSS_IPC_INTERRUPT_1		0x10
#define   APSS_IPC_NPU			BIT(6)

/* TCSR: power state of the NPU's CPC (the DSP core's power controller) */
#define   NPU_CPC_PWR_ON			BIT(0)

/* HFI queues */
#define IPC_TCM_OFFSET			0x18000
#define QTBL_VERSION			0x87654321
#define QHDR_TYPE			0x01010000
#define NPU_IPC_BUF_WORDS		1024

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

#define IPC_CMD_LOOPBACK		0x00000008
#define IPC_CMD_NOTIFY_PWR		0x0000000b
#define IPC_CMD_GET_PROPERTY		0x0000000d
#define IPC_MSG_LOOPBACK_DONE		0x00010005
#define IPC_MSG_GET_PROPERTY_DONE	0x00010009
#define NPU_PROP_WORDS			8
#define PWR_PRE_NOTIFY			1
#define PWR_POST_NOTIFY			2
#define PWRLEVEL_LOWSVS			1	/* lowest level in the downstream DT */
#define PWRLEVEL_OFF			0xffffffff

struct npu_cmd {
	u32 size, type, trans_id, flags;
	u32 arg[3 + NPU_PROP_WORDS];
};

#define NPU_CMD_SIZE(args)	(offsetof(struct npu_cmd, arg) + (args) * sizeof(u32))

struct npu_clk {
	const char *name;
	unsigned long rate;	/* at the lowest power level, 0: leave alone */
};

static const struct npu_clk npu_clks[] = {
	{ "xo" }, { "core", 100000000 },
	{ "cal_hm0", 300000000 }, { "cal_hm1", 300000000 },
	{ "cal_hm0_cdc", 300000000 }, { "cal_hm1_cdc", 300000000 },
	{ "axi" }, { "ahb" }, { "dma" },
	{ "llm", 100000000 }, { "llm_xo" },
	{ "llm_temp", 50000000 }, { "llm_curr", 50000000 },
	{ "dl_llm", 100000000 }, { "isense", 100000000 },
	{ "dpm", 100000000 }, { "dpm_xo" }, { "dl_dpm" }, { "rsc_xo" },
	{ "dpm_temp" },
	{ "cal_hm0_dpm_ip", 200000000 }, { "cal_hm1_dpm_ip", 200000000 },
	{ "s2p" }, { "bwmon" },
	{ "cal_hm0_perf_cnt" }, { "cal_hm1_perf_cnt" }, { "bto_core" },
	{ "dsp_core", 300000000 },
};

enum { IRQ_IPC, IRQ_GENERAL, IRQ_ERROR, IRQ_WDOG, IRQ_NUM };

struct qcom_npu {
	struct device *dev;
	void __iomem *tcm, *core, *cc, *apss, *cpc;
	phys_addr_t tcm_phys;
	struct clk_bulk_data clks[ARRAY_SIZE(npu_clks)];
	struct reset_control_bulk_data resets[3];
	struct dev_pm_domain_list *pds;
	struct icc_path *mem_path, *cfg_path;
	struct qmp *qmp;
	struct qcom_pas_context *pas;
	const char *fw_name;
	int irq[IRQ_NUM];
	struct dentry *debugfs;

	struct mutex lock;	/* power, firmware state and queues */
	bool powered, booted, dead;
	u32 trans_id;
	struct completion msg, rsc_down;
	u32 rx[NPU_IPC_BUF_WORDS];
};

/* ---- power ---- */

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
		ret = icc_set_bw(npu->mem_path, MBps_to_icc(100), MBps_to_icc(100));
	if (ret)
		goto err_icc;

	/* "cx" first, then the core GDSC */
	ret = dev_pm_genpd_set_performance_state(npu->pds->pd_devs[0],
						 RPMH_REGULATOR_LEVEL_TURBO);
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

	ret = clk_bulk_prepare_enable(ARRAY_SIZE(npu->clks), npu->clks);
	if (ret)
		goto err_resets;

	for (i = 0; i < ARRAY_SIZE(npu_clks); i++) {
		if (!npu_clks[i].rate)
			continue;
		ret = clk_set_rate(npu->clks[i].clk, npu_clks[i].rate);
		if (ret)
			dev_warn(npu->dev, "%s: cannot set %lu Hz: %d\n",
				 npu_clks[i].name, npu_clks[i].rate, ret);
	}

	npu->powered = true;
	return 0;

err_resets:
	reset_control_bulk_assert(ARRAY_SIZE(npu->resets), npu->resets);
err_pds:
	while (--i >= 0)
		pm_runtime_put_sync(npu->pds->pd_devs[i]);
	dev_pm_genpd_set_performance_state(npu->pds->pd_devs[0], 0);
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
	clk_bulk_disable_unprepare(ARRAY_SIZE(npu->clks), npu->clks);
	reset_control_bulk_assert(ARRAY_SIZE(npu->resets), npu->resets);
	for (i = npu->pds->num_pds - 1; i >= 0; i--)
		pm_runtime_put_sync(npu->pds->pd_devs[i]);
	dev_pm_genpd_set_performance_state(npu->pds->pd_devs[0], 0);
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

static int npu_send(struct qcom_npu *npu, int q, struct npu_cmd *cmd)
{
	void __iomem *data = npu->tcm + IPC_TCM_OFFSET + npu_q_start(q);
	u32 *p = (u32 *)cmd, size = npu_q_size[q];
	u32 rd = qhdr_read(npu, q, read_idx);
	u32 wr = qhdr_read(npu, q, write_idx);
	u32 i, space;

	if (rd >= size || wr >= size || !IS_ALIGNED(rd | wr, 4))
		return -EIO;
	space = wr >= rd ? size - (wr - rd) : rd - wr;
	if (space <= cmd->size)
		return -ENOSPC;

	cmd->trans_id = ++npu->trans_id;
	for (i = 0; i < cmd->size / 4; i++) {
		writel(p[i], data + wr);
		wr = (wr + 4) % size;
	}
	qhdr_write(npu, q, tx_req, 0);
	qhdr_write(npu, q, write_idx, wr);
	if (qhdr_read(npu, q, rx_req) == 1)
		npu_doorbell(npu);
	return 0;
}

/* Returns the number of words, 0 if the queue is empty */
static int npu_recv(struct qcom_npu *npu, int q)
{
	u32 *buf = npu->rx;
	void __iomem *data = npu->tcm + IPC_TCM_OFFSET + npu_q_start(q);
	u32 size = npu_q_size[q];
	u32 rd = qhdr_read(npu, q, read_idx);
	u32 wr = qhdr_read(npu, q, write_idx);
	u32 i, len;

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

	len = readl(data + rd);
	if (len < 5 * sizeof(u32) || !IS_ALIGNED(len, 4) ||
	    len > sizeof(npu->rx) || len > (wr + size - rd) % size) {
		dev_err(npu->dev, "queue %d: bad message length %u\n", q, len);
		WRITE_ONCE(npu->dead, true);
		return -EIO;
	}
	for (i = 0; i < len / 4; i++) {
		buf[i] = readl(data + rd);
		rd = (rd + 4) % size;
	}
	qhdr_write(npu, q, rx_req, rd == wr);
	qhdr_write(npu, q, read_idx, rd);
	if (qhdr_read(npu, q, tx_req) == 1)
		npu_doorbell(npu);
	return i;
}

/* ---- interrupts ---- */

static irqreturn_t npu_ipc_irq(int irq, void *data)
{
	struct qcom_npu *npu = data;

	complete(&npu->msg);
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
	WRITE_ONCE(npu->dead, true);
	complete(&npu->msg);
	complete(&npu->rsc_down);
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
	WRITE_ONCE(npu->dead, true);
	complete(&npu->msg);
	complete(&npu->rsc_down);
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

static int npu_notify_power(struct qcom_npu *npu, u32 level, u32 when)
{
	struct npu_cmd cmd = {
		.size = NPU_CMD_SIZE(2),
		.type = IPC_CMD_NOTIFY_PWR,
		.arg = { level, when },
	};
	u32 val;
	int ret;

	val = readl(npu->core + NPU_FW_CTRL_STATUS);
	writel(val & ~(FW_PWR_NOTIFY_DONE | FW_PWR_NOTIFY_ERR),
	       npu->core + NPU_FW_CTRL_STATUS);
	readl(npu->core + NPU_FW_CTRL_STATUS);

	ret = npu_send(npu, Q_CMD_HIGH, &cmd);
	if (ret)
		return ret;
	ret = readl_poll_timeout(npu->core + NPU_FW_CTRL_STATUS, val,
				 (val & (FW_PWR_NOTIFY_DONE | FW_PWR_NOTIFY_ERR)) ||
				 READ_ONCE(npu->dead), 10000, 5000000);
	if (ret)
		return ret;
	return val & FW_PWR_NOTIFY_DONE && !(val & FW_PWR_NOTIFY_ERR) ? 0 : -EIO;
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
	icc_set_bw(npu->mem_path, MBps_to_icc(100), MBps_to_icc(100));
	ret = qcom_pas_shutdown(NPU_PAS_ID);
	if (ret)
		dev_err(npu->dev, "PAS shutdown failed: %d\n", ret);
	icc_set_bw(npu->mem_path, 0, 0);
}

static void npu_stop(struct qcom_npu *npu)
{
	u32 val;
	int ret;

	if (!npu->booted)
		return;

	if (!READ_ONCE(npu->dead)) {
		reinit_completion(&npu->rsc_down);
		ret = npu_notify_power(npu, PWRLEVEL_OFF, PWR_PRE_NOTIFY);
		if (!ret && !wait_for_completion_timeout(&npu->rsc_down, 5 * HZ))
			ret = -ETIMEDOUT;
		/* the interrupt is only the request, wait for the power off */
		if (!ret)
			ret = readl_poll_timeout(npu->cpc, val,
						 !(val & NPU_CPC_PWR_ON) ||
						 READ_ONCE(npu->dead),
						 10000, 5000000);
		if (ret)
			dev_warn(npu->dev, "firmware did not shut down: %d\n", ret);
	}
	npu_irqs_off(npu);
	npu->booted = false;
	npu_pas_stop(npu);
}

static int npu_boot(struct qcom_npu *npu)
{
	const struct firmware *fw;
	ktime_t start = ktime_get();
	phys_addr_t reloc;
	u32 val;
	int ret;

	if (npu->booted)
		return 0;

	ret = request_firmware(&fw, npu->fw_name, npu->dev);
	if (ret)
		return ret;

	ret = npu_power_on(npu);
	if (ret)
		goto out_fw;

	/* the block may have been left powered, start from known registers */
	writel(RSC_BRINGUP_ACK_EN | RSC_SHUTDOWN_ACK_EN,
	       npu->cc + NPU_CC_CPC_RSC_CTRL);
	writel(0, npu->core + NPU_FW_CTRL_STATUS);
	writel(0, npu->core + NPU_HOST_CTRL_VALUE);
	writel(0, npu->core + NPU_FW_TO_HOST_EVENT);
	writel(0, npu->core + NPU_HOST_CTRL_STATUS);
	npu_queues_init(npu);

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

	npu->dead = false;
	ret = readl_poll_timeout(npu->core + NPU_FW_CTRL_STATUS, val,
				 val & FW_MAIN_THREAD_READY, 10000, 10000000);
	if (ret) {
		dev_err(npu->dev, "firmware not ready, status %#x, debug %#x\n",
			val, readl(npu->core + NPU_FW_DEBUG_DATA));
		goto err_shutdown;
	}

	npu_irqs_on(npu);
	npu->booted = true;
	dev_info(npu->dev, "firmware ready after %lld ms, status %#x\n",
		 ktime_ms_delta(ktime_get(), start), val);

	ret = npu_notify_power(npu, PWRLEVEL_LOWSVS, PWR_POST_NOTIFY);
	if (ret) {
		dev_err(npu->dev, "power level not acknowledged: %d\n", ret);
		npu_stop(npu);
	}
	goto out_fw;

err_shutdown:
	npu_pas_stop(npu);
	goto out_fw;
err_metadata:
	qcom_pas_metadata_release(npu->pas);
	npu_power_off(npu);
out_fw:
	release_firmware(fw);
	return ret;
}

/*
 * Send a command and wait for its reply, which is left in npu->rx. Returns the
 * number of words. Other messages are only logged.
 */
static int npu_exec(struct qcom_npu *npu, struct npu_cmd *cmd, u32 reply)
{
	unsigned long end = jiffies + 5 * HZ;
	int ret;

	if (!npu->booted)
		return -ENODEV;

	reinit_completion(&npu->msg);
	if (READ_ONCE(npu->dead))
		return -EIO;
	ret = npu_send(npu, Q_APPS_EXEC, cmd);
	if (ret)
		return ret;

	do {
		wait_for_completion_timeout(&npu->msg, HZ / 10);
		while ((ret = npu_recv(npu, Q_APPS_RSP)) > 0) {
			if (npu->rx[1] == reply && npu->rx[3] == cmd->trans_id)
				return ret;
			dev_info(npu->dev, "message %#x status %#x id %u, %d words\n",
				 npu->rx[1], npu->rx[2], npu->rx[3], ret);
		}
		if (ret < 0)
			return ret;
		if (READ_ONCE(npu->dead))
			return -EIO;
	} while (time_before(jiffies, end));

	return -ETIMEDOUT;
}

static int npu_ping(struct qcom_npu *npu)
{
	struct npu_cmd cmd = {
		.size = NPU_CMD_SIZE(1),
		.type = IPC_CMD_LOOPBACK,
		.arg = { 0x0a5a5a5a },
	};
	int ret = npu_exec(npu, &cmd, IPC_MSG_LOOPBACK_DONE);

	if (ret < 0)
		return ret;
	return ret >= 6 && !npu->rx[2] && npu->rx[5] == cmd.arg[0] ? 0 : -EIO;
}

/* ---- debugfs ---- */

static int npu_power_set(void *data, u64 val)
{
	struct qcom_npu *npu = data;

	guard(mutex)(&npu->lock);
	if (npu->booted)
		return -EBUSY;
	if (val)
		return npu_power_on(npu);
	npu_power_off(npu);
	return 0;
}

static int npu_power_get(void *data, u64 *val)
{
	*val = ((struct qcom_npu *)data)->powered;
	return 0;
}
DEFINE_DEBUGFS_ATTRIBUTE(npu_power_fops, npu_power_get, npu_power_set, "%llu\n");

static int npu_boot_set(void *data, u64 val)
{
	struct qcom_npu *npu = data;

	guard(mutex)(&npu->lock);
	if (val)
		return npu_boot(npu);
	npu_stop(npu);
	return 0;
}

static int npu_boot_get(void *data, u64 *val)
{
	*val = ((struct qcom_npu *)data)->booted;
	return 0;
}
DEFINE_DEBUGFS_ATTRIBUTE(npu_boot_fops, npu_boot_get, npu_boot_set, "%llu\n");

static int npu_ping_set(void *data, u64 val)
{
	struct qcom_npu *npu = data;

	guard(mutex)(&npu->lock);
	return npu_ping(npu);
}
DEFINE_DEBUGFS_ATTRIBUTE(npu_ping_fops, NULL, npu_ping_set, "%llu\n");

static int npu_props_show(struct seq_file *s, void *unused)
{
	static const struct { u32 id; const char *name; } props[] = {
		{ 0x1003, "hw_version" }, { 0x1004, "fw_version" },
		{ 0x1005, "fw_caps" }, { 0x1000, "dcvs_mode" },
		{ 0x1001, "dcvs_mode_max" }, { 0x1002, "clk_gating_mode" },
	};
	struct qcom_npu *npu = s->private;
	int i, j, ret;

	guard(mutex)(&npu->lock);
	for (i = 0; i < ARRAY_SIZE(props); i++) {
		struct npu_cmd cmd = {
			.size = NPU_CMD_SIZE(3 + NPU_PROP_WORDS),
			.type = IPC_CMD_GET_PROPERTY,
			.arg = { props[i].id, NPU_PROP_WORDS },
		};

		ret = npu_exec(npu, &cmd, IPC_MSG_GET_PROPERTY_DONE);
		seq_printf(s, "%#x %-17s", props[i].id, props[i].name);
		if (ret < 0) {
			seq_printf(s, "error %d\n", ret);
			continue;
		}
		seq_printf(s, "status %#x:", npu->rx[2]);
		for (j = 5; j < ret; j++)
			seq_printf(s, " %08x", npu->rx[j]);
		seq_putc(s, '\n');
	}
	return 0;
}
DEFINE_SHOW_ATTRIBUTE(npu_props);

static int npu_state_show(struct seq_file *s, void *unused)
{
	struct qcom_npu *npu = s->private;
	int i;

	guard(mutex)(&npu->lock);
	seq_printf(s, "powered %d booted %d dead %d\n", npu->powered,
		   npu->booted, npu->dead);
	if (!npu->powered)
		return 0;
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
	for (i = 0; i < ARRAY_SIZE(npu_clks); i++)
		seq_printf(s, "%-18s %lu\n", npu_clks[i].name,
			   clk_get_rate(npu->clks[i].clk));
	return 0;
}
DEFINE_SHOW_ATTRIBUTE(npu_state);

/* ---- probe ---- */

static void npu_qmp_put(void *data)
{
	qmp_put(data);
}

static int npu_probe(struct platform_device *pdev)
{
	static const struct {
		const char *name;
		irq_handler_t handler;
	} irqs[IRQ_NUM] = {
		[IRQ_IPC] = { "ipc", npu_ipc_irq },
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
	struct device *dev = &pdev->dev;
	struct resource *res, mem;
	struct qcom_npu *npu;
	int i, ret;

	if (!qcom_pas_is_available())
		return -EPROBE_DEFER;
	/* bring-up: compare the answer with images that are known to work */
	dev_info(dev, "PAS supported: npu %d adsp %d venus %d zap %d cdsp %d\n",
		 qcom_pas_supported(NPU_PAS_ID), qcom_pas_supported(1),
		 qcom_pas_supported(9), qcom_pas_supported(13),
		 qcom_pas_supported(18));

	npu = devm_kzalloc(dev, sizeof(*npu), GFP_KERNEL);
	if (!npu)
		return -ENOMEM;
	npu->dev = dev;
	mutex_init(&npu->lock);
	init_completion(&npu->msg);
	init_completion(&npu->rsc_down);
	platform_set_drvdata(pdev, npu);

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

	ret = dma_set_mask_and_coherent(dev, DMA_BIT_MASK(32));
	if (ret)
		return ret;

	for (i = 0; i < IRQ_NUM; i++) {
		npu->irq[i] = platform_get_irq_byname(pdev, irqs[i].name);
		if (npu->irq[i] < 0)
			return npu->irq[i];
		ret = devm_request_irq(dev, npu->irq[i], irqs[i].handler,
				       IRQF_NO_AUTOEN, dev_name(dev), npu);
		if (ret)
			return dev_err_probe(dev, ret, "%s irq\n", irqs[i].name);
	}

	npu->debugfs = debugfs_create_dir("npu", NULL);
	debugfs_create_file_unsafe("power", 0600, npu->debugfs, npu, &npu_power_fops);
	debugfs_create_file_unsafe("boot", 0600, npu->debugfs, npu, &npu_boot_fops);
	debugfs_create_file_unsafe("ping", 0200, npu->debugfs, npu, &npu_ping_fops);
	debugfs_create_file("props", 0400, npu->debugfs, npu, &npu_props_fops);
	debugfs_create_file("state", 0400, npu->debugfs, npu, &npu_state_fops);
	dev_info(dev, "ready, firmware not started\n");
	return 0;
}

static void npu_remove(struct platform_device *pdev)
{
	struct qcom_npu *npu = platform_get_drvdata(pdev);

	debugfs_remove_recursive(npu->debugfs);
	guard(mutex)(&npu->lock);
	npu_stop(npu);
	npu_power_off(npu);
}

/*
 * genpd switches the GDSC off in the noirq phase whatever our reference count
 * is. Until the driver can stop and restart the firmware around suspend, refuse
 * to suspend while the block is powered.
 */
static int npu_suspend(struct device *dev)
{
	struct qcom_npu *npu = dev_get_drvdata(dev);

	guard(mutex)(&npu->lock);
	return npu->powered ? -EBUSY : 0;
}

static int npu_resume(struct device *dev)
{
	return 0;
}

static DEFINE_SIMPLE_DEV_PM_OPS(npu_pm_ops, npu_suspend, npu_resume);

static const struct of_device_id npu_of_match[] = {
	{ .compatible = "qcom,sm8250-npu" },
	{ }
};
MODULE_DEVICE_TABLE(of, npu_of_match);

static struct platform_driver npu_driver = {
	.probe = npu_probe,
	.remove = npu_remove,
	.shutdown = npu_remove,
	.driver = {
		.name = "qcom-npu",
		.of_match_table = npu_of_match,
		.pm = pm_sleep_ptr(&npu_pm_ops),
	},
};
module_platform_driver(npu_driver);

MODULE_DESCRIPTION("Qualcomm SM8250 NPU driver");
MODULE_LICENSE("GPL");
