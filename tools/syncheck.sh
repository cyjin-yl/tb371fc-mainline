#!/bin/bash
# SPDX-License-Identifier: AGPL-3.0-only
# Static API check of a ported kernel series, without a build.
#
# Every .c file the series adds or changes goes through the kernel's own compiler
# command with -fsyntax-only, in parallel. The command comes from a module's .cmd
# file of a build that has at least started (configuration and a few objects).
# All errors arrive at once: one round of fixes instead of one per full build.
# It writes no objects, so it can run beside a build.
#
# Usage: syncheck.sh FILES.txt        (the series' .c and .h files, relative to the tree)
# Environment, with the defaults of our workstation layout:
#   ML     dir holding the tree and its build dir  (/tank/hot/tb371fc-work/mainline)
#   TREE   source tree, relative to ML               (linux-7.3.9; the directory keeps this
#          name so ccache still hits, its branch is tb371fc-7.3.10)
#   OUT    build dir (O=), relative to ML            (out)
#   WORK   dir mounted at /work (toolchain, ccache wrapper)
#   IMAGE  build container image (tools/kbuild-image)
# Results: syncheck.rc ("<rc> <file>"), syncheck.out/<file>.log, a summary on stdout.
set -u
ML=${ML:-/tank/hot/tb371fc-work/mainline}
TREE=${TREE:-linux-7.3.9}
OUT=${OUT:-out}
WORK=${WORK:-/tank/hot/tb371fc-work/claude-dev/work}
IMAGE=${IMAGE:-localhost/tb-kbuild:trixie}
LIST=$(realpath "${1:?usage: syncheck.sh FILES.txt}")
cd "$ML"
tmpl=$(grep -l -- '-DMODULE' $OUT/sound/soc/codecs/.*.o.cmd 2>/dev/null | head -1)
[ -n "$tmpl" ] || { echo "no module .cmd template yet: start the build first"; exit 1; }
# the compiler command without the ccache wrapper, dependency output, per-file names,
# object and source (the .cmd line can end in spaces)
sed -n '1s/^savedcmd_[^ ]* := //p' "$tmpl" | sed -E \
  -e 's#/work/cache-wrapper/[^ ]+ ##' \
  -e 's# -Wp,-MMD,[^ ]+##' -e 's# -DKBUILD_BASENAME=[^ ]+##' -e 's# -DKBUILD_MODNAME=[^ ]+##' \
  -e 's# -D__KBUILD_MODNAME=[^ ]+##' -e 's# -c -o [^ ]+ [^ ]+ *$##' > syncheck.cmd
# the series' .c files, plus every .c that includes a header the series touches:
# a header change breaks the files that include it, even ones the series never edits
{ grep '\.c$' "$LIST"
  for h in $(grep '\.h$' "$LIST" | grep -v '^include/'); do
    grep -rlE "#include [<\"]([^>\"]*/)?$(basename "$h")[>\"]" "$TREE/$(echo "$h" | cut -d/ -f1-4)" \
      --include='*.c' 2>/dev/null | sed "s#^$TREE/##"
  done; } | sort -u > syncheck.list
cat > syncheck-one.sh <<ONE
#!/bin/sh
# one file, inside the build container, in the build dir
f=\$1; b=\$(basename \$f .c); d=\$(dirname \$f); X=
# directories whose Makefile adds include paths (ccflags-y) need them here too
case \$f in drivers/gpu/drm/msm/*)
  S=/ml/$TREE/drivers/gpu/drm/msm
  X="-I\$S -I/ml/syncheck.gen -I\$S/disp/dpu1 -I\$S/dsi -I\$S/dp -I\$S/adreno";; esac
eval "\$(cat /ml/syncheck.cmd) -fsyntax-only -DMODULE -DKBUILD_BASENAME='\"\$b\"' -DKBUILD_MODNAME='\"\$b\"' -I/ml/$TREE/\$d -I\$d \$X /ml/$TREE/\$f" > /ml/syncheck.out/\$b.log 2>&1
echo "\$? \$f"
ONE
# msm register headers are generated during the build; make a private copy so the
# check does not depend on how far the build got, and never touches the build dir
mkdir -p syncheck.gen syncheck.out
R=$TREE/drivers/gpu/drm/msm/registers
if [ -d "$R" ]; then
  for x in $R/display/*.xml $R/adreno/*.xml; do
    python3 $R/gen_header.py --no-validate --rnn $R --xml $x c-defines > syncheck.gen/$(basename $x).h 2>/dev/null
  done
fi
podman run --rm --cpus=6 --pull=never --network=none -v "$WORK":/work -v "$ML":/ml -w /ml/$OUT \
  -e LC_ALL=C "$IMAGE" sh -c 'xargs -P6 -n1 sh /ml/syncheck-one.sh < /ml/syncheck.list' > syncheck.rc
echo "files: $(wc -l < syncheck.list), failing: $(grep -vc '^0 ' syncheck.rc)"
for f in $(grep -v '^0 ' syncheck.rc | cut -d' ' -f2); do
  echo "== $f"; grep -E 'error:' syncheck.out/$(basename $f .c).log | sed "s#/ml/$TREE/##" | sort -u | head -15
done
