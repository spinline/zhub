#!/bin/sh
# Run inside an extracted, verified Zhub release. Keep user data in place.
set -eu
umask 077
cd "$(dirname "$0")"
[ "$(id -u)" = 0 ] || { echo "Run as root" >&2; exit 1; }
bin=/opt/bin/zhub
case "${1:-}" in
  entware) service=/opt/etc/init.d/S99zhub; template=S99zhub ;;
  systemd) service=/etc/systemd/system/zhub.service; template=zhub.service ;;
  *) echo "Usage: sh install.sh entware|systemd [rollback]" >&2; exit 2 ;;
esac
manage() {
    if [ "$1" = status ] && [ "$template" = zhub.service ]; then systemctl is-active --quiet zhub.service
    elif [ "$template" = zhub.service ]; then systemctl "$1" zhub.service
    else "$service" "$1"; fi
}
reload() { if [ "$template" = zhub.service ]; then systemctl daemon-reload; fi; }
mkdir -p /opt/bin /opt/etc /opt/var/lib/zhub "$(dirname "$service")"
lock=/opt/bin/.zhub-install
mkdir "$lock" || { echo "Installer lock exists: $lock" >&2; exit 1; }
trap 'rm -f "$lock/new" "$service.new.$$"; rmdir "$lock"' EXIT
case "${2:-}" in
  rollback) cp "$bin.previous" "$lock/new"; cp "$service.previous" "$service.new.$$" ;;
  "") sha256sum -c manifest.sha256; cp zhub "$lock/new"; cp "$template" "$service.new.$$" ;;
  *) exit 2 ;;
esac
chmod 755 "$lock/new"
"$lock/new" --version
if [ "$template" = S99zhub ]; then chmod 755 "$service.new.$$"; else chmod 644 "$service.new.$$"; fi
had_old=false
if [ -f "$bin" ] && [ -f "$service" ]; then
    cp -p "$bin" "$bin.previous.tmp"
    cp -p "$service" "$service.previous.tmp"
    mv -f "$bin.previous.tmp" "$bin.previous"
    mv -f "$service.previous.tmp" "$service.previous"
    manage stop
    if pidof zhub >/dev/null; then echo "Old process still running" >&2; exit 1; fi
    had_old=true
elif [ -e "$bin" ] || [ -e "$service" ] || pidof zhub >/dev/null; then
    echo "Unmanaged installation detected. Stop and back it up before migration." >&2
    exit 1
fi
recover() {
    trap - HUP INT TERM
    if [ -f "$service" ]; then manage stop || true; fi
    if "$had_old"; then
        cp -p "$bin.previous" "$lock/new"
        mv -f "$lock/new" "$bin"
        cp -p "$service.previous" "$service.new.$$"
        mv -f "$service.new.$$" "$service"
        reload
        manage start
        echo "Restored previous executable and service" >&2
    fi
    exit 1
}
trap recover HUP INT TERM
mv -f "$lock/new" "$bin" || recover
mv -f "$service.new.$$" "$service" || recover
reload || recover
manage start || recover
sleep 2
manage status || recover
sleep 5
manage status || recover
if [ "$template" = zhub.service ]; then systemctl enable zhub.service; fi
echo "Service running. Check the radio and device list in the web UI."
