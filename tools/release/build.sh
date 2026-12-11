#!/bin/sh
set -eu
cd "$(dirname "$0")/../.."
case "$1" in
  mips) target=mips-unknown-linux-musl; flags="-target mips-linux-musleabi -mcpu=mips32r2+soft_float"; set -- -Z build-std=std,panic_abort ;;
  arm64) target=aarch64-unknown-linux-musl; flags="-target aarch64-linux-musl"; set -- ;;
  amd64) target=x86_64-unknown-linux-musl; flags="-target x86_64-linux-musl"; set -- ;;
  *) exit 2 ;;
esac
if [ "$target" != mips-unknown-linux-musl ]; then
    rustup target add "$target"
    export RUSTFLAGS="-C target-feature=+crt-static -C link-self-contained=yes -C linker=rust-lld"
    exec cargo build --locked --release --features matter --target "$target"
fi
mkdir -p target
linker="$PWD/target/zig-$target"
printf '%s\n' '#!/bin/sh' "exec zig cc $flags \"\$@\"" >"$linker"
chmod +x "$linker"
key=$(echo "$target" | tr 'a-z-' 'A-Z_')
env "CARGO_TARGET_${key}_LINKER=$linker" RUSTFLAGS="-C target-feature=+crt-static -C link-self-contained=no" \
  cargo build --locked --release --features matter --target "$target" "$@"
