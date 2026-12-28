// SPDX-License-Identifier: GPL-2.0-only
/*
 * Qualcomm SM8250 NPU driver: networks and jobs.
 *
 * The firmware takes commands one at a time here, so jobs need no more than an
 * ordered workqueue: each work item waits for the input fence, runs the network
 * and signals the output fence whatever happened. A loaded network holds a
 * runtime PM reference, because it is not known if the firmware keeps networks
 * while it is powered down.
 */
#include <linux/dma-fence.h>
#include <linux/dma-fence-unwrap.h>
#include <linux/pm_runtime.h>
#include <linux/slab.h>
#include <linux/uaccess.h>

#include <drm/drm_drv.h>
#include <drm/drm_file.h>
#include <drm/drm_managed.h>
#include <drm/drm_syncobj.h>

#include "npu.h"
#include "qcom_npu_accel.h"

#define LOAD_ARGS	5	/* words before the patch table */
#define EXEC_ARGS	2

/*
 * The stock user space loads every network with these flags. Their meaning is
 * not known. Without them the firmware loads a network and then refuses to run it.
 */
#define NPU_LOAD_FLAGS	0x2c

/* user space fills this part of the packet */
static_assert(sizeof(struct drm_qcom_npu_load_patch) == 6 * sizeof(u32));

struct npu_job {
	struct work_struct work;
	struct qcom_npu *npu;
	struct npu_network *net;
	u64 serial;
	struct dma_fence *in, *out;
	struct dma_fence_cb in_cb;
	struct npu_cmd *cmd;
	u32 num_bos;
	struct drm_gem_object *bos[] __counted_by(num_bos);
};

static const char *npu_fence_driver_name(struct dma_fence *fence)
{
	return "qcom-npu";
}

static const char *npu_fence_timeline_name(struct dma_fence *fence)
{
	return "npu";
}

static const struct dma_fence_ops npu_fence_ops = {
	.get_driver_name = npu_fence_driver_name,
	.get_timeline_name = npu_fence_timeline_name,
};

/* ---- networks ---- */

/* The firmware does not use this network any more */
static void npu_network_drop(struct qcom_npu *npu, struct npu_network *net)
{
	scoped_guard(mutex, &npu->net_lock)
		net->alive = false;
	drm_gem_object_put(net->bo);
	net->bo = NULL;
	pm_runtime_put_autosuspend(npu->dev);
}

bool npu_networks_alive(struct qcom_npu *npu)
{
	int i;

	lockdep_assert_held(&npu->lock);
	for (i = 0; i < NPU_MAX_NETWORKS; i++)
		if (npu->networks[i].alive)
			return true;
	return false;
}

/* The firmware has been stopped. The ids stay taken until they are unloaded. */
void npu_networks_lost(struct qcom_npu *npu)
{
	int i;

	for (i = 0; i < NPU_MAX_NETWORKS; i++)
		if (npu->networks[i].alive)
			npu_network_drop(npu, &npu->networks[i]);
}

static void npu_network_unload(struct qcom_npu *npu, struct npu_network *net)
{
	DEFINE_RAW_FLEX(struct npu_cmd, cmd, arg, 1);

	if (net->alive) {
		npu_cmd_init(cmd, IPC_CMD_UNLOAD, 1);
		cmd->arg[0] = net->hdl;
		if (npu_exec(npu, cmd, IPC_MSG_UNLOAD_DONE, MSG_ARG) > 0) {
			if (npu->reply[MSG_STATUS]) {
				/* it may still use the buffer */
				dev_err(npu->dev, "cannot unload network %#x: status %#x\n",
					net->hdl, npu->reply[MSG_STATUS]);
				npu_recover(npu);
			} else {
				npu_network_drop(npu, net);
			}
		}
	}
	guard(mutex)(&npu->net_lock);
	net->used = false;
}

static struct npu_network *npu_network_find(struct qcom_npu *npu, u32 id)
{
	if (!id || id > NPU_MAX_NETWORKS || !npu->networks[id - 1].used)
		return NULL;
	return &npu->networks[id - 1];
}

static int npu_network_load(struct qcom_npu *npu, struct drm_gem_object *bo,
			    struct npu_cmd *cmd, struct drm_qcom_npu_load *args)
{
	struct npu_network *net;
	int i, ret;

