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
#include <linux/dma-mapping.h>
#include <linux/firmware.h>
#include <linux/firmware/qcom/qcom_pas.h>
#include <linux/interconnect.h>
#include <linux/interrupt.h>
#include <linux/io.h>
#include <linux/iommu.h>
#include <linux/iopoll.h>
#include <linux/of.h>
#include <linux/of_reserved_mem.h>
#include <linux/platform_device.h>
#include <linux/pm_domain.h>
#include <linux/pm_runtime.h>
#include <linux/seq_file.h>
#include <linux/soc/qcom/mdt_loader.h>
#include <linux/soc/qcom/qcom_aoss.h>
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
#define PWRLEVEL_LOWSVS			1	/* lowest level in the downstream DT */
#define PWRLEVEL_OFF			0xffffffff

#define NPU_CMD_TIMEOUT_MS		20000	/* as downstream */
#define NPU_ACK_TIMEOUT_MS		5000

struct npu_clk {
	const char *name;
	unsigned long rate;	/* at the lowest power level, 0: leave alone */
};

static const struct npu_clk npu_clks[NPU_NUM_CLKS] = {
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
		wr = (wr + 4) % size;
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
	if (len < MSG_ARG * sizeof(u32) || !IS_ALIGNED(len, 4) ||
	    len > sizeof(npu->msg) || len > (wr + size - rd) % size) {
		dev_err(npu->dev, "queue %d: bad message length %u\n", q, len);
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
				 10000, NPU_ACK_TIMEOUT_MS * 1000);
	if (ret)
		return ret;
	return val & FW_PWR_NOTIFY_DONE && !(val & FW_PWR_NOTIFY_ERR) ? 0 : -EIO;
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
	icc_set_bw(npu->mem_path, MBps_to_icc(100), MBps_to_icc(100));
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
	ret = npu_change_power(npu, PWRLEVEL_LOWSVS, PWR_POST_NOTIFY, &npu->rsc_up);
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
	ret = npu_notify_power(npu, PWRLEVEL_LOWSVS, PWR_POST_NOTIFY);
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
	mutex_init(&npu->bo_lock);
	INIT_LIST_HEAD(&npu->bos);
	init_completion(&npu->reply_done);
	init_completion(&npu->rsc_down);
	init_completion(&npu->rsc_up);
	init_waitqueue_head(&npu->resumed);
	INIT_WORK(&npu->recover_work, npu_recover_work);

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
	dma_set_max_seg_size(dev, UINT_MAX);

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
