// SPDX-License-Identifier: GPL-2.0-only
/*
 * Qualcomm SM8250 NPU driver: device, power management and debugfs.
 *
 * debugfs, in npu/:
 *   boot            1: start the firmware and keep it on, 0: allow it to stop
 *                   and stop it now; reads 1 while it runs
 *   ping            write: send a loopback command and wait for the reply
 *   hold            1: go to the level that a job would run at now and stay there
 *                   when idle, 0: go to the lowest level when idle again
 *   props           ask the firmware for its version and capabilities
 *   state           driver state, registers and queue indices
 *   force_cold      Y: go through TrustZone at every start, not only the first
 *   inject_timeout  Y: ignore the reply to the next command, to test recovery
 */
#include <linux/debugfs.h>
#include <linux/module.h>
#include <linux/platform_device.h>
#include <linux/pm_runtime.h>
#include <linux/seq_file.h>
#include <linux/suspend.h>

#include <drm/drm_accel.h>
#include <drm/drm_drv.h>
#include <drm/drm_file.h>
#include <drm/drm_ioctl.h>

#include "npu.h"
#include "qcom_npu_accel.h"
#include "qcom_npu_debug.h"

#define NPU_AUTOSUSPEND_MS	1000

/* ---- user interface ---- */

static int npu_get_caps(struct qcom_npu *npu, u32 index, u64 *value)
{
	int i, ret;

	ret = npu_get(npu);
	if (ret)
		return ret;
	if (!npu->caps_valid) {
		ret = npu_get_property(npu, NPU_PROP_FW_CAPS);
		if (ret < 0)
			goto out;
		if (npu->reply[MSG_STATUS]) {
			ret = -EREMOTEIO;
			goto out;
		}
		/* property id, count and network handle come before the values */
		for (i = 0; i < NPU_NUM_CAPS; i++)
			npu->caps[i] = MSG_ARG + 3 + i < ret ?
				       npu->reply[MSG_ARG + 3 + i] : 0;
		npu->caps_valid = true;
	}
	*value = npu->caps[index];
	ret = 0;
out:
	npu_put(npu);
	return ret;
}

static int npu_ioctl_get_param(struct drm_device *drm, void *data, struct drm_file *file)
{
	struct drm_qcom_npu_get_param *args = data;
	int idx, ret;

	if (args->index >= (args->param == DRM_QCOM_NPU_PARAM_FW_CAPS ? NPU_NUM_CAPS : 1))
		return -EINVAL;

	switch (args->param) {
	case DRM_QCOM_NPU_PARAM_MAX_NETWORKS:
		args->value = NPU_MAX_NETWORKS;
		return 0;
	case DRM_QCOM_NPU_PARAM_MAX_PATCHES:
		args->value = NPU_MAX_PATCHES;
		return 0;
	case DRM_QCOM_NPU_PARAM_MAX_BO_SIZE:
		args->value = NPU_MAX_BO_SIZE;
		return 0;
	case DRM_QCOM_NPU_PARAM_MAX_JOBS:
		args->value = NPU_MAX_JOBS;
		return 0;
	case DRM_QCOM_NPU_PARAM_FW_CAPS:
		if (!drm_dev_enter(drm, &idx))
			return -ENODEV;
		ret = npu_get_caps(to_npu(drm), args->index, &args->value);
		drm_dev_exit(idx);
		return ret;
	default:
		return -EINVAL;
	}
}

/*
 * All networks share one address space and the addresses inside a compiled network
 * cannot be checked, so clients are not isolated from each other. Until that is
 * solved, only one can have the device open.
 */
static int npu_open(struct drm_device *drm, struct drm_file *file)
{
	/* no lock: npu->lock can be held for as long as a network runs */
	return atomic_cmpxchg(&to_npu(drm)->client, 0, 1) ? -EBUSY : 0;
}

static void npu_postclose(struct drm_device *drm, struct drm_file *file)
{
	npu_job_release_all(to_npu(drm));
}

