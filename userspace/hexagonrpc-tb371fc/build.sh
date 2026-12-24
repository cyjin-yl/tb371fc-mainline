#!/bin/bash
# SPDX-License-Identifier: AGPL-3.0-only
# Fedora Mobility's hexagonrpc with our patches (patches/hexagonrpc), for the sensors.
# Run on arm64, from the top of this repository:
#   podman run --rm --network=host -v "$PWD:/src:ro,z" -v DIR:/out:z \
#              registry.fedoraproject.org/fedora:45 bash /src/userspace/hexagonrpc-tb371fc/build.sh
# The package ends up in DIR.
set -euo pipefail
V=${HEXAGONRPC:-0.5.0-2}
top=/tmp/rb
mkdir -p $top/SOURCES /out
install -m 644 /src/settings/sensors/mobility.repo /etc/yum.repos.d/
dnf5 -y -q install rpm-build dnf5-plugins
cd $top
dnf5 -y -q download --source hexagonrpc-$V
rpm -i --define "_topdir $top" hexagonrpc-$V.src.rpm
spec=$top/SPECS/hexagonrpc.spec
dnf5 -y -q builddep $spec
cp /src/patches/hexagonrpc/*.patch $top/SOURCES/
# %autosetup applies every patch that the spec file names.
n=100
for p in /src/patches/hexagonrpc/*.patch; do
	sed -i "0,/^BuildRequires/s//Patch$n: ${p##*\/}\n&/" $spec
	n=$((n + 1))
done
sed -i 's/^\(Release: *[0-9]*\).*/\1.tb371fc1/; s/^%install$/%check\n%meson_test\n\n&/' $spec
rpmbuild -bb --define "_topdir $top" $spec
cp $top/RPMS/*/hexagonrpc-[0-9]*.rpm /out/
ls /out
