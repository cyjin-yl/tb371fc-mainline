/* SPDX-License-Identifier: MIT */
/*
 * User interface of the Qualcomm SM8250 NPU driver (/dev/accel/accelN).
 *
 * UNSTABLE: the driver is out of tree, so the interface can still change.
 *
 * Buffers are GEM handles. Share them as dma-bufs with DRM_IOCTL_PRIME_*, wait
 * for jobs with DRM_IOCTL_SYNCOBJ_*.
 *
 * All networks run in one 32-bit address space that the firmware shares between
 * them, and the kernel cannot check the addresses inside a compiled network. The
 * driver therefore allows one open file at a time; another open fails with
 * EBUSY. A network can reach every buffer of the client that loaded it. Closing
 * the node takes all buffers away from the NPU, also those that were exported.
 *
 * The mode of the node is the only access control. Whoever may open it can crash
 * the firmware and keep others out, so give it to one group, not to everybody.
 *
 * Errors that the calls below have in common:
 *   EINVAL      an argument is out of range, or a reserved field is not zero
 *   ENOENT      no such buffer, network or syncobj
 *   EREMOTEIO   the firmware refused the command
 *   ETIMEDOUT   the firmware did not answer and was stopped
 *   EIO         the firmware crashed, or the network was lost earlier
 *   ENODEV      the device has been removed
 *
 * Every network is lost when the firmware crashes or times out, and when the
 * system suspends. Unload it and load it again.
 */
#ifndef __QCOM_NPU_ACCEL_H__
#define __QCOM_NPU_ACCEL_H__

#include <drm/drm.h>

