#!/bin/bash
# SPDX-License-Identifier: LGPL-2.1-or-later
# Fedora 45 libcamera with pure-statistics contrast autofocus for the
# simple software ISP (TB371FC rear S5K4H7 + GT9772 VCM).
#
# Run on arm64:
#   podman run --rm --network=host -v "$PWD:/src:ro,z" -v ~/out:/out:z \
#     registry.fedoraproject.org/fedora:45 bash /src/build.sh
#
# The rebuilt RPMs end up in /out. /src is never written to.
set -euo pipefail
V=${LIBCAMERA:-0.7.2-6.fc45}
top=/tmp/rb
mkdir -p "$top/SOURCES" /out
dnf5 -y -q install rpm-build dnf5-plugins python3
cd "$top"
[ -f "libcamera-$V.src.rpm" ] || dnf5 -q download --source "libcamera-$V"
rpm -i --define "_topdir $top" "libcamera-$V.src.rpm"
spec=$top/SPECS/libcamera.spec
dnf5 -y -q builddep "$spec"

cp /src/patches/*.patch "$top/SOURCES/"
python3 - "$spec" << "PY"
import glob, os, re, sys

spec_path = sys.argv[1]
s = open(spec_path).read()
patches = sorted(os.path.basename(p) for p in glob.glob("/src/patches/*.patch"))
assert patches, "no patches found in /src/patches"

patch_lines = "".join(f"Patch{900 + i}: {name}\n" for i, name in enumerate(patches))
s, n = re.subn(r"(?m)^(BuildRequires:)", patch_lines + r"\1", s, count=1)
assert n == 1, "BuildRequires anchor not found in libcamera.spec"

# Ensure %autosetup applies Patch900+ or explicitly apply if %setup is used
if "%autosetup" not in s:
    apply_lines = "".join(f"patch -p1 < %{{_sourcedir}}/{name}\n" for name in patches)
    s, n2 = re.subn(r"(?m)^%prep\n%setup[^\n]*\n", lambda m: m.group() + apply_lines, s, count=1)
    assert n2 == 1, "unexpected %prep in libcamera.spec"

open(spec_path, "w").write(s)
PY

rpmbuild -bb --define "_topdir $top" --define "dist .fc45.tb371fc1" "$spec"
cp "$top"/RPMS/*/libcamera-[0-9]*.rpm \
   "$top"/RPMS/*/libcamera-ipa-[0-9]*.rpm \
   "$top"/RPMS/*/libcamera-tools-[0-9]*.rpm \
   /out/ 2>/dev/null || cp "$top"/RPMS/*/libcamera*.rpm /out/
ls -lh /out
