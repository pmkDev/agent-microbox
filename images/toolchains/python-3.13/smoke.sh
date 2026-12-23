#!/bin/sh
# Runs in microbox-base as the user `agent`, without a network, with the bundle at its place and
# `bin` on PATH (images/toolchains/check.sh). $1 is the bundle's version.
set -eu

test "$(python3 -c 'import platform; print(platform.python_version())')" = "$1"
# Every compiled module loads: all shared libraries are in the bundle.
python3 - <<'PY'
import importlib
import pathlib
import ssl
import sysconfig

modules = sorted(
    path.name.split(".")[0]
    for path in pathlib.Path(sysconfig.get_path("platstdlib"), "lib-dynload").glob("*.so")
)
for name in modules:
    importlib.import_module(name)
# The box's trust store, where the runtime CA goes (INV-15).
assert pathlib.Path(ssl.get_default_verify_paths().capath).is_dir()
with open("/proc/self/maps") as maps:
    mapped = {line.split()[-1] for line in maps if ".so" in line}
glibc = ("libc.so", "libm.so", "ld-linux", "libpthread", "libdl", "librt", "libutil",
         "libresolv", "libnss", "libnsl")
foreign = [path for path in mapped
           if not path.startswith("/opt/microbox/")
           and not pathlib.Path(path).name.startswith(glibc)]
assert not foreign, f"libraries of the image, not of the bundle: {foreign}"
print(f"{len(modules)} compiled modules load")
PY
python3 -m venv /tmp/venv
/tmp/venv/bin/pip --version
pip --version