	for (i = 0; i < NPU_MAX_NETWORKS && npu->networks[i].used; i++)
		;
	if (i == NPU_MAX_NETWORKS)
		return -ENOSPC;
	net = &npu->networks[i];

	cmd->arg[0] = i + 1;
	cmd->arg[1] = args->first_block_size;
	cmd->arg[2] = npu_gem_iova(bo);
	cmd->arg[3] = args->num_layers;
	cmd->arg[4] = args->num_patches;
	ret = npu_boost(npu);
	if (ret)
		return ret;
	ret = npu_exec(npu, cmd, IPC_MSG_LOAD_DONE, MSG_ARG);
	npu_boost_end(npu);
	if (ret < 0)
		return ret;
	args->fw_status = npu->reply[MSG_STATUS];
	if (args->fw_status)
		return -EREMOTEIO;
	if (ret <= MSG_ARG) {
		/* loaded, but without a handle there is no way to unload it */
		npu_recover(npu);
		return -EIO;
	}

	drm_gem_object_get(bo);
	pm_runtime_get_noresume(npu->dev);
	net->bo = bo;
	net->hdl = npu->reply[MSG_ARG];
	args->network = i + 1;

	guard(mutex)(&npu->net_lock);
	net->serial = ++npu->serial;
	net->alive = true;
	net->used = true;
	return 0;
}

int npu_ioctl_load(struct drm_device *drm, void *data, struct drm_file *file)
{
	struct qcom_npu *npu = to_npu(drm);
	struct drm_qcom_npu_load *args = data;
	struct drm_gem_object *bo;
	struct npu_cmd *cmd;
	size_t patch_size;
	int idx, ret;

	/* Networks that do not start at the start of the buffer are not understood */
	if (args->pad || args->offset || !args->num_layers ||
	    !args->num_patches || args->num_patches > NPU_MAX_PATCHES)
		return -EINVAL;
	if (args->flags && !npu_debug_allowed(npu))
		return -EINVAL;
	args->network = 0;
	args->fw_status = 0;

	patch_size = args->num_patches * sizeof(struct drm_qcom_npu_load_patch);
	cmd = kzalloc_flex(*cmd, arg, LOAD_ARGS + patch_size / sizeof(u32));
	if (!cmd)
		return -ENOMEM;
	npu_cmd_init(cmd, IPC_CMD_LOAD_V2, LOAD_ARGS + patch_size / sizeof(u32));
	cmd->flags = args->flags ?: NPU_LOAD_FLAGS;
	if (copy_from_user(&cmd->arg[LOAD_ARGS], u64_to_user_ptr(args->patches),
			   patch_size)) {
		ret = -EFAULT;
		goto out_free;
	}

	bo = drm_gem_object_lookup(file, args->handle);
	if (!bo) {
		ret = -ENOENT;
		goto out_free;
	}
	if (!args->first_block_size || args->first_block_size > bo->size) {
		ret = -EINVAL;
		goto out_bo;
	}

	if (!drm_dev_enter(drm, &idx)) {
		ret = -ENODEV;
		goto out_bo;
	}
	ret = npu_get(npu);
	if (!ret) {
		ret = npu_network_load(npu, bo, cmd, args);
		npu_put(npu);
	}
	drm_dev_exit(idx);
out_bo:
	drm_gem_object_put(bo);
out_free:
	kfree(cmd);
	return ret;
}

int npu_ioctl_unload(struct drm_device *drm, void *data, struct drm_file *file)
{
	struct qcom_npu *npu = to_npu(drm);
	struct drm_qcom_npu_unload *args = data;
	struct npu_network *net;
	int idx, ret = -ENOENT;

	if (args->pad)
		return -EINVAL;
	if (!drm_dev_enter(drm, &idx))
		return -ENODEV;
	if (mutex_lock_interruptible(&npu->lock)) {
		ret = -ERESTARTSYS;
		goto out;
	}
	net = npu_network_find(npu, args->network);
	if (net) {
		npu_network_unload(npu, net);
		ret = 0;
	}
	mutex_unlock(&npu->lock);
out:
	drm_dev_exit(idx);
	return ret;
}

/* ---- jobs ---- */

