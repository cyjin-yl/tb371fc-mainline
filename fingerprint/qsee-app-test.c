// SPDX-License-Identifier: GPL-2.0-only
/*
 * Load a signed secure-world app, report the answer, and unload it again.
 *
 * No request is sent to the app. It gets no services from Linux: every request
 * for a listener is refused and its number is logged, so nothing can be stored
 * through us. Loading the module runs the test once.
 */
#include <linux/elf.h>
#include <linux/firmware.h>
#include <linux/firmware/qcom/qcom_scm.h>
#include <linux/firmware/qcom/qcom_tzmem.h>
#include <linux/mm.h>
#include <linux/module.h>
#include <linux/platform_device.h>
#include <linux/sizes.h>

static char *app = "goodixfp";
module_param(app, charp, 0444);
MODULE_PARM_DESC(app, "name of the app and of its files APP.mdt, APP.b00, ...");

static bool keep;
module_param(keep, bool, 0444);
MODULE_PARM_DESC(keep, "leave the app loaded");

#define MAX_SEGMENTS	32
#define MAX_REFUSALS	16

/* Which apps has the boot loader left in the secure world? */
static void show_loaded(struct device *dev)
{
	static const char * const names[] = {
		"keymaster64", "keymaster", "cmnlib64", "cmnlib", "featenabler", "uefi_sec",
		"tz_hdcp", "fingerpr64",
	};
	unsigned int i;
	u32 id;
	int ret;

	for (i = 0; i < ARRAY_SIZE(names); i++) {
		ret = qcom_scm_qseecom_app_get_id(names[i], &id);
		dev_info(dev, "lookup %s: %d, id %u\n", names[i], ret, ret ? 0 : id);
	}
}

/* Refuse every service that the secure world asks for until the call ends */
static int finish(struct device *dev, const char *what, struct qcom_scm_qseecom_resp *res)
{
	int i, ret;

	for (i = 0; res->result == QSEECOM_RESULT_INCOMPLETE && i < MAX_REFUSALS; i++) {
		dev_info(dev, "%s: wants listener %#llx, refused\n", what, res->data);
		ret = qcom_scm_qseecom_listener_respond(res->data, QSEECOM_RESULT_FAILURE, res);
		if (ret)
			return ret;
	}

	dev_info(dev, "%s: result %#llx type %#llx data %#llx\n", what, res->result,
		 res->resp_type, res->data);

	return res->result == QSEECOM_RESULT_SUCCESS ? 0 : -EIO;
}

static int load(struct device *dev, u32 *app_id)
{
	const struct firmware *fw[MAX_SEGMENTS + 1] = {};
	struct qcom_tzmem_pool_config config = { .policy = QCOM_TZMEM_POLICY_STATIC };
	struct qcom_scm_qseecom_resp res = {};
	struct qcom_tzmem_pool *pool;
	size_t size = 0, at = 0;
	unsigned int i, n = 0;
	char name[80];
	void *image;
	int ret;

	snprintf(name, sizeof(name), "%s.mdt", app);
	ret = request_firmware(&fw[0], name, dev);
	if (ret)
		return ret;

	ret = -EINVAL;
	if (fw[0]->size < sizeof(struct elf64_hdr) || memcmp(fw[0]->data, ELFMAG, SELFMAG))
		goto out;
	if (fw[0]->data[EI_CLASS] == ELFCLASS64)
		n = ((const struct elf64_hdr *)fw[0]->data)->e_phnum;
	else
		n = ((const struct elf32_hdr *)fw[0]->data)->e_phnum;
	if (!n || n > MAX_SEGMENTS)
		goto out;

	for (i = 0; i < n; i++) {
		snprintf(name, sizeof(name), "%s.b%02u", app, i);
		ret = request_firmware(&fw[i + 1], name, dev);
		if (ret)
			goto out;
	}
	for (i = 0; i <= n; i++)
		size += fw[i]->size;

	/*
	 * The secure world wants to reach beyond the end of the image. If the
	 * memory shared with it ends there, it refuses with code -47.
	 */
	config.initial_size = ALIGN(size, SZ_2M) + SZ_2M;
	pool = qcom_tzmem_pool_new(&config);
	if (IS_ERR(pool)) {
		ret = PTR_ERR(pool);
		goto out;
	}

	image = qcom_tzmem_alloc(pool, size, GFP_KERNEL);
	if (!image) {
		ret = -ENOMEM;
		goto out_pool;
	}
	for (i = 0; i <= n; i++) {
		memcpy(image + at, fw[i]->data, fw[i]->size);
		at += fw[i]->size;
	}

	dev_info(dev, "%s: ELF%d, %u segments, %zu bytes\n", app,
		 fw[0]->data[EI_CLASS] == ELFCLASS64 ? 64 : 32, n, size);

	ret = qcom_scm_qseecom_app_start(qcom_tzmem_to_phys(image), fw[0]->size, size, &res);
	if (ret) {
		dev_info(dev, "start: %d, code %lld\n", ret, (s64)res.result);
	} else {
		ret = finish(dev, "start", &res);
	}
	if (!ret)
		*app_id = res.data;

	qcom_tzmem_free(image);
out_pool:
	qcom_tzmem_pool_free(pool);
out:
	for (i = 0; i < ARRAY_SIZE(fw); i++)
		release_firmware(fw[i]);
	return ret;
}

static int run(struct device *dev)
{
	struct qcom_scm_qseecom_resp res = {};
	u32 app_id, id;
	int ret;

	show_loaded(dev);
	ret = qcom_scm_qseecom_app_get_id(app, &app_id);
	dev_info(dev, "%s: %s\n", app, ret ? "not loaded yet" : "already loaded, left alone");
	if (ret != -ENOENT)
		return ret;

	ret = load(dev, &app_id);
	if (ret)
		return ret;

	ret = qcom_scm_qseecom_app_get_id(app, &id);
	dev_info(dev, "%s: started as %u, lookup gives %d, id %u\n", app, app_id, ret,
		 ret ? 0 : id);
	if (keep)
		return 0;

	ret = qcom_scm_qseecom_app_shutdown(app_id, &res);
	return ret ?: finish(dev, "shutdown", &res);
}

static struct platform_device *pdev;

static int __init qsee_app_test_init(void)
{
	int ret;

	if (!qcom_scm_is_available())
		return -EPROBE_DEFER;

	pdev = platform_device_register_simple("qsee-app-test", PLATFORM_DEVID_NONE, NULL, 0);
	if (IS_ERR(pdev))
		return PTR_ERR(pdev);

	ret = run(&pdev->dev);
	dev_info(&pdev->dev, "done: %d\n", ret);

	return 0;
}
module_init(qsee_app_test_init);

static void __exit qsee_app_test_exit(void)
{
	platform_device_unregister(pdev);
}
module_exit(qsee_app_test_exit);

MODULE_DESCRIPTION("Test: load and unload a secure-world app");
MODULE_LICENSE("GPL");
