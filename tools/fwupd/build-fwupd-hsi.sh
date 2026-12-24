#!/bin/bash
# SPDX-License-Identifier: AGPL-3.0-only
# Rebuild Fedora's fwupd with the host security checks (HSI), which Fedora and
# upstream switch off on everything but x86. Run in a Fedora container, with
# the directory for the packages mounted at /out.
set -euo pipefail
dnf -y install rpm-build dnf-plugins-core
cd /root
dnf download --source --enablerepo='*-source' fwupd
rpm -i fwupd-*.src.rpm
S=/root/rpmbuild/SPECS/fwupd.spec
dnf -y builddep "$S"
sed -i 's/-Dhsi=disabled/-Dhsi=enabled/' "$S"
# meson.build refuses hsi=enabled on other processors
sed -i '0,/^%build/s||&\nsed -i "/host_cpu in .*x86_64/s/host_cpu in .*/true/" meson.build; grep -A4 "^  hsi = " meson.build|' "$S"
sed -n '/^%build/,+4p' "$S"
rpmbuild -bb --nocheck --define 'dist .fc45.hsi1' --define '_smp_mflags -j5' "$S"
cp /root/rpmbuild/RPMS/aarch64/fwupd-[0-9]*.rpm /out/
echo HSI-BUILD-DONE
