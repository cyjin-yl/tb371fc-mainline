#!/bin/bash
# SPDX-License-Identifier: AGPL-3.0-only
# GDM as on a phone: the first login after a boot needs the password, then the
# finger works on the lock screen, for 72 hours after the last password.
# Copies the PAM files of the gdm package to /etc/pam.d and adds one step each.
#   install.sh [DESTDIR]        install.sh --remove
set -euo pipefail
here=$(cd -- "$(dirname -- "$0")" && pwd)
helper=/usr/local/libexec/tb-strong-auth
if [ "${1-}" = --remove ]; then
    for f in gdm-password gdm-fingerprint; do
        if grep -qs "$helper" "/etc/pam.d/$f"; then unlink "/etc/pam.d/$f"; fi
    done
    exit
fi
dest=${1-}
src=/usr/lib/pam.d
add() { # FILE ANCHOR before|after LINES
    [ "$(grep -cE "$2" "$src/$1")" = 1 ] || { echo "$src/$1 has changed, nothing done" >&2; exit 1; }
    awk -v re="$2" -v where="$3" -v lines="$4" '
        $0 ~ re && where == "before" { print lines }
        { print }
        $0 ~ re && where == "after" { print lines }' "$src/$1"
}
password=$(add gdm-password '^auth +include +postlogin$' after \
    "auth        optional      pam_exec.so quiet $helper mark")
# Not an error for GDM, but "this service is not available": it offers the password only.
finger=$(add gdm-fingerprint '^auth +substack +gdm-fingerprint-auth-substack$' before \
    "auth        [success=1 default=ignore] pam_exec.so quiet $helper check
auth        requisite     pam_debug.so auth=authinfo_unavail")
install -D -m 755 "$here/tb-strong-auth" "$dest$helper"
mkdir -p "$dest/etc/pam.d"
for f in gdm-password gdm-fingerprint; do
    if [ -e "$dest/etc/pam.d/$f" ] && ! grep -q "$helper" "$dest/etc/pam.d/$f"; then
        echo "$dest/etc/pam.d/$f is someone else's, nothing done" >&2; exit 1
    fi
done
printf '%s\n' "$password" > "$dest/etc/pam.d/gdm-password.new"
printf '%s\n' "$finger" > "$dest/etc/pam.d/gdm-fingerprint.new"
chmod 644 "$dest"/etc/pam.d/gdm-{password,fingerprint}.new
mv -f "$dest/etc/pam.d/gdm-password.new" "$dest/etc/pam.d/gdm-password"
mv -f "$dest/etc/pam.d/gdm-fingerprint.new" "$dest/etc/pam.d/gdm-fingerprint"
