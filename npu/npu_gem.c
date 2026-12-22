// SPDX-License-Identifier: GPL-2.0-only
/*
 * Qualcomm SM8250 NPU driver: buffers.
 *
 * The firmware gets one 32-bit address per buffer, so every buffer must be one
 * contiguous range below 4 GiB for the NPU. A buffer is mapped through the SMMU
 * when a client gets a handle to it. The mapping ends with the buffer, when the
 * client closes the node, or when the device goes, whatever comes first: another
 * process may hold the dma-buf for longer, and the next client must not reach it.
 */
#include <linux/dma-buf.h>
#include <linux/dma-mapping.h>
#include <linux/slab.h>

#include <drm/drm_drv.h>
#include <drm/drm_gem_shmem_helper.h>
#include <drm/drm_prime.h>

#include "npu.h"
#include "qcom_npu_accel.h"

struct npu_bo {
	struct drm_gem_shmem_object shmem;	/* first, the helpers free it */
	struct list_head node;			/* in npu->bos */
};

static struct npu_bo *to_npu_bo(struct drm_gem_object *obj)
{
	return container_of(to_drm_gem_shmem_obj(obj), struct npu_bo, shmem);
}

static int npu_gem_check(struct sg_table *sgt, size_t size)
{
	u64 iova = sg_dma_address(sgt->sgl);

	if (drm_prime_get_contiguous_size(sgt) < size || iova > SZ_4G - size)
		return -EINVAL;
	return 0;
}

/* The pages stay if a CPU mapping or another device uses them */
static void npu_gem_unmap(struct npu_bo *bo)
{
	struct drm_gem_shmem_object *shmem = &bo->shmem;
	struct drm_gem_object *obj = &shmem->base;

	lockdep_assert_held(&to_npu(obj->dev)->bo_lock);
	if (!shmem->sgt)
		return;
	if (drm_gem_is_imported(obj)) {
		dma_buf_unmap_attachment_unlocked(obj->import_attach, shmem->sgt,
						  DMA_BIDIRECTIONAL);
		shmem->sgt = NULL;
		return;
	}
	dma_resv_lock(obj->resv, NULL);
	__drm_gem_shmem_free_sgt_locked(shmem);
	/* the reference from drm_gem_shmem_get_pages_sgt() */
	shmem->pages_mark_dirty_on_put = true;
	drm_gem_shmem_put_pages_locked(shmem);
	dma_resv_unlock(obj->resv);
}

/* Called for each new handle. An imported buffer is mapped already. */
static int npu_gem_open(struct drm_gem_object *obj, struct drm_file *file)
{
	struct npu_bo *bo = to_npu_bo(obj);
	struct sg_table *sgt;
	int idx, ret;

	if (!drm_dev_enter(obj->dev, &idx))
		return -ENODEV;
	scoped_guard(mutex, &to_npu(obj->dev)->bo_lock) {
		sgt = drm_gem_shmem_get_pages_sgt(&bo->shmem);
		ret = PTR_ERR_OR_ZERO(sgt);
		if (!ret) {
			ret = npu_gem_check(sgt, obj->size);
			if (ret)
				npu_gem_unmap(bo);
		}
	}
	drm_dev_exit(idx);
	return ret;
}

static void npu_gem_free(struct drm_gem_object *obj)
{
	struct npu_bo *bo = to_npu_bo(obj);

	scoped_guard(mutex, &to_npu(obj->dev)->bo_lock) {
		npu_gem_unmap(bo);
		list_del_init(&bo->node);
	}
	drm_gem_shmem_free(&bo->shmem);
}

/* The client or the device is gone. Nothing may run on the NPU any more. */
void npu_gem_unmap_all(struct qcom_npu *npu)
{
	struct npu_bo *bo;

	guard(mutex)(&npu->bo_lock);
	list_for_each_entry(bo, &npu->bos, node)
		npu_gem_unmap(bo);
}

static void npu_gem_track(struct drm_gem_object *obj)
{
	struct qcom_npu *npu = to_npu(obj->dev);

	guard(mutex)(&npu->bo_lock);
	list_add(&to_npu_bo(obj)->node, &npu->bos);
}

static const struct drm_gem_object_funcs npu_gem_funcs = {
	.free = npu_gem_free,
	.open = npu_gem_open,
	.print_info = drm_gem_shmem_object_print_info,
	.pin = drm_gem_shmem_object_pin,
	.unpin = drm_gem_shmem_object_unpin,
	.get_sg_table = drm_gem_shmem_object_get_sg_table,
	.vmap = drm_gem_shmem_object_vmap,
	.vunmap = drm_gem_shmem_object_vunmap,
	.mmap = drm_gem_shmem_object_mmap,
	.vm_ops = &drm_gem_shmem_vm_ops,
};

struct drm_gem_object *npu_gem_create_object(struct drm_device *drm, size_t size)
{
	struct npu_bo *bo = kzalloc_obj(*bo);

	static_assert(offsetof(struct npu_bo, shmem.base) == 0);
	if (!bo)
		return ERR_PTR(-ENOMEM);
	INIT_LIST_HEAD(&bo->node);
	bo->shmem.map_wc = true;
	bo->shmem.base.funcs = &npu_gem_funcs;
	return &bo->shmem.base;
}

struct drm_gem_object *npu_gem_import(struct drm_device *drm, struct dma_buf *buf)
{
	struct drm_gem_object *obj;
	int idx;

	if (!drm_dev_enter(drm, &idx))
		return ERR_PTR(-ENODEV);
	obj = drm_gem_prime_import(drm, buf);
	/* one of our own comes back as it is */
	if (!IS_ERR(obj) && drm_gem_is_imported(obj))
		npu_gem_track(obj);
	drm_dev_exit(idx);
	return obj;
}

struct drm_gem_object *npu_gem_import_sgt(struct drm_device *drm,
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

/* Only for a buffer with a handle, and inside drm_dev_enter() */
u32 npu_gem_iova(struct drm_gem_object *obj)
{
	return sg_dma_address(to_drm_gem_shmem_obj(obj)->sgt->sgl);
}

int npu_ioctl_bo_create(struct drm_device *drm, void *data, struct drm_file *file)
{
	struct drm_qcom_npu_bo_create *args = data;
	struct drm_gem_shmem_object *shmem;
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
	npu_gem_track(&shmem->base);
	args->size = shmem->base.size;
	/* allocates and maps the pages, see npu_gem_open() */
	ret = drm_gem_handle_create(file, &shmem->base, &args->handle);
	drm_gem_object_put(&shmem->base);
out:
	drm_dev_exit(idx);
	return ret;
}

int npu_ioctl_bo_info(struct drm_device *drm, void *data, struct drm_file *file)
{
	struct drm_qcom_npu_bo_info *args = data;
	struct drm_gem_object *obj;
	int idx, ret = -ENOENT;

	if (args->pad)
		return -EINVAL;
	if (!drm_dev_enter(drm, &idx))
		return -ENODEV;
	obj = drm_gem_object_lookup(file, args->handle);
	if (obj) {
		args->size = obj->size;
		args->mmap_offset = drm_vma_node_offset_addr(&obj->vma_node);
		args->iova = npu_gem_iova(obj);
		drm_gem_object_put(obj);
		ret = 0;
	}
	drm_dev_exit(idx);
	return ret;
}
