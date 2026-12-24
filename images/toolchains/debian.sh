# shellcheck shell=bash
# What the relocate.sh scripts of the bundles share. Sourced in the build stage of a Dockerfile,
# which is Debian and has patchelf on PATH.

# Usage: record_package <bundle> <Debian package>
#
# Puts what Debian says about a package into the bundle: its licence, and its version where
# scanners and SBOM tools look for it.
record_package() {
    mkdir -p "$1/etc" "$1/var/lib/dpkg/status.d"
    cp -L /etc/os-release "$1/etc/os-release"
    dpkg-query --status "$2" > "$1/var/lib/dpkg/status.d/$2"
    install -D -m 0644 "/usr/share/doc/$2/copyright" "$1/share/doc/$2/copyright"
}

# Usage: package_of <file>
package_of() {
    dpkg -S "$(realpath "$1")" | cut -d: -f1
}

# Usage: bring_libraries <bundle> <library directory in it> <directory in it>...
#
# Copies the Debian libraries that the programs and libraries in the directories need, except
# glibc, into the library directory, and makes them load from there. Fails when one of them would
# still load a library from outside the bundle, or not find one.
bring_libraries() {
    local home="$1" lib="$2" file library package up
    shift 2
    local elf=()
    while IFS= read -r -d '' file; do
        if [ -n "$(patchelf --print-needed "$file" 2> /dev/null)" ]; then elf+=("$file"); fi
    done < <(find "$@" -type f \( -perm /111 -o -name '*.so*' \) -print0)

    ldd "${elf[@]}" > /tmp/ldd
    # What ldd says about a library that is not loaded from the bundle: its path outside, when
    # the bundle has a copy, or that there is none.
    echo '=> not found' > /tmp/outside
    mkdir -p "$lib"
    while IFS= read -r library; do
        file="$lib/$(basename "$library")"
        if [ ! -e "$file" ]; then
            package="$(package_of "$library")"
            if [ "$package" = libc6 ]; then continue; fi
            cp -L "$library" "$file"
            elf+=("$file")
            record_package "$home" "$package"
        fi
        echo " $library " >> /tmp/outside
    done < <(awk -v home="$home/" '$2 == "=>" && $3 ~ /^\// && index($3, home) != 1 { print $3 }' \
        /tmp/ldd | sort -u)

    for file in "${elf[@]}"; do
        if ldd "$file" | grep -qFf /tmp/outside; then
            up="$(realpath --relative-to="$(dirname "$file")" "$lib")"
            # shellcheck disable=SC2016 # $ORIGIN is for the dynamic linker
            patchelf --set-rpath '$ORIGIN/'"$up" "$file"
        fi
    done
    if ldd "${elf[@]}" | grep -Ff /tmp/outside; then return 1; fi
}
