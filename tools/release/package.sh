#!/bin/sh
set -eu
cd "$(dirname "$0")/../.."
case "$1" in
  mips) target=mips-unknown-linux-musl ;;
  arm64) target=aarch64-unknown-linux-musl ;;
  amd64) target=x86_64-unknown-linux-musl ;;
  *) exit 2 ;;
esac
name=zhub-linux-$1
out=target/packages/$name
mkdir -p "$out"
cp "target/$target/release/zhub" deploy/S99zhub deploy/zhub.service deploy/install.sh deploy/zhub.toml.example "$out/"
cp LICENSE NOTICE README.md CHANGELOG.md "$out/"
(cd "$out" && shasum -a 256 zhub S99zhub zhub.service install.sh zhub.toml.example > manifest.sha256)
export COPYFILE_DISABLE=1
tar -C target/packages -czf "target/packages/$name.tar.gz" "$name"
