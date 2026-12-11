#!/bin/sh
# Run in the validated catalog artifact directory.
set -eu
version=$(jq -er '.metadata.version' report.json)
test "$1" = "catalog-v2-$version"
jq -ce '{version:.metadata.version, compatibility:.metadata.compatibility, added:(.changes.added|length), changed:(.changes.changed|length), removed:(.changes.removed|length)} | select(.compatibility != null)' report.json > catalog-metadata.json
total=$(jq -er '.profiles | length | select(. > 0)' catalog.json)
base="https://github.com/spinline/zhub/releases/download/$1"
cat > catalog-notes.md <<MARKDOWN
**$(echo "$total" | sed -E "s/^([0-9]+)([0-9]{3})$/\1,\2/") device profiles** for Zhub. Compatible updates install automatically on Zhub 0.2.1 and later.

| Profile changes | Count |
| --- | ---: |
| Added | +$(jq .added catalog-metadata.json) |
| Updated | $(jq .changed catalog-metadata.json) |
| Removed | $(jq .removed catalog-metadata.json) |

[Supported devices](https://github.com/spinline/zhub/wiki/Supported-devices) · [Installation guide](https://github.com/spinline/zhub/wiki/Device-catalog)

**Offline installation** — Download the [catalog]($base/device-catalog.zpc) and its [SHA-256 checksum]($base/device-catalog.zpc.sha256). Open **Settings → Device catalog** to install.

Looking for the application? [Download Zhub for Linux](https://github.com/spinline/zhub/releases/latest).
MARKDOWN
