// SPDX-License-Identifier: GPL-2.0-only
/*
 * Test helper: add the NPU node to the running device tree, so that the NPU
 * driver can be tried without a new boot image. The boot DTB has no __symbols__
 * and three of the nodes we refer to have no phandle, so give them the fixed
 * ones that npu-overlay.dts uses. Not for merging: the real node goes in the DTS.
 */
#include <linux/firmware.h>
#include <linux/module.h>
#include <linux/of.h>
#include <linux/platform_device.h>

static const struct { const char *path; phandle ph; } nodes[] = {
	{ "/soc@0/clock-controller@9980000", 0xf01 },
	{ "/soc@0/interconnect@1733000", 0xf02 },
	{ "/reserved-memory/memory@86900000", 0xf03 },
};

static int ovcs;

static int __init npu_ov_init(void)
{
	struct platform_device *pdev;
	const struct firmware *fw;
	int i, ret;

	for (i = 0; i < ARRAY_SIZE(nodes); i++) {
		struct device_node *np = of_find_node_by_path(nodes[i].path);

		if (!np)
			return -ENOENT;
		if (!np->phandle)
			np->phandle = nodes[i].ph;
		ret = np->phandle == nodes[i].ph ? 0 : -EEXIST;
		of_node_put(np);
		if (ret)
			return ret;
	}

	pdev = platform_device_register_simple("npu-overlay-test", -1, NULL, 0);
	if (IS_ERR(pdev))
		return PTR_ERR(pdev);
	ret = request_firmware(&fw, "npu-test.dtbo", &pdev->dev);
	platform_device_unregister(pdev);
	if (ret)
		return ret;
	ret = of_overlay_fdt_apply(fw->data, fw->size, &ovcs, NULL);
	release_firmware(fw);
	if (ret && ovcs)
		of_overlay_remove(&ovcs);
	return ret;
}
module_init(npu_ov_init);

static void __exit npu_ov_exit(void)
{
	of_overlay_remove(&ovcs);
}
module_exit(npu_ov_exit);

MODULE_DESCRIPTION("NPU device tree overlay for testing");
MODULE_LICENSE("GPL");