/*
 * The mode of the node is the only access control: whoever may open it can run any
 * network, crash the firmware and keep others out. See docs/npu.md.
 */
static const struct drm_ioctl_desc npu_ioctls[] = {
	DRM_IOCTL_DEF_DRV(QCOM_NPU_GET_PARAM, npu_ioctl_get_param, 0),
	DRM_IOCTL_DEF_DRV(QCOM_NPU_BO_CREATE, npu_ioctl_bo_create, 0),
	DRM_IOCTL_DEF_DRV(QCOM_NPU_BO_INFO, npu_ioctl_bo_info, 0),
	DRM_IOCTL_DEF_DRV(QCOM_NPU_LOAD, npu_ioctl_load, 0),
	DRM_IOCTL_DEF_DRV(QCOM_NPU_UNLOAD, npu_ioctl_unload, 0),
	DRM_IOCTL_DEF_DRV(QCOM_NPU_SUBMIT, npu_ioctl_submit, 0),
	DRM_IOCTL_DEF_DRV(QCOM_NPU_DEBUG_MAP_AT, npu_ioctl_debug_map_at, 0),
};

DEFINE_DRM_ACCEL_FOPS(npu_fops);

static const struct drm_driver npu_drm_driver = {
	.driver_features = DRIVER_COMPUTE_ACCEL | DRIVER_GEM | DRIVER_SYNCOBJ,
	.open = npu_open,
	.postclose = npu_postclose,
	.gem_create_object = npu_gem_create_object,
	.gem_prime_import = npu_gem_import,
	.gem_prime_import_sg_table = npu_gem_import_sgt,
	.ioctls = npu_ioctls,
	.num_ioctls = ARRAY_SIZE(npu_ioctls),
	.fops = &npu_fops,
	.name = "qcom-npu",
	.desc = "Qualcomm SM8250 NPU",
	.major = 0,
	.minor = 1,
};

/* ---- debugfs ---- */

static int npu_boot_set(void *data, u64 val)
{
	struct qcom_npu *npu = data;
	int ret;

	if (val) {
		ret = npu_get(npu);
		if (ret)
			return ret;
		if (!npu->boot_ref)
			pm_runtime_get_noresume(npu->dev);
		npu->boot_ref = true;
		npu_put(npu);
		return 0;
	}

	scoped_guard(mutex, &npu->lock) {
		if (npu->boot_ref)
			pm_runtime_put_noidle(npu->dev);
		npu->boot_ref = false;
	}
	/* fails while a network is loaded */
	ret = pm_runtime_suspend(npu->dev);
	return ret < 0 ? ret : 0;
}

static int npu_boot_get(void *data, u64 *val)
{
	struct qcom_npu *npu = data;

	guard(mutex)(&npu->lock);
	*val = npu->state == NPU_ENABLED;
	return 0;
}
DEFINE_DEBUGFS_ATTRIBUTE(npu_boot_fops, npu_boot_get, npu_boot_set, "%llu\n");

static int npu_ping_set(void *data, u64 val)
{
	struct qcom_npu *npu = data;
	int ret = npu_get(npu);

	if (ret)
		return ret;
	ret = npu_ping(npu);
	npu_put(npu);
	return ret;
}
DEFINE_DEBUGFS_ATTRIBUTE(npu_ping_fops, NULL, npu_ping_set, "%llu\n");

static int npu_hold_set(void *data, u64 val)
{
	struct qcom_npu *npu = data;
	int ret;

	if (!val) {
		guard(mutex)(&npu->lock);
		npu->hold = false;
		npu_boost_end(npu);
		return 0;
	}
	ret = npu_get(npu);
	if (ret)
		return ret;
	npu->hold = true;
	ret = npu_boost(npu);
	npu_put(npu);
	return ret;
}

static int npu_hold_get(void *data, u64 *val)
{
	*val = READ_ONCE(((struct qcom_npu *)data)->hold);
	return 0;
}
DEFINE_DEBUGFS_ATTRIBUTE(npu_hold_fops, npu_hold_get, npu_hold_set, "%llu\n");

