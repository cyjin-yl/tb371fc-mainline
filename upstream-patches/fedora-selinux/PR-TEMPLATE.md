# Upstream PR Template: `fedora-selinux/selinux-policy` (`rawhide`)

- **Target repository:** `https://github.com/fedora-selinux/selinux-policy` (`rawhide` branch)
- **Verified base commit:** `1a2ab6c2c579be33a0cea304109e4f882c7af00d` (`Remove smartmon module`)
- **Origin:** [`settings/selinux/tb371fc.cil`](../../settings/selinux/tb371fc.cil) & [`docs/selinux.md`](../../docs/selinux.md) (tracking [issue #15](https://github.com/cyjin-yl/tb371fc-mainline/issues/15))
- **Verification:** `git apply --check` passes cleanly on `rawhide` `1a2ab6c2c579` for `0001`, `0002`, and `0001`+`0002` sequentially. Zero external PRs or issues have been created.

---

## Suggested GitHub PR Title

```text
Allow systemd-oomd and iio-sensor-proxy sendto to syslogd
```

## Suggested GitHub PR Description

```markdown
Both `systemd_oomd_t` and `iiosensorproxy_t` currently allow
`kernel_dgram_send(...)` for initrd-created journald sockets labeled
`kernel_t`, but lack `logging_dgram_send(...)` (`allow <domain>
syslogd_t:unix_dgram_socket sendto`) when `systemd-journald` owns
`/run/systemd/journal/socket` as `syslogd_t` (for example on systems
booted without a systemd initrd, or after `systemd-journald` restarts).

This PR adds two small, general-purpose fixes matching the existing
pattern used for `systemd_sleep_t` (`8c600db34`), `systemd_pstore_t`
(`c13b42610`), `systemd_resolved_t` (`609fb2e95`), and
`systemd_user_runtimedir_t` (`8c125405d`):

1. **`policy/modules/system/systemd.te`**: add `logging_dgram_send(systemd_oomd_t)`
   in an `optional_policy` block under the `systemd_oomd` local policy.
2. **`policy/modules/contrib/iiosensorproxy.te`**: add
   `logging_dgram_send(iiosensorproxy_t)` alongside the existing
   `logging_stream_connect_syslog(iiosensorproxy_t)` call (complementing
   `08afef5715ac`, which added `kernel_dgram_send(iiosensorproxy_t)`).

Tested under Fedora 45 (`selinux-policy` 45.34) in enforcing mode on
aarch64 (Lenovo TB371FC / SM8250) with zero remaining AVC denials for
both daemons.
```

> **Optional before opening the PR:** Fedora SELinux maintainers frequently ask for the verbatim `type=AVC ...` denial lines from `ausearch -m avc` or `journalctl -k` (for example by temporarily removing the local `tb371fc` CIL module in permissive mode, restarting `systemd-oomd` and `iio-sensor-proxy`, and capturing the raw `audit` lines). If you have them handy, paste them into the PR body and commit messages.

---

## Scope Note: Why the Other `iiosensorproxy_t` (`libssc`) Rules Are Kept Local

In [`settings/selinux/tb371fc.cil`](../../settings/selinux/tb371fc.cil), `iiosensorproxy_t` has three rules:

1. **`(allow iiosensorproxy_t syslogd_t (unix_dgram_socket (sendto)))`** — **Included above (`0002`)**. This is completely generic and applies to stock `iio-sensor-proxy` whenever journald owns `/run/systemd/journal/socket` as `syslogd_t`.
2. **`(allow iiosensorproxy_t passwd_file_t (file (read open getattr map)))`** — **Kept local (not included in this PR)**.
3. **`(dontaudit iiosensorproxy_t self (capability (dac_read_search dac_override)))`** — **Kept local (not included in this PR)**.

### Upstream context & recommendation

- Upstream `fedora-selinux/selinux-policy` `rawhide` **already merged** commit `0c927127c0d3` (*"Allow iiosensorproxy create and use qipcrtr_socket"*, resolving `fedora-selinux/selinux-policy#3514`, 2026-11-13), which explicitly supports Qualcomm ADSP / `libssc` (`AF_QIPCRTR`) in `iiosensorproxy.te`. So `qipcrtr_socket` needs no patch.
- Rules (2) and (3) are **only triggered by `libssc`-enabled builds of `iio-sensor-proxy`** (Fedora Mobility), where GLib/libssc reads `/etc/passwd` and probes a home directory hidden by the systemd unit (`ProtectHome=`), triggering `dac_read_search` (and `dac_override` in enforcing mode once `dac_read_search` is denied). Stock Fedora 45 builds `iio-sensor-proxy` without `libssc`.
- **Recommended handling:**
  - Keep rules (2) and (3) local in `settings/selinux/tb371fc.cil` for now so the generic `logging_dgram_send` PR (`0001`–`0002`) merges cleanly without debate over `passwd_file_t` / `dac_*` permissions.
  - **If you later choose to submit them upstream** (as a separate `libssc`-scoped PR referencing `#3514` / `0c927127c0d3`), first confirm whether `libssc` itself can avoid the home-directory lookup, capture the verbatim raw AVC denials, and use the upstream refpolicy interfaces in `policy/modules/contrib/iiosensorproxy.te`:
    - `auth_read_passwd_file(iiosensorproxy_t)` + `auth_map_passwd(iiosensorproxy_t)` (from `policy/modules/system/authlogin.if`)
    - `dontaudit iiosensorproxy_t self:capability { dac_read_search dac_override };`

---

## Exact Human Workflow (`git am -s` + Fork + PR)

```sh
# 1. Clone upstream fedora-selinux/selinux-policy (or update your existing checkout)
git clone https://github.com/fedora-selinux/selinux-policy.git
cd selinux-policy

# 2. Branch from rawhide and apply with your Signed-off-by:
git checkout -b allow-oomd-iiosensorproxy-syslogd-dgram origin/rawhide
git am -s /path/to/tb371fc-mainline/upstream-patches/fedora-selinux/0001-Allow-systemd-oomd-sendto-to-syslogd.patch
git am -s /path/to/tb371fc-mainline/upstream-patches/fedora-selinux/0002-Allow-iio-sensor-proxy-sendto-to-syslogd.patch
# (If you only want to submit systemd-oomd, apply 0001 alone.)

# 3. Review the commits (optionally amend to add verbatim AVC lines or change From:)
git log -n 2 -p

# 4. Push to your fork and open a PR against fedora-selinux/selinux-policy (rawhide)
git remote add fork git@github.com:<your-user>/selinux-policy.git
git push -u fork allow-oomd-iiosensorproxy-syslogd-dgram
# Then open the PR via GitHub UI or `gh pr create --repo fedora-selinux/selinux-policy --base rawhide`
```
