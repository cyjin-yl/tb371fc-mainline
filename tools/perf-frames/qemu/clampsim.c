// SPDX-License-Identifier: GPL-2.0-only
/*
 * Test only, for QEMU. Never load this on a device.
 *
 * A cpufreq driver without hardware, with the clock levels and the energy
 * model inputs of sm8250.dtsi, and an ioctl that does a given amount of work
 * at the speed the current CPU would have. The scheduler, schedutil, the
 * energy model and cgroups are the real ones.
 *
 * The voltages are straight lines, an assumption: the real ones come from a
 * hardware table.
 */
#include <linux/clampsim.h>
#include <linux/cpu.h>
#include <linux/cpufreq.h>
#include <linux/energy_model.h>
#include <linux/init.h>
#include <linux/miscdevice.h>
#include <linux/module.h>
#include <linux/sched/cputime.h>
#include <linux/sched/topology.h>
#include <linux/uaccess.h>

struct cluster {
	unsigned int first, count, coeff, mv_min, mv_max;
	struct cpufreq_frequency_table *table;
};

#define F(khz) { .frequency = (khz) }

static struct cpufreq_frequency_table little[] = {
	F(300000), F(403200), F(518400), F(614400), F(691200), F(787200),
	F(883200), F(979200), F(1075200), F(1171200), F(1248000), F(1344000),
	F(1420800), F(1516800), F(1612800), F(1708800), F(1804800),
	F(CPUFREQ_TABLE_END),
};

static struct cpufreq_frequency_table mid[] = {
	F(710400), F(825600), F(940800), F(1056000), F(1171200), F(1286400),
	F(1382400), F(1478400), F(1574400), F(1670400), F(1766400), F(1862400),
	F(1958400), F(2054400), F(2150400), F(2246400), F(2342400), F(2419200),
	F(CPUFREQ_TABLE_END),
};

static struct cpufreq_frequency_table prime[] = {
	F(844800), F(960000), F(1075200), F(1190400), F(1305600), F(1401600),
	F(1516800), F(1632000), F(1747200), F(1862400), F(1977600), F(2073600),
	F(2169600), F(2265600), F(2361600), F(2457600), F(2553600), F(2649600),
	F(2745600), F(2841600), F(3187200),
	F(CPUFREQ_TABLE_END),
};

static struct cluster clusters[] = {
	{ 0, 4, 105, 570, 800, little },
	{ 4, 3, 379, 600, 900, mid },
	{ 7, 1, 444, 600, 1000, prime },
};

static unsigned int cur_khz[8] = { [0 ... 7] = 1000000 };

/* clampsim.prime3187=1 adds the top level that the board DT does not have. */
static bool prime3187;
module_param(prime3187, bool, 0444);

static struct cluster *cluster_of(int cpu)
{
	return &clusters[cpu < 4 ? 0 : cpu < 7 ? 1 : 2];
}

static int sim_power(struct device *dev, unsigned long *uw, unsigned long *khz)
{
	struct cluster *c = cluster_of(dev->id);
	struct cpufreq_frequency_table *p, *last = c->table;
	u64 mv;

	cpufreq_for_each_valid_entry(p, c->table)
		last = p;
	cpufreq_for_each_valid_entry(p, c->table) {
		if (p->frequency < *khz)
			continue;
		mv = c->mv_min + (u64)(c->mv_max - c->mv_min) *
			(p->frequency - c->table->frequency) /
			(last->frequency - c->table->frequency);
		*khz = p->frequency;
		/* uW = coefficient * MHz * V^2, as dev_pm_opp_calc_power() */
		*uw = div_u64(c->coeff * mv * mv * (p->frequency / 1000), 1000000);
		return 0;
	}
	return -EINVAL;
}

static void sim_register_em(struct cpufreq_policy *policy)
{
	struct em_data_callback cb = EM_DATA_CB(sim_power);

	em_dev_register_perf_domain(get_cpu_device(policy->cpu),
				    cpufreq_table_count_valid_entries(policy),
				    &cb, policy->related_cpus, true);
}

static int sim_init(struct cpufreq_policy *policy)
{
	struct cluster *c = cluster_of(policy->cpu);
	unsigned int i;

	for (i = 0; i < c->count; i++)
		cpumask_set_cpu(c->first + i, policy->cpus);
	policy->freq_table = c->table;
	policy->cur = c->table->frequency;
	return 0;
}

static int sim_target(struct cpufreq_policy *policy, unsigned int index)
{
	int cpu;

	for_each_cpu(cpu, policy->related_cpus)
		WRITE_ONCE(cur_khz[cpu], policy->freq_table[index].frequency);
	return 0;
}

static unsigned int sim_get(unsigned int cpu)
{
	return READ_ONCE(cur_khz[cpu]);
}

static struct cpufreq_driver sim_driver = {
	.name = "clampsim",
	.flags = CPUFREQ_HAVE_GOVERNOR_PER_POLICY,
	.init = sim_init,
	.verify = cpufreq_generic_frequency_table_verify,
	.target_index = sim_target,
	.get = sim_get,
	.register_em = sim_register_em,
};

static long sim_ioctl(struct file *file, unsigned int cmd, unsigned long arg)
{
	struct clampsim_work w;
	s64 left;
	u64 start, t;

	if (cmd != CLAMPSIM_WORK)
		return -ENOTTY;
	if (copy_from_user(&w, (void __user *)arg, sizeof(w)))
		return -EFAULT;
	left = w.work_ns;
	w.little_ns = w.mid_ns = w.prime_ns = w.khz_ns = w.slow_ns = 0;
	w.reach_ns = -1;
	start = ktime_get_ns();
	t = task_sched_runtime(current);
	while (left > 0) {
		unsigned int cpu, khz, i;
		u64 now, d;

		/* about 10 us; udelay() yields all the time, which is slow in QEMU */
		for (i = 0; i < 3000; i++)
			barrier();
		cpu = raw_smp_processor_id();
		khz = READ_ONCE(cur_khz[cpu]);
		now = task_sched_runtime(current);
		d = now - t;
		t = now;
		left -= div_u64(d * arch_scale_cpu_capacity(cpu), 1024) * khz /
			arch_scale_freq_ref(cpu);
		*(cpu < 4 ? &w.little_ns : cpu < 7 ? &w.mid_ns : &w.prime_ns) += d;
		w.khz_ns += div_u64(d * khz, 1000);
		if (cpu < 4 || khz < w.want_khz)
			w.slow_ns += d;
		else if (w.reach_ns < 0)
			w.reach_ns = ktime_get_ns() - start;
		if (signal_pending(current))
			return -EINTR;
	}
	return copy_to_user((void __user *)arg, &w, sizeof(w)) ? -EFAULT : 0;
}

static const struct file_operations sim_fops = {
	.owner = THIS_MODULE,
	.unlocked_ioctl = sim_ioctl,
};

static struct miscdevice sim_misc = {
	.minor = MISC_DYNAMIC_MINOR,
	.name = "clampsim",
	.fops = &sim_fops,
};

static int __init sim_start(void)
{
	int ret;

	if (!prime3187)
		prime[ARRAY_SIZE(prime) - 2].frequency = CPUFREQ_TABLE_END;
	ret = misc_register(&sim_misc);
	return ret ?: cpufreq_register_driver(&sim_driver);
}
device_initcall(sim_start);
MODULE_DESCRIPTION("CPU clock stand-in for scheduler tests in QEMU");
MODULE_LICENSE("GPL");