static int npu_props_show(struct seq_file *s, void *unused)
{
	static const struct { u32 id; const char *name; } props[] = {
		{ 0x1003, "hw_version" }, { 0x1004, "fw_version" },
		{ NPU_PROP_FW_CAPS, "fw_caps" }, { 0x1000, "dcvs_mode" },
		{ 0x1001, "dcvs_mode_max" }, { 0x1002, "clk_gating_mode" },
	};
	struct qcom_npu *npu = s->private;
	int i, j, ret;

	ret = npu_get(npu);
	if (ret)
		return ret;
	for (i = 0; i < ARRAY_SIZE(props); i++) {
		ret = npu_get_property(npu, props[i].id);
		seq_printf(s, "%#x %-17s", props[i].id, props[i].name);
		if (ret < 0) {
			seq_printf(s, "error %d\n", ret);
			continue;
		}
		seq_printf(s, "status %#x:", npu->reply[MSG_STATUS]);
		for (j = MSG_ARG; j < ret; j++)
			seq_printf(s, " %08x", npu->reply[j]);
		seq_putc(s, '\n');
	}
	npu_put(npu);
	return 0;
}
DEFINE_SHOW_ATTRIBUTE(npu_props);

static int npu_state_show(struct seq_file *s, void *unused)
{
	npu_state_print(s->private, s);
	return 0;
}
DEFINE_SHOW_ATTRIBUTE(npu_state);

static void npu_debugfs_init(struct qcom_npu *npu)
{
	struct dentry *dir = debugfs_create_dir("npu", NULL);

	npu->debugfs = dir;
	debugfs_create_file_unsafe("boot", 0600, dir, npu, &npu_boot_fops);
	debugfs_create_file_unsafe("ping", 0200, dir, npu, &npu_ping_fops);
	debugfs_create_file_unsafe("hold", 0600, dir, npu, &npu_hold_fops);
	debugfs_create_file("props", 0400, dir, npu, &npu_props_fops);
	debugfs_create_file("state", 0400, dir, npu, &npu_state_fops);
	debugfs_create_bool("force_cold", 0600, dir, &npu->force_cold);
	debugfs_create_bool("inject_timeout", 0600, dir, &npu->inject_timeout);
}

/* ---- power management ---- */

/* Stop the firmware and keep it off until npu->suspended is cleared */
static void npu_quiesce(struct qcom_npu *npu, bool unload)
{
	guard(mutex)(&npu->lock);
	WRITE_ONCE(npu->suspended, true);
	if (unload)
		npu_fw_unload(npu);
	else
		npu_fw_stop(npu);
}

/*
 * System suspend is too late in a suspend callback: by then the PM core holds a
 * runtime PM reference to our power domain devices, so the GDSC would stay on
 * until genpd cuts it in the noirq phase, long after we dropped the votes for CX
 * and the interconnect. A notifier runs before that. It waits for a running job;
 * loaded networks are lost and make the next start a cold one.
 */
static int npu_pm_notify(struct notifier_block *nb, unsigned long action, void *data)
{
	struct qcom_npu *npu = container_of(nb, struct qcom_npu, pm_nb);

	switch (action) {
	case PM_SUSPEND_PREPARE:
		npu_quiesce(npu, false);
		break;
	case PM_HIBERNATION_PREPARE:
	case PM_RESTORE_PREPARE:
		/* TrustZone forgets the firmware when the machine is off */
		npu_quiesce(npu, true);
		break;
	case PM_POST_SUSPEND:
	case PM_POST_HIBERNATION:
	case PM_POST_RESTORE:
		scoped_guard(mutex, &npu->lock)
			WRITE_ONCE(npu->suspended, false);
		wake_up_all(&npu->resumed);
		break;
	}
	return NOTIFY_DONE;
}

