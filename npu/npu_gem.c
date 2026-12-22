// SPDX-License-Identifier: GPL-2.0-only
/*
 * Qualcomm SM8250 NPU driver: buffers.
 *
 * The firmware gets one 32-bit address per buffer, so every buffer must be one
 * contiguous range below 4 GiB for the NPU. A buffer is mapped through the SMMU
 * when a client gets a handle to it. The mapping ends with the buffer, when the
 * client closes the node, or when the device goes, whatever comes first: another
 * process may hold the dma-buf for longer, and the next client must not reach it.
 *
 * The parameter debug_map_at splits the 4 GiB in two, see qcom_npu_debug.h. The
 * lower part belongs to the DMA API, which allocates addresses for this device
 * nowhere else once the DMA mask says so. The upper part is ours: only
 * npu_gem_map_at() maps there, directly in the domain that the DMA API uses, and it
 * checks for overlaps. The two kinds of mapping cannot meet, although the DMA API
 * does not know about the second one.
 */
#include <linux/capability.h>
#include <linux/dma-buf.h>
#include <linux/dma-mapping.h>
#include <linux/iommu.h>
#include <linux/module.h>
#include <linux/property.h>
#include <linux/slab.h>

#include <drm/drm_drv.h>
#include <drm/drm_gem_shmem_helper.h>
#include <drm/drm_prime.h>
#include <drm/drm_print.h>

#include "npu.h"
#include "qcom_npu_accel.h"
#include "qcom_npu_debug.h"

static unsigned int debug_map_at;
module_param_unsafe(debug_map_at, uint, 0444);
MODULE_PARM_DESC(debug_map_at,
		 "Debug: let root choose NPU addresses from 2^N on, N = 24 to 31 (default 0, off)");

struct npu_bo {
	struct drm_gem_shmem_object shmem;	/* first, the helpers free it */
	struct list_head node;			/* in npu->bos */
	u64 debug_iova;				/* chosen address, or 0 */
};

static struct npu_bo *to_npu_bo(struct drm_gem_object *obj)
{
	return container_of(to_drm_gem_shmem_obj(obj), struct npu_bo, shmem);
}

bool npu_debug_allowed(struct qcom_npu *npu)
{
	return npu->auto_end < SZ_4G && capable(CAP_SYS_RAWIO);
}

static int npu_gem_check(struct qcom_npu *npu, struct sg_table *sgt, size_t size)
{
	u64 iova = sg_dma_address(sgt->sgl);

	if (drm_prime_get_contiguous_size(sgt) < size ||
	    size > npu->auto_end || iova > npu->auto_end - size)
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
	if (bo->debug_iova) {
		/* also flushes the TLB, before the pages can go */
		drm_WARN_ON(obj->dev,
			    iommu_unmap(iommu_get_domain_for_dev(obj->dev->dev),
					bo->debug_iova, obj->size) != obj->size);
		WRITE_ONCE(bo->debug_iova, 0);
	}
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
			ret = npu_gem_check(to_npu(obj->dev), sgt, obj->size);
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
	ret = npu_gem_check(to_npu(drm), sgt, PAGE_ALIGN(size));
	if (ret)
		return ERR_PTR(ret);
	return drm_gem_shmem_prime_import_sg_table(drm, attach, sgt);
}

/* Only for a buffer with a handle, and inside drm_dev_enter() */
u32 npu_gem_iova(struct drm_gem_object *obj)
{
	u64 iova = READ_ONCE(to_npu_bo(obj)->debug_iova);

	return iova ?: sg_dma_address(to_drm_gem_shmem_obj(obj)->sgt->sgl);
}

/*
 * Map the pages a second time. The first mapping stays: it holds the pages, has
 * cleaned the CPU cache, and whoever read its address before may go on using it. So
 * nothing has to wait for networks and jobs here. They hold a reference to the
 * buffer, which keeps both mappings.
 */
static int npu_gem_map_at(struct npu_bo *bo, u64 iova)
{
	struct drm_gem_object *obj = &bo->shmem.base;
	struct qcom_npu *npu = to_npu(obj->dev);
	struct iommu_domain *domain = iommu_get_domain_for_dev(npu->dev);
	int prot = IOMMU_READ | IOMMU_WRITE;
	struct npu_bo *other;
	ssize_t ret;

	/* two mappings of a page must agree, so do as the DMA API does */
	if (device_get_dma_attr(npu->dev) == DEV_DMA_COHERENT)
		prot |= IOMMU_CACHE;

	guard(mutex)(&npu->bo_lock);
	if (bo->debug_iova)
		return -EBUSY;
	list_for_each_entry(other, &npu->bos, node)
		if (other->debug_iova &&
		    iova < other->debug_iova + other->shmem.base.size &&
		    other->debug_iova < iova + obj->size)
			return -EBUSY;

	ret = iommu_map_sgtable(domain, iova, bo->shmem.sgt, prot);
	if (ret < 0)
		return ret;
	if (ret != obj->size) {
		iommu_unmap(domain, iova, ret);
		return -EIO;
	}
	WRITE_ONCE(bo->debug_iova, iova);
	return 0;
}

int npu_ioctl_debug_map_at(struct drm_device *drm, void *data, struct drm_file *file)
{
	struct drm_qcom_npu_debug_map_at *args = data;
	struct qcom_npu *npu = to_npu(drm);
	struct drm_gem_object *obj;
	int idx, ret = -ENOENT;

	if (!npu_debug_allowed(npu))
		return -EPERM;
	if (args->pad || !IS_ALIGNED(args->iova, PAGE_SIZE) || args->iova < npu->auto_end)
		return -EINVAL;
	if (!drm_dev_enter(drm, &idx))
		return -ENODEV;
	obj = drm_gem_object_lookup(file, args->handle);
	if (obj) {
		if (drm_gem_is_imported(obj))
			ret = -EOPNOTSUPP;	/* its pages belong to the exporter */
		else if (args->iova > SZ_4G - obj->size)
			ret = -EINVAL;
		else
			ret = npu_gem_map_at(to_npu_bo(obj), args->iova);
		drm_gem_object_put(obj);
	}
	drm_dev_exit(idx);
	return ret;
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

int npu_gem_init(struct qcom_npu *npu)
{
	unsigned int bits = debug_map_at ?: 32;
	int ret;

	mutex_init(&npu->bo_lock);
	INIT_LIST_HEAD(&npu->bos);

	if (debug_map_at && (bits < 24 || bits > 31))
		return dev_err_probe(npu->dev, -EINVAL, "debug_map_at must be 24 to 31\n");
	npu->auto_end = BIT_ULL(bits);
	ret = dma_set_mask_and_coherent(npu->dev, DMA_BIT_MASK(bits));
	if (ret)
		return ret;
	dma_set_max_seg_size(npu->dev, UINT_MAX);

	if (debug_map_at) {
		dev_warn(npu->dev, "debug: root can choose NPU addresses from %#llx on\n",
			 npu->auto_end);
		/*
		 * Buffers of an earlier load without the parameter were anywhere. If
		 * the DMA API flushes lazily, the TLB may still know them.
		 */
		iommu_flush_iotlb_all(iommu_get_domain_for_dev(npu->dev));
	}
	return 0;
}