/* The client or the device is going, jobs that have not started must not */
static bool npu_jobs_cancelled(struct qcom_npu *npu)
{
	return READ_ONCE(npu->closing) || drm_dev_is_unplugged(&npu->drm);
}

static void npu_job_in_cb(struct dma_fence *fence, struct dma_fence_cb *cb)
{
	wake_up_all(&container_of(cb, struct npu_job, in_cb)->npu->job_wait);
}

/*
 * The input fence belongs to another driver and may take any time, or need this
 * process to go on exiting before it signals. So closing the node ends the wait.
 */
static int npu_job_wait_input(struct npu_job *job)
{
	struct qcom_npu *npu = job->npu;
	struct dma_fence_unwrap iter;
	struct dma_fence *fence;
	int ret = 0;

	/* fails if the fence has signalled already */
	if (!dma_fence_add_callback(job->in, &job->in_cb, npu_job_in_cb)) {
		wait_event_idle(npu->job_wait,
				dma_fence_is_signaled(job->in) || npu_jobs_cancelled(npu));
		dma_fence_remove_callback(job->in, &job->in_cb);
	}
	if (!dma_fence_is_signaled(job->in))
		return -ECANCELED;

	/*
	 * A fence chain does not take over the errors of the fences in it. No early
	 * exit, the iterator holds a reference until the end.
	 */
	dma_fence_unwrap_for_each(fence, &iter, job->in)
		if (!ret)
			ret = min(dma_fence_get_status(fence), 0);
	return ret;
}

static int npu_job_run(struct npu_job *job)
{
	struct qcom_npu *npu = job->npu;
	struct npu_network *net = job->net;
	int ret;

	guard(mutex)(&npu->lock);
	if (npu_jobs_cancelled(npu) || !net->used || net->serial != job->serial)
		return -ECANCELED;
	if (!net->alive)
		return -EIO;
	job->cmd->arg[0] = net->hdl;
	ret = npu_boost(npu);
	if (ret)
		return ret;
	ret = npu_exec(npu, job->cmd, IPC_MSG_EXECUTE_V2_DONE, MSG_ARG);
	npu_boost_end(npu);
	if (ret < 0)
		return ret;
	if (npu->reply[MSG_STATUS]) {
		/* the fence has no room for it */
		dev_warn_ratelimited(npu->dev, "network %#x failed: status %#x\n",
				     net->hdl, npu->reply[MSG_STATUS]);
		return -EREMOTEIO;
	}
	return 0;
}

static void npu_job_free(struct npu_job *job)
{
	u32 i;

	for (i = 0; i < job->num_bos; i++)
		drm_gem_object_put(job->bos[i]);
	dma_fence_put(job->in);
	dma_fence_put(job->out);
	kfree(job->cmd);
	kfree(job);
}

static void npu_job_work(struct work_struct *work)
{
	struct npu_job *job = container_of(work, struct npu_job, work);
	int ret = 0;

	if (job->in)
		ret = npu_job_wait_input(job);
	if (!ret)
		ret = npu_job_run(job);
	if (ret)
		dma_fence_set_error(job->out, ret);
	/* before the signal: who waits for it may submit the next job at once */
	atomic_dec(&job->npu->num_jobs);
	dma_fence_signal(job->out);
	npu_job_free(job);
}

/* Fill in the buffer addresses. Takes a reference to each buffer. */
static int npu_job_patch(struct npu_job *job, struct drm_file *file,
			 const struct drm_qcom_npu_submit_patch *patches, u32 num)
{
	u32 *arg = &job->cmd->arg[EXEC_ARGS];
	struct drm_gem_object *bo;
	u32 i;

	for (i = 0; i < num; i++) {
		if (patches[i].offset)
			return -EINVAL;
		bo = drm_gem_object_lookup(file, patches[i].handle);
		if (!bo)
			return -ENOENT;
		job->num_bos++;
		job->bos[i] = bo;
		*arg++ = npu_gem_iova(bo);
		*arg++ = patches[i].id;
	}
	return 0;
}

