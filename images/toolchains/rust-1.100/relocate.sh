#!/usr/bin/env bash
# Puts a Rust toolchain into its directory in the box, with the C compiler and linker cargo needs
# to link a program and to build crates that hold C code. They need nothing of the box's image but
# glibc. Runs in the build stage of the Dockerfile.
#
# Usage: relocate.sh <directory in the box> <toolchain> <component archive of its release>...
#
# The C part is Debian's gcc and binutils under gcc/, laid out like a root filesystem: gcc finds
# its own parts relative to itself, and headers, start files and libraries to link against below
# `--sysroot`, which bin/cc sets.
set -euo pipefail
# shellcheck source=images/toolchains/debian.sh
. "$(dirname "$0")/debian.sh"

home="$1"
rust="$2"
mkdir -p "$home"
cp -a "$rust/bin" "$rust/lib" "$rust/share" "$home/"
# An archive holds <archive>/<component>/, laid out like the toolchain, and an installer.
for archive in "${@:3}"; do
    tar -xzf "$archive" -C "$home" --strip-components=2 --no-same-owner --wildcards \
        '*/*/bin/*' '*/*/share/*'
done
# They need a debugger, which the bundle has not.
rm -f "$home"/bin/rust-gdb "$home"/bin/rust-gdbgui "$home"/bin/rust-lldb
bring_libraries "$home" "$home/lib" "$home/bin" "$home/lib"
# Syft and Grype know Rust by the compiler's version in the debug information of the standard
# library. Rust 1.100 compresses it, and they search the file as it is; ../scan.sh would fail.
objcopy --decompress-debug-sections "$home"/lib/rustlib/*/lib/libstd-*.so

triple="$(gcc -dumpmachine)"
major="$(gcc -dumpversion)"
root="$home/gcc"
mkdir -p "$root/usr/bin" "$root/lib64"

# Usage: take <file> <file in the bundle>
take() {
    install -D -m 0755 "$(realpath "$1")" "$2"
    record_package "$home" "$(package_of "$1")"
}
take "/usr/bin/gcc-$major" "$root/usr/bin/gcc"
# Without lto1: link-time optimisation of C code is left out, it is as large as the compiler.
for part in cc1 collect2 lto-wrapper liblto_plugin.so; do
    take "$(gcc -print-prog-name="$part")" "$root/usr/libexec/gcc/$triple/$major/$part"
done
for tool in ar as ld nm objcopy objdump ranlib readelf strip; do
    take "/usr/bin/$tool" "$root/usr/bin/$tool"
    ln -s "../gcc/usr/bin/$tool" "$home/bin/$tool"
done

# What C code is compiled and linked against, without the sanitizers, the character sets and the
# kernel headers of other architectures.
for package in libc6 libc6-dev "libgcc-$major-dev" libgcc-s1 linux-libc-dev; do
    dpkg -L "$package" | grep -E '^/usr/(include|lib)/' \
        | grep -vE '/gconv/|/lib[a-z]*san(_[a-z]*)?\.|/linux/uapi/([^x]|x[^8])' \
        | while IFS= read -r file; do
            if [ -L "$file" ] || [ ! -d "$file" ]; then printf '%s\0' "${file#/}"; fi
        done \
        | tar -c -C / --null --files-from=- | tar -x -C "$root"
    record_package "$home" "$package"
done
ln -s usr/lib "$root/lib"
ln -s "../usr/lib/$triple/ld-linux-x86-64.so.2" "$root/lib64/ld-linux-x86-64.so.2"
# Links to libraries that are not here: the shared OpenMP, transactions and the like.
find "$root" -xtype l -delete

bring_libraries "$home" "$root/lib-tools" "$root/usr/bin" "$root/usr/libexec"

cat > "$home/bin/cc" <<CC
#!/bin/sh
exec $root/usr/bin/gcc --sysroot=$root -B$root/usr/bin/ "\$@"
CC
chmod 0755 "$home/bin/cc"
ln -s cc "$home/bin/gcc"
