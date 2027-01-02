#!/usr/bin/env bash
# Puts the headless shell of Playwright's image into its directory in the box, laid out as
# Playwright expects its browsers, so that it needs nothing of the box's image but glibc. Runs in
# the build stage of the Dockerfile.
#
# Usage: relocate.sh <directory in the box> <Playwright version> <Chromium revision>
set -euo pipefail
# shellcheck source=images/toolchains/debian.sh
. "$(dirname "$0")/debian.sh"

home="$1" playwright="$2" revision="$3"
version="$(basename "$home")"
browsers="$home/browsers"
shell="chromium_headless_shell-$revision/chrome-headless-shell-linux64"
mkdir -p "$browsers/chromium_headless_shell-$revision" "$home/bin" "$home/lib" "$home/etc" \
    "$home/share/fonts"
cp -a "/ms-playwright/$shell" "$browsers/chromium_headless_shell-$revision/"
ln -s "../browsers/$shell/chrome-headless-shell" "$home/bin/chrome-headless-shell"

# NSS loads these itself, so no program says that it needs them.
for module in libsoftokn3.so libfreebl3.so libfreeblpriv3.so libnssckbi.so; do
    cp -L "/usr/lib/x86_64-linux-gnu/$module" "$home/lib/"
    record_package "$home" "$(package_of "/usr/lib/x86_64-linux-gnu/$module")"
done

# Without a font a page has no text at all, and the box's image has none. These stand in for
# Arial, Times New Roman and Courier, and draw emoji.
for package in fonts-liberation fonts-noto-color-emoji; do
    record_package "$home" "$package"
    dpkg -L "$package" | grep '\.ttf$' | xargs -I{} cp -L {} "$home/share/fonts/"
done
cat > "$home/etc/fonts.conf" <<CONF
<?xml version="1.0"?>
<!DOCTYPE fontconfig SYSTEM "urn:fontconfig:fonts.dtd">
<fontconfig>
  <dir>$home/share/fonts</dir>
  <cachedir prefix="xdg">fontconfig</cachedir>
  <alias><family>sans-serif</family><prefer><family>Liberation Sans</family></prefer></alias>
  <alias><family>serif</family><prefer><family>Liberation Serif</family></prefer></alias>
  <alias><family>monospace</family><prefer><family>Liberation Mono</family></prefer></alias>
</fontconfig>
CONF

# Read by the box's profile for toolchains. An image with fonts of its own keeps them.
cat > "$home/etc/microbox-env.sh" <<ENV
export PLAYWRIGHT_BROWSERS_PATH='$browsers'
[ -f /etc/fonts/fonts.conf ] || export FONTCONFIG_FILE='$home/etc/fonts.conf'
ENV

# Another Playwright looks for another build under another number, and would only say that it is
# missing and to download it, which a box cannot. So every other number leads to this script,
# whose words Playwright shows with its error.
cat > "$home/bin/microbox-wrong-playwright" <<WRONG
#!/bin/sh
echo "microbox: this box has Chromium $version, which only Playwright $playwright drives. This \
project uses another Playwright version: set it to $playwright, or ask for the Chromium bundle \
that fits it (docs/configuration.md, Chromium)." >&2
exit 1
WRONG
chmod 0755 "$home/bin/microbox-wrong-playwright"
for other in $(seq 1000 1999); do
    [ "$other" != "$revision" ] || continue
    directory="$browsers/chromium_headless_shell-$other"
    # Where Playwright looks, and where its older versions did.
    mkdir -p "$directory/chrome-headless-shell-linux64" "$directory/chrome-linux"
    ln -s ../../../bin/microbox-wrong-playwright \
        "$directory/chrome-headless-shell-linux64/chrome-headless-shell"
    ln -s ../../../bin/microbox-wrong-playwright "$directory/chrome-linux/headless_shell"
    # Up to 1.48, Playwright runs headless in the full Chromium.
    mkdir -p "$browsers/chromium-$other/chrome-linux"
    ln -s ../../../bin/microbox-wrong-playwright "$browsers/chromium-$other/chrome-linux/chrome"
done

bring_libraries "$home" "$home/lib" "$browsers/$shell" "$home/lib"