int npu_ioctl_submit(struct drm_device *drm, void *data, struct drm_file *file)
{
	struct qcom_npu *npu = to_npu(drm);
	struct drm_qcom_npu_submit *args = data;
	struct drm_qcom_npu_submit_patch local[4], *patches = local;
	const void __user *src = u64_to_user_ptr(args->patches);
	u32 num = args->num_patches;
	struct drm_syncobj *out;
	struct dma_fence *fence;
	struct npu_job *job;
	int idx, ret;

	if (args->pad || !num || num > NPU_MAX_PATCHES)
		return -EINVAL;
	if (args->flags && !npu_debug_allowed(npu))
		return -EINVAL;

	/*
	 * Most jobs have one or two inputs and an output. The worker uses
	 * only the resolved command and GEM references, never this array.
	 */
	if (num <= ARRAY_SIZE(local)) {
		if (copy_from_user(local, src, num * sizeof(*patches)))
			return -EFAULT;
	} else {
		patches = memdup_array_user(src, num, sizeof(*patches));
		if (IS_ERR(patches))
			return PTR_ERR(patches);
	}
	if (!drm_dev_enter(drm, &idx)) {
		ret = -ENODEV;
		goto out_patches;
	}
	out = drm_syncobj_find(file, args->out_syncobj);
	if (!out) {
		ret = -ENOENT;
		goto out_exit;
	}

	job = kzalloc(struct_size(job, bos, num), GFP_KERNEL);
	if (!job) {
		ret = -ENOMEM;
		goto out_syncobj;
	}
	job->npu = npu;
	INIT_WORK(&job->work, npu_job_work);
	if (atomic_inc_return(&npu->num_jobs) > NPU_MAX_JOBS) {
		/* not EAGAIN, libdrm repeats the call at once for that */
		ret = -EBUSY;
		goto out_job;
	}
	job->cmd = kzalloc_flex(*job->cmd, arg, EXEC_ARGS + 2 * num);
	if (!job->cmd) {
		ret = -ENOMEM;
		goto out_job;
	}
	npu_cmd_init(job->cmd, IPC_CMD_EXECUTE_V2, EXEC_ARGS + 2 * num);
	job->cmd->flags = args->flags;
	job->cmd->arg[1] = num;
	ret = npu_job_patch(job, file, patches, num);
	if (ret)
		goto out_job;
	if (args->in_syncobj) {
		ret = drm_syncobj_find_fence(file, args->in_syncobj, 0, 0, &job->in);
		if (ret)
			goto out_job;
	}

	fence = kzalloc_obj(*fence);
	if (!fence) {
		ret = -ENOMEM;
		goto out_job;
	}

	scoped_guard(mutex, &npu->net_lock) {
		job->net = npu_network_find(npu, args->network);
		if (!job->net) {
			ret = -ENOENT;
		} else if (!job->net->alive) {
			ret = -EIO;
		} else {
			job->serial = job->net->serial;
			job->out = fence;
			dma_fence_init(fence, &npu_fence_ops, NULL,
				       npu->fence_context, ++npu->fence_seqno);
			drm_syncobj_replace_fence(out, fence);
			queue_work(npu->job_wq, &job->work);
		}
	}
	if (ret)
		kfree(fence);
out_job:
	if (ret) {
		atomic_dec(&npu->num_jobs);
		npu_job_free(job);
	}
out_syncobj:
	drm_syncobj_put(out);
out_exit:
	drm_dev_exit(idx);
out_patches:
	if (patches != local)
		kfree(patches);
	return ret;
}

/* The client is gone, its handles are closed already */
void npu_job_release_all(struct qcom_npu *npu)
{
	int i;

	WRITE_ONCE(npu->closing, true);
	wake_up_all(&npu->job_wait);
	flush_workqueue(npu->job_wq);

	scoped_guard(mutex, &npu->lock)
		for (i = 0; i < NPU_MAX_NETWORKS; i++)
			if (npu->networks[i].used)
				npu_network_unload(npu, &npu->networks[i]);
	npu_gem_unmap_all(npu);
	WRITE_ONCE(npu->closing, false);
	/* the next client may come in from here on */
	atomic_set_release(&npu->client, 0);
}

int npu_job_init(struct qcom_npu *npu)
{
	init_waitqueue_head(&npu->job_wait);
	npu->fence_context = dma_fence_context_alloc(1);
	npu->job_wq = drmm_alloc_ordered_workqueue(&npu->drm, "qcom-npu-jobs",
						   WQ_MEM_RECLAIM);
	return PTR_ERR_OR_ZERO(npu->job_wq);
}
