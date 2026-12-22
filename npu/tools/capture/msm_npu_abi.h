/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
/*
 * The part of the stock kernel's /dev/msm_npu interface that the capture tools
 * use, written after the public GPL kernel header include/uapi/linux/msm_npu.h
 * and npu_dev.c of the downstream sm8250 kernels.
 */
#ifndef MSM_NPU_ABI_H
#define MSM_NPU_ABI_H

#include <linux/ioctl.h>
#include <linux/types.h>

#define NPU_DEV			"/dev/msm_npu"
#define NPU_MAX_PATCHES		160
#define NPU_MAX_STATS		16384

struct npu_map_buf {
	__s32 fd;
	__u32 size;
	__u64 iova;			/* out for MAP, in for UNMAP */
};

struct npu_unmap_buf {
	__s32 fd;
	__u64 iova __attribute__((aligned(8)));
};

struct npu_get_info {
	__u32 fw_version;
	__u32 flags;
};

struct npu_load_patch {
	__u32 value, chunk_id, instr_bytes, var_bits, shift_bits, loc_offset;
};

struct npu_load_v2 {
	__u64 iova;
	__u64 patches;			/* struct npu_load_patch * */
	__s32 fd;
	__u32 size;
	__u32 first_block_size;
	__u32 flags;
	__u32 network;			/* out */
	__u32 priority;
	__u32 perf_mode;
	__u32 num_layers;
	__u32 num_patches;
	__u32 reserved;
};

struct npu_exec_patch {
	__u64 iova __attribute__((aligned(8)));
	__u32 id;
};

struct npu_exec_v2 {
	__u64 stats;
	__u64 patches;			/* struct npu_exec_patch * */
	__u32 network;
	__u32 async;
	__u32 flags;
	__u32 stats_size;
	__u32 num_patches;
	__u32 reserved;
};

struct npu_prop {
	__u32 id, num, network, param[8];
};

#define NPU_IOC_GET_INFO	_IOWR('n', 1, struct npu_get_info)
#define NPU_IOC_MAP_BUF		_IOWR('n', 2, struct npu_map_buf)
#define NPU_IOC_UNMAP_BUF	_IOWR('n', 3, struct npu_unmap_buf)
#define NPU_IOC_UNLOAD		_IOWR('n', 5, __u32)
#define NPU_IOC_LOAD_V2		_IOWR('n', 7, struct npu_load_v2)
#define NPU_IOC_EXEC_V2		_IOWR('n', 8, struct npu_exec_v2)
#define NPU_IOC_SET_PROP	_IOW('n', 10, struct npu_prop)
#define NPU_IOC_GET_PROP	_IOW('n', 11, struct npu_prop)

_Static_assert(NPU_IOC_LOAD_V2 == 0xc0386e07, "LOAD_V2");
_Static_assert(NPU_IOC_EXEC_V2 == 0xc0286e08, "EXECUTE_V2");
_Static_assert(sizeof(struct npu_exec_patch) == 16, "patch");
_Static_assert(sizeof(struct npu_unmap_buf) == 16, "unmap");

#endif