#if defined(__cplusplus)
extern "C" {
#endif

#define DRM_QCOM_NPU_GET_PARAM		0x00
#define DRM_QCOM_NPU_BO_CREATE		0x01
#define DRM_QCOM_NPU_BO_INFO		0x02
#define DRM_QCOM_NPU_LOAD		0x03
#define DRM_QCOM_NPU_UNLOAD		0x04
#define DRM_QCOM_NPU_SUBMIT		0x05

/** @DRM_QCOM_NPU_PARAM_MAX_NETWORKS: networks that can be loaded at once */
#define DRM_QCOM_NPU_PARAM_MAX_NETWORKS	0
/** @DRM_QCOM_NPU_PARAM_MAX_PATCHES: entries in one patch table */
#define DRM_QCOM_NPU_PARAM_MAX_PATCHES	1
/** @DRM_QCOM_NPU_PARAM_MAX_BO_SIZE: bytes in one buffer */
#define DRM_QCOM_NPU_PARAM_MAX_BO_SIZE	2
/** @DRM_QCOM_NPU_PARAM_MAX_JOBS: jobs that can be queued at once */
#define DRM_QCOM_NPU_PARAM_MAX_JOBS	3
/**
 * @DRM_QCOM_NPU_PARAM_FW_CAPS: capability word number &index (0 to 7), as the
 * firmware reports it. The meaning is not known. Starts the firmware if needed.
 */
#define DRM_QCOM_NPU_PARAM_FW_CAPS	4

/**
 * struct drm_qcom_npu_get_param - read a limit or a capability
 */
struct drm_qcom_npu_get_param {
	/** @param: in, DRM_QCOM_NPU_PARAM_* */
	__u32 param;
	/** @index: in, zero unless the parameter says otherwise */
	__u32 index;
	/** @value: out */
	__u64 value;
};

/**
 * struct drm_qcom_npu_bo_create - allocate a zeroed buffer
 *
 * The CPU mapping is write-combined, so neither side needs cache maintenance.
 */
struct drm_qcom_npu_bo_create {
	/** @size: in, bytes; out, rounded up to whole pages */
	__u64 size;
	/** @flags: in, must be zero */
	__u32 flags;
	/** @handle: out, GEM handle */
	__u32 handle;
};

/**
 * struct drm_qcom_npu_bo_info - describe a created or imported buffer
 *
 * For an imported buffer, bracket CPU access with DMA_BUF_IOCTL_SYNC.
 */
struct drm_qcom_npu_bo_info {
	/** @handle: in, GEM handle */
	__u32 handle;
	/** @pad: in, must be zero */
	__u32 pad;
	/** @size: out, bytes */
	__u64 size;
	/** @mmap_offset: out, offset for mmap() on the accel node */
	__u64 mmap_offset;
	/** @iova: out, address the NPU sees; no call takes one, for debugging */
	__u64 iova;
};

/**
 * struct drm_qcom_npu_load_patch - a place in the network that takes an address
 *
 * Copied to the firmware as it is. The values come from the network compiler.
 */
struct drm_qcom_npu_load_patch {
	__u32 value;
	__u32 chunk_id;
	__u32 instruction_size_in_bytes;
	__u32 variable_size_in_bits;
	__u32 shift_value_in_bits;
	__u32 loc_offset;
};

/**
 * struct drm_qcom_npu_load - load a compiled network
 *
 * The driver keeps the buffer until the network is unloaded. Do not write to it
 * in that time. Fails with ENOSPC if DRM_QCOM_NPU_PARAM_MAX_NETWORKS are loaded.
 */
struct drm_qcom_npu_load {
	/** @handle: in, buffer with the network */
	__u32 handle;
	/** @flags: in, must be zero; the driver sends the flags that networks need */
	__u32 flags;
	/** @offset: in, start of the network in the buffer, must be zero for now */
	__u64 offset;
	/** @first_block_size: in, bytes of the header and the first chunk */
	__u32 first_block_size;
	/** @num_layers: in, number of layers, not zero */
	__u32 num_layers;
	/** @patches: in, pointer to struct drm_qcom_npu_load_patch */
	__u64 patches;
	/** @num_patches: in, 1 to DRM_QCOM_NPU_PARAM_MAX_PATCHES */
	__u32 num_patches;
	/** @pad: in, must be zero */
	__u32 pad;
	/** @network: out, network id, never zero */
	__u32 network;
	/** @fw_status: out, raw firmware status, also valid with EREMOTEIO */
	__u32 fw_status;
};

/**
 * struct drm_qcom_npu_unload - unload a network
 *
 * Jobs of this network that have not started yet fail with ECANCELED.
 */
struct drm_qcom_npu_unload {
	/** @network: in, network id */
	__u32 network;
	/** @pad: in, must be zero */
	__u32 pad;
};

/**
 * struct drm_qcom_npu_submit_patch - buffer for one input or output
 */
struct drm_qcom_npu_submit_patch {
	/** @handle: in, buffer */
	__u32 handle;
	/** @id: in, which patch gets the address of the buffer */
	__u32 id;
	/** @offset: in, offset in the buffer, must be zero for now */
	__u64 offset;
};

/**
 * struct drm_qcom_npu_submit - run a network
 *
 * Jobs run one after the other, in the order of the calls. Synchronisation is
 * explicit only: fences attached to a dma-buf are neither waited for nor added.
 *
 * Fails with EBUSY if DRM_QCOM_NPU_PARAM_MAX_JOBS are queued. Wait for one of them,
 * its place is free once its fence has signalled. Closing the node cancels the jobs
 * that have not started: their fences signal with ECANCELED.
 *
 * The result of the job is the status of the fence in &out_syncobj. To read it,
 * export the syncobj as a sync_file and use SYNC_IOC_FILE_INFO.
 */
struct drm_qcom_npu_submit {
	/** @network: in, network id */
	__u32 network;
	/** @flags: in, must be zero */
	__u32 flags;
	/** @patches: in, pointer to struct drm_qcom_npu_submit_patch */
	__u64 patches;
	/** @num_patches: in, 1 to DRM_QCOM_NPU_PARAM_MAX_PATCHES */
	__u32 num_patches;
	/**
	 * @in_syncobj: in, syncobj to wait for before the start, or zero. It must
	 * have a fence already. If that fence fails, so does the job. This also
	 * holds for a fence that came from a timeline point, but errors of earlier
	 * points can be missed. Of a timeline syncobj the last point is used.
	 */
	__u32 in_syncobj;
	/** @out_syncobj: in, binary syncobj that gets the fence of the job */
	__u32 out_syncobj;
	/** @pad: in, must be zero */
	__u32 pad;
};

#define DRM_IOCTL_QCOM_NPU_GET_PARAM \
	DRM_IOWR(DRM_COMMAND_BASE + DRM_QCOM_NPU_GET_PARAM, struct drm_qcom_npu_get_param)
#define DRM_IOCTL_QCOM_NPU_BO_CREATE \
	DRM_IOWR(DRM_COMMAND_BASE + DRM_QCOM_NPU_BO_CREATE, struct drm_qcom_npu_bo_create)
#define DRM_IOCTL_QCOM_NPU_BO_INFO \
	DRM_IOWR(DRM_COMMAND_BASE + DRM_QCOM_NPU_BO_INFO, struct drm_qcom_npu_bo_info)
#define DRM_IOCTL_QCOM_NPU_LOAD \
	DRM_IOWR(DRM_COMMAND_BASE + DRM_QCOM_NPU_LOAD, struct drm_qcom_npu_load)
#define DRM_IOCTL_QCOM_NPU_UNLOAD \
	DRM_IOW(DRM_COMMAND_BASE + DRM_QCOM_NPU_UNLOAD, struct drm_qcom_npu_unload)
#define DRM_IOCTL_QCOM_NPU_SUBMIT \
	DRM_IOW(DRM_COMMAND_BASE + DRM_QCOM_NPU_SUBMIT, struct drm_qcom_npu_submit)

#if defined(__cplusplus)
}
#endif

#endif /* __QCOM_NPU_ACCEL_H__ */
