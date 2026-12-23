# Containers and Flatpak on the tablet

Checked on 2026-12-23 with Fedora 45, 7.3.10 image `sd1`.

## Docker

`sudo dnf5 install moby-engine docker-cli docker-compose docker-buildx` (Fedora's own packages, 29.10.2). `docker.socket` is enabled, so the first `docker` command starts the daemon. Podman is installed as well; both work side by side.

| Check | Result |
| --- | --- |
| Daemon start, overlayfs, cgroup v2, iptables through nftables | ok |
| Run a container, ping, DNS and HTTP from inside | ok |
| Published port | ok |
| `-m`, `--pids-limit`, `--cpuset-cpus` | ok |
| `--cpus` | fails on `sd1`: `cpu.max: no such file`. Needs `CFS_BANDWIDTH`, in the defconfig for the next image |
| Pull from quay.io, and reach ghcr.io and Fedora's registry | ok |
| Pull from Docker Hub | not reachable from the network used, on the first tries. Not a kernel problem; use another registry or a mirror you trust |

Also added for the next image: I/O limits (`BLK_DEV_THROTTLING`), overlay networks (`VXLAN`, `XFRM`, `IP_VS` parts), `IPVLAN`, `DUMMY`, `BINFMT_MISC`, `CHECKPOINT_RESTORE` and the netfilter matches that container tools use. SELinux is not in this kernel, so Docker prints a warning about it.

Members of the group `docker` can become root. The user was not added to it.

## Flatpak

Flathub works. `org.freedesktop.Platform` failed to appear on 2026-12-23 because **the tablet was rebooted for a new image while GNOME Software was importing it**: the download ended at 04:44:22 and the shutdown came at 04:46:14, without an error in the log. The import of a large runtime from the download cache takes more than a minute on the SD card and shows no progress.

- `tools/flash-from-fedora.sh` now stops when a Flatpak installation runs, as it already did for package transactions.
- To see what is really wrong with an installation: `sudo flatpak -v install --system flathub org.freedesktop.Platform//26.08`.

## CPU limits (image `perf1`, 2026-12-23)

`CONFIG_CFS_BANDWIDTH` is on: a systemd unit with `CPUQuota=50%` gets `cpu.max` = `50000 100000`, and `docker info` prints no warnings. `docker run --cpus` uses the same file; it was not run, because no image was on the tablet.
