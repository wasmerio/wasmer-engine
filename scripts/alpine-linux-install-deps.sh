#!/usr/bin/env sh
# Install package dependencies on Alpine linux.
#
# This script is used by the CI!

apk update
# `build-base` provides gcc, g++, libc-dev (musl-dev), binutils, and the
# /usr/bin/cc -> /usr/bin/gcc symlink that rustc invokes to link host-side
# build scripts (proc-macro2, quote, libc, serde_core, ...). Without it,
# `cargo build` fails with `error: linker 'cc' not found` on alpine:edge
# images that no longer ship a host C toolchain by default.
apk add build-base bash make curl cmake ninja clang23 zstd-static llvm23-dev clang23-static llvm23-static ncurses-static zlib-static tar libxml2-static xz-static

# Alpine builds libzstd.a with `-flto -ffat-lto-objects`. GCC only reads LTO
# bytecode of its own version, so linking fails whenever Alpine edge has a newer
# GCC than the one that built the package. Drop the bytecode and link the
# regular object code, which fat objects also contain.
objcopy --remove-section='.gnu.lto_*' --remove-section='.gnu.debuglto_*' /usr/lib/libzstd.a

# A workaround for an unreleased clang-sys crate fix:
# https://github.com/rust-lang/rust-bindgen/issues/2360#issuecomment-2367084230
cat >/usr/bin/llvm-config <<'EOF'
#!/usr/bin/env bash

if [ "$1" = "--libs" ]; then
    echo `/usr/bin/llvm-config-23 "$@" "--link-static"` -lzstd
else
    /usr/bin/llvm-config-23 "$@"
fi
EOF
chmod +x /usr/bin/llvm-config
