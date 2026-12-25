#!/bin/bash
# SPDX-License-Identifier: AGPL-3.0-only
# SELinux on a root that was set up without it (docs/selinux.md). Fedora, as root.
#
#   install.sh label     write the labels (some minutes); works on any kernel
#   install.sh on        permissive from the next start, and the way back for bad starts
#   install.sh check     what enforcing would have refused since the last start
#   install.sh enforce   enforcing, now and from the next start. Refuses if "check" lists something
#   install.sh -r        permissive again, now and later
set -euo pipefail
cd "$(dirname "$0")"
[ "$(id -u)" = 0 ] || { echo "run as root"; exit 1; }
CONF=/etc/selinux/config
CARD=/mnt/sd

mode() {
	# The boot menu may have mounted a copy over it for this boot
	! mountpoint -q $CONF || { echo "this boot runs with a relaxed $CONF; restart normally first"; exit 1; }
	sed -i "s/^SELINUX=.*/SELINUX=$1/" $CONF
	grep -qx "SELINUX=$1" $CONF
}

denials() {
	# Not ausearch: it goes by the time, and the clock is wrong during the first seconds
	journalctl -b -o cat --no-pager _TRANSPORT=audit | grep -E 'avc: +denied|SELINUX_ERR' || :
}

case "${1:-}" in
label)
	. $CONF
	command -v setfiles > /dev/null || { echo "needs policycoreutils and selinux-policy-$SELINUXTYPE"; exit 1; }
	setfiles -F -T 0 -e /proc -e /sys -e /dev -e /run -e $CARD \
		"/etc/selinux/$SELINUXTYPE/contexts/files/file_contexts" /
	;;
on)
	getfattr -n security.selinux /usr/lib/systemd/systemd > /dev/null 2>&1 || { echo "first: $0 label"; exit 1; }
	install -m 644 tb-boot-ok.service tb-boot-ok.timer /etc/systemd/system/
	. $CONF
	setfiles -F "/etc/selinux/$SELINUXTYPE/contexts/files/file_contexts" /etc/systemd/system/tb-boot-ok.*
	install -D -m 644 -t /etc/systemd/system/selinux-autorelabel.service.d 50-tb371fc-relabel.conf
	setfiles -F "/etc/selinux/$SELINUXTYPE/contexts/files/file_contexts" /etc/systemd/system/selinux-autorelabel.service.d
	semodule -i tb371fc.cil
	systemctl daemon-reload
	systemctl enable tb-boot-ok.timer
	mode permissive
	# Every start without SELinux leaves this mark, and the next start with it would
	# label the whole root again (minutes, without network) and restart
	rm -f /.autorelabel
	echo "restart, use the tablet for a while, then: $0 check"
	;;
check)
	[ "$(getenforce)" != Disabled ] || { echo "SELinux does not run"; exit 1; }
	denials | sed -E 's/.*denied +(\{[^}]*\}).*comm="?([^" ]*).*scontext=[^:]*:[^:]*:([^:]*).*tcontext=[^:]*:[^:]*:([^:]*).*tclass=([a-z0-9_]*).*/\3 -> \4 \5 \1 (\2)/' |
		sort | uniq -c | sort -rn
	;;
enforce)
	[ -z "$(denials)" ] || { echo "not yet, see: $0 check"; exit 1; }
	[ -e /etc/systemd/system/tb-boot-ok.service ] || { echo "first: $0 on"; exit 1; }
	mode enforcing
	setenforce 1
	;;
-r)
	mode permissive
	setenforce 0 || :
	;;
*)
	sed -n '3,10s/^# \{0,1\}//p' "$0"; exit 1 ;;
esac