/* The notifier has done the work, this only guards against mistakes */
static int npu_suspend(struct device *dev)
{
	struct qcom_npu *npu = dev_get_drvdata(dev);

	return npu->powered ? -EBUSY : 0;
}

static int npu_resume(struct device *dev)
{
	return 0;
}

static int npu_runtime_suspend(struct device *dev)
{
	struct qcom_npu *npu = dev_get_drvdata(dev);

	guard(mutex)(&npu->lock);
	npu_fw_stop(npu);
	return 0;
}

/* npu_get() starts the firmware */
static int npu_runtime_resume(struct device *dev)
{
	return 0;
}

static const struct dev_pm_ops npu_pm_ops = {
	SYSTEM_SLEEP_PM_OPS(npu_suspend, npu_resume)
	RUNTIME_PM_OPS(npu_runtime_suspend, npu_runtime_resume, NULL)
};

/* ---- probe ---- */

static int npu_probe(struct platform_device *pdev)
{
	struct device *dev = &pdev->dev;
	struct qcom_npu *npu;
	int ret;

	npu = devm_drm_dev_alloc(dev, &npu_drm_driver, struct qcom_npu, drm);
	if (IS_ERR(npu))
		return PTR_ERR(npu);
	npu->dev = dev;
	platform_set_drvdata(pdev, npu);

	ret = npu_fw_init(npu);
	if (ret)
		return ret;
	ret = npu_gem_init(npu);
	if (ret)
		return ret;
	ret = npu_job_init(npu);
	if (ret)
		return ret;

	pm_runtime_set_autosuspend_delay(dev, NPU_AUTOSUSPEND_MS);
	pm_runtime_use_autosuspend(dev);
	ret = devm_pm_runtime_enable(dev);
	if (ret)
		return ret;

	npu->pm_nb.notifier_call = npu_pm_notify;
	ret = register_pm_notifier(&npu->pm_nb);
	if (ret)
		return ret;
	ret = drm_dev_register(&npu->drm, 0);
	if (ret) {
		unregister_pm_notifier(&npu->pm_nb);
		return ret;
	}
	npu_debugfs_init(npu);
	return 0;
}

static void npu_shutdown(struct platform_device *pdev)
{
	npu_quiesce(platform_get_drvdata(pdev), true);
}

/*
 * The module cannot go while the accel node or an exported dma-buf is open, but the
 * device can, with the device tree overlay. After that its IOMMU domain is gone, so
 * the buffers must be unmapped here and not when they are freed.
 */
static void npu_remove(struct platform_device *pdev)
{
	struct qcom_npu *npu = platform_get_drvdata(pdev);

	debugfs_remove_recursive(npu->debugfs);
	/* waits for all calls that are in progress */
	drm_dev_unplug(&npu->drm);
	wake_up_all(&npu->job_wait);
	unregister_pm_notifier(&npu->pm_nb);
	npu_quiesce(npu, true);
	flush_workqueue(npu->job_wq);
	cancel_work_sync(&npu->recover_work);
	cancel_delayed_work_sync(&npu->idle_work);
	npu_gem_unmap_all(npu);
	if (npu->boot_ref)
		pm_runtime_put_noidle(npu->dev);
	/* nobody may be inside the fence callbacks when the module goes */
	synchronize_rcu();
}

static const struct of_device_id npu_of_match[] = {
	{ .compatible = "qcom,sm8250-npu" },
	{ }
};
MODULE_DEVICE_TABLE(of, npu_of_match);

static struct platform_driver npu_driver = {
	.probe = npu_probe,
	.remove = npu_remove,
	.shutdown = npu_shutdown,
	.driver = {
		.name = "qcom-npu",
		.of_match_table = npu_of_match,
		.suppress_bind_attrs = true,
		.pm = pm_ptr(&npu_pm_ops),
	},
};
module_platform_driver(npu_driver);

MODULE_DESCRIPTION("Qualcomm SM8250 NPU driver");
MODULE_LICENSE("GPL");
MODULE_IMPORT_NS("DMA_BUF");
