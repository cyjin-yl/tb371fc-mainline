#!/bin/bash
# SPDX-License-Identifier: AGPL-3.0-only
# Opt-in installer for tb-lowbatt-throttle.service on the Lenovo TB371FC.
set -euo pipefail
D=$(cd "$(dirname "$0")" && pwd)
sudo install -m 0755 "$D/tb-lowbatt-throttle" /usr/local/sbin/tb-lowbatt-throttle
sudo install -m 0644 "$D/tb-lowbatt-throttle.service" /etc/systemd/system/tb-lowbatt-throttle.service
sudo systemctl daemon-reload
echo "Installed tb-lowbatt-throttle.service (not enabled yet)."
echo "Test first: /usr/local/sbin/tb-lowbatt-throttle --dry-run --once"
echo "Enable if desired: sudo systemctl enable --now tb-lowbatt-throttle.service"
