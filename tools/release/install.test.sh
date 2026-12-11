#!/bin/sh
# Exercise install and upgrade failure paths without accessing host services.
set -eu
cd "$(dirname "$0")/../.."
d=$(mktemp -d)
trap 'rm -rf "$d"' EXIT
sed -e "s|/opt/|$d/opt/|g" -e "s|/etc/systemd/|$d/systemd/|g" -e 's/$(id -u)/0/' deploy/install.sh > "$d/install.sh"
cd "$d"
export PATH="$d:$PATH"
printf '#!/bin/sh\nexit 1\n' > pidof
printf '#!/bin/sh\nexit 0\n' > sleep
printf '#!/bin/sh\nexit 0\n' > S99zhub
printf '#!/bin/sh\necho original\n' > zhub
chmod +x sleep pidof
pack() { shasum -a 256 zhub S99zhub install.sh > manifest.sha256; }
pack
sh install.sh entware
echo '# broken' >> zhub
if sh install.sh entware; then exit 1; fi
printf '#!/bin/sh\nexit 1\n' > S99zhub
pack
if sh install.sh entware; then exit 1; fi
test "$(./opt/bin/zhub)" = original
printf '#!/bin/sh\nexit 0\n' > S99zhub
printf '#!/bin/sh\necho updated\n' > zhub
pack
sh install.sh entware
test "$(./opt/bin/zhub)" = updated
sh install.sh entware rollback
test "$(./opt/bin/zhub)" = original
