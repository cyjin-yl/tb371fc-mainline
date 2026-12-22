// SPDX-License-Identifier: GPL-2.0-only
/*
 * /dev/msm_npu with the toy NPU of toy.h behind it, for test/vm.sh. The ioctls have
 * the layout of the stock driver; everything else is made up.
 */
#include <linux/dma-buf.h>
#include <linux/iosys-map.h>
#include <linux/miscdevice.h>
#include <linux/module.h>
#include <linux/uaccess.h>

#include "../../msm_npu_abi.h"
#include "../toy.h"

static struct { struct dma_buf *buf; struct iosys_map map; u64 iova; } b[32];
static u32 nets[8];
static u64 next = 0xffff0000;
static DEFINE_MUTEX(lock);

static void *xlat(void *ctx, unsigned int iova, unsigned int n)
{
	int i;

	for (i = 0; i < ARRAY_SIZE(b); i++)
		if (b[i].buf && iova >= b[i].iova && iova - b[i].iova + (u64)n <= b[i].buf->size)
			return b[i].map.vaddr + (iova - b[i].iova);
	return NULL;
}

static void drop(int i)
{
	dma_buf_vunmap_unlocked(b[i].buf, &b[i].map);
	dma_buf_put(b[i].buf);
	b[i].buf = NULL;
}

static long map_buf(struct npu_map_buf *m)
{
	struct dma_buf *d = dma_buf_get(m->fd);
	int i;

	if (IS_ERR(d))
		return -ENOMEM;			/* as the stock driver */
	for (i = 0; i < ARRAY_SIZE(b) && b[i].buf; i++)
		;
	if (i == ARRAY_SIZE(b) || dma_buf_vmap_unlocked(d, &b[i].map)) {
		dma_buf_put(d);
		return -ENOMEM;
	}
	b[i].buf = d;
	next -= ALIGN(d->size, 0x10000);
	m->iova = b[i].iova = next;
	return 0;
}

static long load(struct npu_load_v2 *l)
{
	int i;

	for (i = 1; i < ARRAY_SIZE(nets) && nets[i]; i++)
		;
	if (!l->num_patches || i == ARRAY_SIZE(nets))
		return -EINVAL;
	if (toy_check(NULL, xlat, l->iova))
		return -EIO;
	nets[i] = l->iova;
	l->network = i;
	return 0;
}

static long run(struct npu_exec_v2 *x)
{
	struct npu_exec_patch p[2];
	u32 in = 0, out = 0;
	char stats[16] = "statistics";
	int i;

	if (x->num_patches != 2)
		return -EINVAL;
	if (copy_from_user(p, u64_to_user_ptr(x->patches), sizeof(p)))
		return -EFAULT;
	for (i = 0; i < 2; i++)
		*(p[i].id == TOY_IN ? &in : &out) = p[i].iova;
	if (x->network >= ARRAY_SIZE(nets) || !nets[x->network])
		return -EINVAL;
	if (toy_run(NULL, xlat, nets[x->network], in, out))
		return -EIO;
	x->stats_size = min_t(u32, x->stats_size, sizeof(stats));
	return copy_to_user(u64_to_user_ptr(x->stats), stats, x->stats_size) ? -EFAULT : 0;
}

static long fake_ioctl(struct file *file, unsigned int cmd, unsigned long arg)
{
	union { struct npu_map_buf m; struct npu_unmap_buf u; struct npu_load_v2 l; struct npu_exec_v2 x; } q;
	long r = -EINVAL;
	int i;

	if (_IOC_TYPE(cmd) != 'n' || _IOC_SIZE(cmd) > sizeof(q))
		return -ENOTTY;
	if (copy_from_user(&q, (void __user *)arg, _IOC_SIZE(cmd)))
		return -EFAULT;
	guard(mutex)(&lock);
	switch (cmd) {
	case NPU_IOC_MAP_BUF:
		r = map_buf(&q.m);
		break;
	case NPU_IOC_UNMAP_BUF:
		for (i = 0; i < ARRAY_SIZE(b); i++)
			if (b[i].buf && b[i].iova == q.u.iova) {
				drop(i);
				r = 0;
			}
		break;
	case NPU_IOC_LOAD_V2:
		r = load(&q.l);
		break;
	case NPU_IOC_EXEC_V2:
		r = run(&q.x);
		break;
	default:
		return -ENOTTY;
	}
	if (!r && copy_to_user((void __user *)arg, &q, _IOC_SIZE(cmd)))
		r = -EFAULT;
	return r;
}

static int fake_release(struct inode *inode, struct file *file)
{
	int i;

	for (i = 0; i < ARRAY_SIZE(b); i++)
		if (b[i].buf)
			drop(i);
	memset(nets, 0, sizeof(nets));
	return 0;
}

static const struct file_operations fops = {
	.owner = THIS_MODULE,
	.unlocked_ioctl = fake_ioctl,
	.release = fake_release,
};

static struct miscdevice dev = { .minor = MISC_DYNAMIC_MINOR, .name = "msm_npu", .fops = &fops };
module_misc_device(dev);
MODULE_LICENSE("GPL");
MODULE_IMPORT_NS("DMA_BUF");
MODULE_DESCRIPTION("toy NPU behind the ioctls of the stock driver");
