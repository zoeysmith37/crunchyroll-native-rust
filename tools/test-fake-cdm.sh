#!/bin/sh
# The Widevine host (crates/player/src/cdm.rs) and the app's luna fallback (crates/tv/src/luna.rs) against stand-ins for
# LG's libraries, on a Linux computer: builds crates/player/tests/fake_cdm/fake_cdm.cpp (twice: plain, and registering
# on luna like LG's wrapper) and crates/tv/tests/fake_luna/fake_luna.c, and runs the tests that use them.
set -e
cd "$(dirname "$0")/.."
out=$(mktemp -d)
trap 'rm -rf "$out"' EXIT
CXX=${CXX:-c++}
CC=${CC:-cc}
# "wrapper" in the names: the tests check they're taken for the newer library
$CXX -std=c++17 -O1 -shared -fPIC -o "$out/libfake-widevine-wrapper.so" crates/player/tests/fake_cdm/fake_cdm.cpp -lpthread
mkdir -p "$out/luna"
$CC -O1 -shared -fPIC -Wl,-soname,libluna-service2.so.3 -o "$out/luna/libluna-service2.so.3" crates/tv/tests/fake_luna/fake_luna.c
$CXX -std=c++17 -O1 -shared -fPIC -DFAKE_LUNA -o "$out/libfake-luna-widevine-wrapper.so" \
	crates/player/tests/fake_cdm/fake_cdm.cpp -L"$out/luna" -l:libluna-service2.so.3 -lpthread
CRUNCHY_FAKE_CDM="$out/libfake-widevine-wrapper.so" cargo test -p crunchy-player --test fake_cdm -- --nocapture
LD_LIBRARY_PATH="$out/luna" CRUNCHY_FAKE_LUNA_CDM="$out/libfake-luna-widevine-wrapper.so" \
	cargo test -p crunchy-tv --bin crunchy luna -- --nocapture
