#!/bin/sh
# Runs in microbox-base as the user `agent`, without a network, with the bundle at its place and
# `bin` on PATH (images/toolchains/check.sh). $1 is the bundle's version.
set -eu

home="/opt/microbox/toolchains/rust/$1"
test "$(rustc --version | cut -d' ' -f2)" = "$1"
test "$(rustc --print sysroot)" = "$home"
cargo --version
cargo fmt --version
cargo clippy --version
rustdoc --version

# The C compiler sees its own headers and libraries only, never the image's.
mkdir /tmp/c
cd /tmp/c
cat > hello.c <<'C'
#include <math.h>
#include <pthread.h>
#include <stdio.h>

static void *root(void *number) {
    *(double *)number = sqrt(*(double *)number);
    return NULL;
}

int main(void) {
    volatile double number = 1764;
    pthread_t thread;
    if (pthread_create(&thread, NULL, root, (void *)&number) != 0) return 1;
    if (pthread_join(thread, NULL) != 0) return 1;
    printf("%.0f\n", number);
    return 0;
}
C
cc -Wall -O2 -M hello.c | tr -s '\\[:space:]' '\n' | grep '^/' > headers
if grep -v "^$home/gcc/" headers; then exit 1; fi
for options in "" "-static" "-g -fstack-protector-strong"; do
    # shellcheck disable=SC2086 # several options
    cc -Wall -O2 $options -o hello hello.c -lm -lpthread
    test "$(./hello)" = 42
done
strip hello
test "$(./hello)" = 42
