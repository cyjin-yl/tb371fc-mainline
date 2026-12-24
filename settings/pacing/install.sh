#!/bin/sh
# SPDX-License-Identifier: AGPL-3.0-only
# Keep the GNOME shell on the big cores at a high clock while it runs (docs/frame-pacing.md).
# Needs CONFIG_UCLAMP_TASK_GROUP; other kernels ignore it. Run with sudo, then log in again.
# Remove: install.sh -r
set -e
cd "$(dirname "$0")"
F="systemd/system/user@.service.d/50-tb371fc-uclamp.conf systemd/user/org.gnome.Shell@.service.d/50-tb371fc-uclamp.conf sysctl.d/61-tb371fc-rt-clamp.conf"
for f in $F; do
	if [ "$1" = -r ]; then rm -f "/etc/$f"; else install -D -m 644 "$f" "/etc/$f"; fi
done
systemctl daemon-reload
