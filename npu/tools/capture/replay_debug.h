/* SPDX-License-Identifier: MIT */
/*
 * The one ability that a replay needs and the driver does not have: a buffer at a
 * chosen NPU address. PROPOSED, debug builds only, see "What the driver needs" in
 * README.md. A recorded network has the addresses of its buffers built in.
 */
#ifndef REPLAY_DEBUG_H
#define REPLAY_DEBUG_H

#include <drm/drm.h>

#define DRM_QCOM_NPU_DEBUG_MAP_AT	0x06

/*
 * After this call LOAD, SUBMIT and BO_INFO use this address for the buffer.
 *   EINVAL  not page aligned, or the end is above 4 GiB
 *   EBUSY   something is mapped there, or a network or job uses the buffer
 *   EPERM   not allowed (module parameter off, or no CAP_SYS_RAWIO)
 */
struct drm_qcom_npu_debug_map_at {
	__u32 handle;
	__u32 pad;		/* zero */
	__u64 iova;
};

#define DRM_IOCTL_QCOM_NPU_DEBUG_MAP_AT \
	DRM_IOW(DRM_COMMAND_BASE + DRM_QCOM_NPU_DEBUG_MAP_AT, struct drm_qcom_npu_debug_map_at)

#endif
