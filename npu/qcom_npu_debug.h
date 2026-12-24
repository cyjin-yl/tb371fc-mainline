/* SPDX-License-Identifier: MIT */
/*
 * Debug interface of the Qualcomm SM8250 NPU driver, for tools/capture/npu-replay.
 * Not part of the user interface in qcom_npu_accel.h: it can change or go at any
 * time, and no program may depend on it.
 *
 * A compiled network that was recorded on another system has the NPU addresses of
 * its buffers built in, so the buffers must be put there again. Whoever can do that
 * can aim a network at any buffer, therefore it needs both the module parameter
 * debug_map_at=N (off by default, taints the kernel) and CAP_SYS_RAWIO.
 *
 * With debug_map_at=N, N from 24 to 31, the driver picks its own addresses below 2^N
 * and leaves everything from there to 4 GiB to this call.
 *
 * The parameter and the capability also allow flags other than zero in
 * drm_qcom_npu_load and drm_qcom_npu_submit. They go to the firmware as they are.
 * Zero in drm_qcom_npu_load stands for the usual flags, so it cannot be sent.
 */
#ifndef __QCOM_NPU_DEBUG_H__
#define __QCOM_NPU_DEBUG_H__

#include <drm/drm.h>

#if defined(__cplusplus)
extern "C" {
#endif

#define DRM_QCOM_NPU_DEBUG_MAP_AT	0x06

/**
 * struct drm_qcom_npu_debug_map_at - put a buffer at a chosen NPU address
 *
 * From then on LOAD, SUBMIT and BO_INFO use this address, until the buffer is freed
 * or the node is closed. The first address stays valid, so networks and jobs that
 * have it go on working. A buffer gets a chosen address only once.
 *
 * Errors:
 *   EPERM       the module parameter is off, or no CAP_SYS_RAWIO
 *   EINVAL      not page aligned, below 2^N, or the end is above 4 GiB
 *   EBUSY       another buffer is there, or this one has a chosen address already
 *   ENOENT      no such buffer
 *   EOPNOTSUPP  the buffer was imported from another driver
 */
struct drm_qcom_npu_debug_map_at {
	/** @handle: in, buffer */
	__u32 handle;
	/** @pad: in, must be zero */
	__u32 pad;
	/** @iova: in, NPU address */
	__u64 iova;
};

#define DRM_IOCTL_QCOM_NPU_DEBUG_MAP_AT \
	DRM_IOW(DRM_COMMAND_BASE + DRM_QCOM_NPU_DEBUG_MAP_AT, struct drm_qcom_npu_debug_map_at)

#if defined(__cplusplus)
}
#endif

#endif /* __QCOM_NPU_DEBUG_H__ */
