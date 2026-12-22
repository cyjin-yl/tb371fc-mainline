// SPDX-License-Identifier: GPL-2.0-only
/*
 * Qualcomm SM8250 NPU driver: buffers.
 *
 * The firmware gets one 32-bit address per buffer, so every buffer must be one
 * contiguous range below 4 GiB for the NPU. Buffers are mapped through the
 * SMMU domain of the device for as long as they exist.
 */
#include <linux/dma-buf.h>
#include <linux/dma-mapping.h>
#include <linux/slab.h>

#include <drm/drm_drv.h>
#include <drm/drm_gem_shmem_helper.h>
#include <drm/drm_prime.h>

#include "npu.h"
#include "qcom_npu_accel.h"

struct drm_gem_object *npu_gem_create_object(struct drm_device *drm, size_t size)
{
	struct drm_gem_shmem_object *shmem = kzalloc_obj(*shmem);

	if (!shmem)
		return ERR_PTR(-ENOMEM);
	shmem->map_wc = true;
	return &shmem->base;
}

static int npu_gem_check(struct sg_table *sgt, size_t size)
{
	u64 iova = sg_dma_address(sgt->sgl);

	if (drm_prime_get_contiguous_size(sgt) < size || iova > SZ_4G - size)
		return -EINVAL;
	return 0;
}

struct drm_gem_object *npu_gem_import(struct drm_device *drm,
				      struct dma_buf_attachment *attach,
				      struct sg_table *sgt)
{
	size_t size = attach->dmabuf->size;
	int ret;

	if (!size || size > NPU_MAX_BO_SIZE)
		return ERR_PTR(-EINVAL);
	ret = npu_gem_check(sgt, PAGE_ALIGN(size));
	if (ret)
		return ERR_PTR(ret);
	return drm_gem_shmem_prime_import_sg_table(drm, attach, sgt);
}

u32 npu_gem_iova(struct drm_gem_object *obj)
{
	return sg_dma_address(to_drm_gem_shmem_obj(obj)->sgt->sgl);
}

int npu_ioctl_bo_create(struct drm_device *drm, void *data, struct drm_file *file)
{
	struct drm_qcom_npu_bo_create *args = data;
	struct drm_gem_shmem_object *shmem;
	struct sg_table *sgt;
	int idx, ret;

	if (args->flags || !args->size || args->size > NPU_MAX_BO_SIZE)
		return -EINVAL;
	if (!drm_dev_enter(drm, &idx))
		return -ENODEV;

	shmem = drm_gem_shmem_create(drm, args->size);
	if (IS_ERR(shmem)) {
		ret = PTR_ERR(shmem);
		goto out;
	}
	/* allocates and maps the pages, they stay until the object is freed */
	sgt = drm_gem_shmem_get_pages_sgt(shmem);
	ret = PTR_ERR_OR_ZERO(sgt);
	if (!ret)
		ret = npu_gem_check(sgt, shmem->base.size);
	if (!ret) {
		args->size = shmem->base.size;
		ret = drm_gem_handle_create(file, &shmem->base, &args->handle);
	}
	drm_gem_object_put(&shmem->base);
out:
	drm_dev_exit(idx);
	return ret;
}

int npu_ioctl_bo_info(struct drm_device *drm, void *data, struct drm_file *file)
{
	struct drm_qcom_npu_bo_info *args = data;
	struct drm_gem_object *obj;

	if (args->pad)
		return -EINVAL;
	obj = drm_gem_object_lookup(file, args->handle);
	if (!obj)
		return -ENOENT;
	args->size = obj->size;
	args->mmap_offset = drm_vma_node_offset_addr(&obj->vma_node);
	args->iova = npu_gem_iova(obj);
	drm_gem_object_put(obj);
	return 0;
}
