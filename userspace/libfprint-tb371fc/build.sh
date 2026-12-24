#!/bin/bash
# SPDX-License-Identifier: LGPL-2.1-or-later
# Fedora's libfprint with the driver of the TB371FC, and the adopt tool.
# Run on arm64: podman run --rm --network=host -v "$PWD:/src:z" -v DIR:/out:z \
#               registry.fedoraproject.org/fedora:45 bash /src/build.sh
# The packages end up in DIR. /src is not written to.
set -euo pipefail
V=${LIBFPRINT:-1.94.100-1.fc45}
top=/tmp/rb
mkdir -p $top /out
dnf5 -y -q install rpm-build dnf5-plugins gcc
cd $top
[ -f libfprint-$V.src.rpm ] || dnf5 -q download --source libfprint-$V
rpm -i --define "_topdir $top" libfprint-$V.src.rpm
spec=$top/SPECS/libfprint.spec
dnf5 -y -q builddep $spec
cp /src/driver/*.[ch] /src/libfprint-misc-device.patch $top/SOURCES/
python3 - $spec <<'P'
import re, sys
p = sys.argv[1]
s = open(p).read()
s, n = re.subn(r'(?m)^%prep\n(?:%autosetup|%setup)[^\n]*\n', lambda m: m.group() + '''patch -p1 < %{_sourcedir}/libfprint-misc-device.patch
mkdir libfprint/drivers/tb371fc_fp
cp %{_sourcedir}/{tb371fc_fp.c,tbfp.c,tbfp.h} libfprint/drivers/tb371fc_fp/
''', s)
assert n == 1, 'unexpected %prep'
open(p, 'w').write(s)
P
rpmbuild -bb --define "_topdir $top" --define "dist .fc45.tb371fc1" $spec
cp $top/RPMS/*/libfprint-[0-9]*.rpm $top/RPMS/*/libfprint-devel-[0-9]*.rpm /out/
dnf5 -y -q install $top/RPMS/*/libfprint-[0-9]*.rpm $top/RPMS/*/libfprint-devel-[0-9]*.rpm
gcc -std=gnu11 -Wall -Wextra -O2 -o /out/tb371fc-fp-adopt /src/tools/tb371fc-fp-adopt.c $(pkg-config --cflags --libs libfprint-2)
gcc -std=gnu11 -Wall -Wextra -O2 -o /out/tbfp-test /src/driver/tbfp.c /src/tools/tbfp-test.c
ls /out
