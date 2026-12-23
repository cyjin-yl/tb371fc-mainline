/* SPDX-License-Identifier: GPL-2.0-only */
/*
 * Qualcomm SM8250 NPU driver: shared definitions.
 *
 * Locking, outermost first:
 *   npu->lock     power, firmware state, networks, sending. Held while a command
 *                 is outstanding, so there is only ever one, and across recovery.
 *   npu->net_lock which networks exist, and the order of jobs. Changes also need
 *                 npu->lock, so its holder can read without this one. Exists so
 *                 that submitting does not wait for the running job.
 *   npu->rx_lock  receiving. The interrupt thread takes only this one, because
 *                 disable_irq() waits for that thread with npu->lock held.
 *   npu->bo_lock  the list of buffers and their mappings for the NPU.
 */
#ifndef __NPU_H__
#define __NPU_H__

#include <linux/clk.h>
#include <linux/completion.h>
#include <linux/list.h>
#include <linux/mutex.h>
#include <linux/notifier.h>
#include <linux/reset.h>
#include <linux/sizes.h>
#include <linux/wait.h>
#include <linux/workqueue.h>

#include <drm/drm_device.h>
#include <drm/drm_gem.h>

#define NPU_NUM_CLKS		28
#define NPU_MAX_NETWORKS	32
#define NPU_MAX_PATCHES		160
#define NPU_MAX_JOBS		64
#define NPU_MAX_BO_SIZE		SZ_1G
#define NPU_NUM_CAPS		8
#define NPU_IPC_BUF_WORDS	1024

#define IPC_CMD_UNLOAD			0x00000002
#define IPC_CMD_LOOPBACK		0x00000008
#define IPC_CMD_LOAD_V2			0x00000009
#define IPC_CMD_EXECUTE_V2		0x0000000a
#define IPC_CMD_NOTIFY_PWR		0x0000000b
#define IPC_CMD_GET_PROPERTY		0x0000000d
#define IPC_MSG_LOAD_DONE		0x00010001
#define IPC_MSG_UNLOAD_DONE		0x00010002
#define IPC_MSG_LOOPBACK_DONE		0x00010005
#define IPC_MSG_EXECUTE_V2_DONE		0x00010006
#define IPC_MSG_GET_PROPERTY_DONE	0x00010009
#define IPC_MSG_GENERAL_NOTIFY		0x00010010

#define NPU_PROP_FW_CAPS		0x1005

#define NPU_NOTIFY_DCVS_MODE		0x00002000

/* Words of a message from the firmware. Note: trans_id is word 2 in commands */
enum { MSG_SIZE, MSG_TYPE, MSG_STATUS, MSG_TRANS_ID, MSG_FLAGS, MSG_ARG };

struct npu_cmd {
	u32 size, type, trans_id, flags;
	u32 arg[];
};

enum npu_irq { IRQ_IPC, IRQ_GENERAL, IRQ_ERROR, IRQ_WDOG, IRQ_NUM };

enum npu_state {
	NPU_UNLOADED,	/* TrustZone has not started the firmware */
	NPU_LOADED,	/* started, but told to power down; clocks and GDSC off */
	NPU_ENABLED,	/* powered and answering */
};

struct npu_network {
	bool used;			/* user space owns this id */
	bool alive;			/* the firmware knows it */
	u32 hdl;			/* the firmware's name for it */
	u64 serial;			/* tells users of the same id apart */
	struct drm_gem_object *bo;	/* held while alive */
};

struct qcom_npu {
	struct drm_device drm;
	struct device *dev;
	void __iomem *tcm, *core, *cc, *apss, *cpc;
	phys_addr_t tcm_phys;
	struct clk_bulk_data clks[NPU_NUM_CLKS];
	struct reset_control_bulk_data resets[3];
	struct dev_pm_domain_list *pds;
	struct icc_path *mem_path, *cfg_path;
	struct llcc_slice_desc *llcc;	/* system cache, while it is in use */
	struct qmp *qmp;
	struct qcom_pas_context *pas;
	const char *fw_name;
	int irq[IRQ_NUM];
	struct dentry *debugfs;
	struct notifier_block pm_nb;

