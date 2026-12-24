// SPDX-License-Identifier: GPL-2.0-only
/*
 * A DSP for testing drivers/misc/fastrpc.c in QEMU. It answers every call, except those
 * to handle 3. Writing to "crash" removes it and brings it back, as the remoteproc does.
 * "check" counts the pages of a no-map region that are free in the page allocator.
 */
#include <linux/module.h>
#include <linux/platform_device.h>
#include <linux/of.h>
#include <linux/slab.h>
#include <linux/mm.h>
#include "../rpmsg/rpmsg_internal.h"

struct msg { int client_id; int tid; u64 ctx; u32 handle; u32 sc; u64 addr; u64 size; };
struct rsp { u64 ctx; int retval; };
static struct rpmsg_device *cur;

static void ft_destroy(struct rpmsg_endpoint *ept) { kfree(ept); }

static int ft_send(struct rpmsg_endpoint *ept, const void *data, int len)
{
	const struct msg *m = data;
	struct rsp r = { .ctx = m->ctx };

	if (m->handle != 3)
		ept->cb(ept->rpdev, &r, sizeof(r), ept->priv, 0);
	return 0;
}

static const struct rpmsg_endpoint_ops ept_ops = {
	.destroy_ept = ft_destroy, .send = ft_send, .trysend = ft_send,
};

static struct rpmsg_endpoint *ft_ept(struct rpmsg_device *rpdev, rpmsg_rx_cb_t cb, void *priv,
				     struct rpmsg_channel_info ch)
{
	struct rpmsg_endpoint *ept = kzalloc(sizeof(*ept), GFP_KERNEL);

	ept->rpdev = rpdev; ept->cb = cb; ept->priv = priv; ept->ops = &ept_ops;
	return ept;
}

static const struct rpmsg_device_ops dev_ops = { .create_ept = ft_ept };

static void ft_release(struct device *dev)
{
	of_node_put(dev->of_node);
	kfree(to_rpmsg_device(dev));
}

static int ft_up(struct device *parent)
{
	cur = kzalloc(sizeof(*cur), GFP_KERNEL);
	strscpy(cur->id.name, "fastrpcglink-apps-dsp");
	cur->ops = &dev_ops;
	cur->dev.parent = parent;
	cur->dev.release = ft_release;
	cur->dev.of_node = of_get_child_by_name(parent->of_node, "fastrpc");
	return rpmsg_register_device(cur);
}

static ssize_t crash_store(struct device *dev, struct device_attribute *a, const char *b, size_t n)
{
	device_unregister(&cur->dev);
	ft_up(dev);
	return n;
}
static DEVICE_ATTR_WO(crash);

static ssize_t check_show(struct device *dev, struct device_attribute *a, char *b)
{
	unsigned long pfn, bad = 0;

	for (pfn = PFN_DOWN(0xff800000); pfn < PFN_DOWN(0x100000000); pfn++)
		if (pfn_valid(pfn) && !page_count(pfn_to_page(pfn)))
			if (!bad++)
				pr_info("frtest: first freed page %#lx\n", pfn);
	return sysfs_emit(b, "%lu\n", bad);
}
static DEVICE_ATTR_RO(check);

static int ft_probe(struct platform_device *p)
{
	int ret = device_create_file(&p->dev, &dev_attr_crash) ?:
		  device_create_file(&p->dev, &dev_attr_check);

	return ret ?: ft_up(&p->dev);
}

static const struct of_device_id ids[] = { { .compatible = "test,rpmsg-host" }, {} };
static struct platform_driver drv = {
	.probe = ft_probe, .driver = { .name = "frtest", .of_match_table = ids },
};
static int __init ft_init(void) { return platform_driver_register(&drv); }
late_initcall(ft_init);
MODULE_LICENSE("GPL");