	struct mutex lock;	/* see the top of this file */
	enum npu_state state;
	bool powered;
	bool suspended;		/* the firmware must stay off */
	bool boot_ref;		/* debugfs keeps the firmware on */
	unsigned int level;	/* index in npu_levels[], what the clocks run at */
	unsigned int level_limit;	/* highest one until the next start */
	unsigned int heat;	/* 0: cool, else index in npu_heat[] + 1 */
	bool fixed;		/* max_level was 0 at the start: no levels */
	bool busy;		/* memory bandwidth for jobs is voted for */
	bool hold;		/* debugfs: do not go to the lowest level when idle */
	unsigned long idle_at;	/* jiffies, when to do that */
	struct delayed_work idle_work;
	bool caps_valid;
	u32 caps[NPU_NUM_CAPS];
	struct mutex net_lock;	/* see the top of this file */
	u64 serial;
	struct npu_network networks[NPU_MAX_NETWORKS];
	wait_queue_head_t resumed;

	/* set by interrupt handlers, cleared while the interrupts are off */
	bool dead;		/* the firmware needs recovery */
	bool bitten;		/* its watchdog fired, do not talk to it */
	u32 dcvs;		/* highest level it asks for, 1 is the lowest, 0: any */
	struct completion rsc_down, rsc_up;
	struct work_struct recover_work;

	struct mutex rx_lock;	/* see the top of this file */
	struct completion reply_done;
	u32 trans_id, want_type, reply_words;
	u32 msg[NPU_IPC_BUF_WORDS];
	u32 reply[NPU_IPC_BUF_WORDS];

	struct mutex bo_lock;	/* see the top of this file */
	struct list_head bos;
	u64 auto_end;		/* end of the addresses that the DMA API picks */

	atomic_t client;	/* the accel node is open */
	bool closing;		/* queued jobs must not start */
	wait_queue_head_t job_wait;	/* input fence signalled, or jobs cancelled */
	struct workqueue_struct *job_wq;
	atomic_t num_jobs;
	u64 fence_context, fence_seqno;

	bool force_cold, inject_timeout;	/* debugfs switches */
};

static inline struct qcom_npu *to_npu(struct drm_device *drm)
{
	return container_of(drm, struct qcom_npu, drm);
}

/* npu_fw.c */
int npu_fw_init(struct qcom_npu *npu);
int npu_get(struct qcom_npu *npu);
void npu_put(struct qcom_npu *npu);
int npu_boost(struct qcom_npu *npu);
void npu_boost_end(struct qcom_npu *npu);
void npu_fw_stop(struct qcom_npu *npu);
void npu_fw_unload(struct qcom_npu *npu);
void npu_recover(struct qcom_npu *npu);
void npu_cmd_init(struct npu_cmd *cmd, u32 type, u32 args);
int npu_exec(struct qcom_npu *npu, struct npu_cmd *cmd, u32 reply, u32 min_words);
int npu_get_property(struct qcom_npu *npu, u32 id);
int npu_ping(struct qcom_npu *npu);
void npu_state_print(struct qcom_npu *npu, struct seq_file *s);

/* npu_gem.c */
int npu_gem_init(struct qcom_npu *npu);
bool npu_debug_allowed(struct qcom_npu *npu);
struct drm_gem_object *npu_gem_create_object(struct drm_device *drm, size_t size);
struct drm_gem_object *npu_gem_import(struct drm_device *drm, struct dma_buf *buf);
struct drm_gem_object *npu_gem_import_sgt(struct drm_device *drm,
					  struct dma_buf_attachment *attach,
					  struct sg_table *sgt);
void npu_gem_unmap_all(struct qcom_npu *npu);
u32 npu_gem_iova(struct drm_gem_object *obj);
int npu_ioctl_bo_create(struct drm_device *drm, void *data, struct drm_file *file);
int npu_ioctl_bo_info(struct drm_device *drm, void *data, struct drm_file *file);
int npu_ioctl_debug_map_at(struct drm_device *drm, void *data, struct drm_file *file);

/* npu_job.c */
int npu_job_init(struct qcom_npu *npu);
bool npu_networks_alive(struct qcom_npu *npu);
void npu_job_release_all(struct qcom_npu *npu);
void npu_networks_lost(struct qcom_npu *npu);
int npu_ioctl_load(struct drm_device *drm, void *data, struct drm_file *file);
int npu_ioctl_unload(struct drm_device *drm, void *data, struct drm_file *file);
int npu_ioctl_submit(struct drm_device *drm, void *data, struct drm_file *file);

#endif /* __NPU_H__ */
