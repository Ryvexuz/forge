#!/usr/bin/env bash
# Build GDAL 3.13.3 with GDAL_USE_GEOS=OFF beside the existing GEOS-linked SDK.
# Does not modify or replace the default proj-gdal install.

set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
SDK_PREFIX="${BROADSWORD_SDK_PREFIX:-$HOME/.local/share/broadsword-sdk}"
GEOS_SDK="${GEOS_SDK_PREFIX:-$SDK_PREFIX/proj-gdal-9.9.0-3.13.3-linux-x86_64}"
INSTALL_PREFIX="${GEOS_FREE_PREFIX:-$SDK_PREFIX/proj-gdal-nogeos-9.9.0-3.13.3-linux-x86_64}"
CACHE="${BROADSWORD_SDK_CACHE:-$HOME/.cache/bs-sdk-src}"
BUILD_ROOT="${BROADSWORD_SDK_BUILD:-$HOME/.cache/bs-sdk-build}/gdal-nogeos-3.13.3"
JOBS="${BROADSWORD_BUILD_JOBS:-4}"

GDAL_ARCHIVE="gdal-3.13.3.tar.xz"
GDAL_URL="https://download.osgeo.org/gdal/3.13.3/gdal-3.13.3.tar.xz"
GDAL_SHA256="a3348c2102dd91962290007d7c293b467bb1b0cd89f086f24bb97b9b653a9804"

log() { printf '[gdal-nogeos] %s\n' "$*"; }
die() { printf '[gdal-nogeos] error: %s\n' "$*" >&2; exit 1; }

need() { command -v "$1" >/dev/null 2>&1 || die "missing command: $1"; }
need cmake
need ninja
need tar
need curl
need sha256sum
need python3

if [[ ! -e "$GEOS_SDK/lib/libgdal.so.39" || ! -e "$GEOS_SDK/lib/libproj.so.25" ]]; then
    die "GEOS-linked SDK not found at $GEOS_SDK. Build Broadsword native/build/build-proj-gdal.sh first."
fi

mkdir -p "$CACHE" "$BUILD_ROOT"
archive="$CACHE/$GDAL_ARCHIVE"
if [[ ! -f "$archive" ]]; then
    log "Downloading $GDAL_URL"
    curl -L --fail --retry 4 --retry-delay 4 -o "$archive.partial" "$GDAL_URL"
    mv "$archive.partial" "$archive"
fi
echo "$GDAL_SHA256  $archive" | sha256sum -c -

rm -rf "$BUILD_ROOT/src" "$BUILD_ROOT/build" "$INSTALL_PREFIX"
mkdir -p "$BUILD_ROOT/src" "$INSTALL_PREFIX"
tar -xJf "$archive" -C "$BUILD_ROOT/src"
GDAL_SRC="$BUILD_ROOT/src/gdal-3.13.3"

log "Configuring GDAL 3.13.3 with GDAL_USE_GEOS=OFF"
cmake -S "$GDAL_SRC" -B "$BUILD_ROOT/build" -G Ninja \
    -DCMAKE_BUILD_TYPE=Release \
    -DCMAKE_INSTALL_PREFIX="$INSTALL_PREFIX" \
    -DCMAKE_PREFIX_PATH="$GEOS_SDK" \
    -DCMAKE_INSTALL_LIBDIR=lib \
    -DBUILD_SHARED_LIBS=ON \
    -DGDAL_AUTOLOAD_PLUGINS=OFF \
    -DGDAL_USE_EXTERNAL_LIBS=OFF \
    -DGDAL_USE_SQLITE3=ON \
    -DGDAL_USE_GEOS=OFF \
    -DGDAL_USE_CURL=ON \
    -DGDAL_USE_ZLIB=ON \
    -DGDAL_USE_EXPAT=ON \
    -DGDAL_USE_TIFF_INTERNAL=ON \
    -DGDAL_USE_GEOTIFF_INTERNAL=ON \
    -DGDAL_USE_PNG_INTERNAL=ON \
    -DGDAL_USE_JPEG_INTERNAL=ON \
    -DGDAL_USE_POPPLER=OFF \
    -DGDAL_USE_MYSQL=OFF \
    -DGDAL_USE_GSL=OFF \
    -DGDAL_USE_SFCGAL=OFF \
    -DBUILD_PYTHON_BINDINGS=OFF \
    -DBUILD_JAVA_BINDINGS=OFF \
    -DBUILD_CSHARP_BINDINGS=OFF \
    -DBUILD_TESTING=OFF \
    -DCMAKE_INSTALL_RPATH="\$ORIGIN:\$ORIGIN/../lib:$GEOS_SDK/lib"

log "Building GDAL with -j$JOBS"
cmake --build "$BUILD_ROOT/build" --parallel "$JOBS"
cmake --install "$BUILD_ROOT/build"

# Reuse PROJ, data files and non-GEOS runtime libs from the comparison SDK.
mkdir -p "$INSTALL_PREFIX/lib" "$INSTALL_PREFIX/share" "$INSTALL_PREFIX/bin"
for lib in libproj.so.25 libproj.so libsqlite3.so libsqlite3.so.0 libtiff.so.6 libtiff.so \
           libcurl.so.4 libcurl.so libz.so libz.so.1 liblzma.so liblzma.so.5 libexpat.so \
           libexpat.so.1 libzstd.so libzstd.so.1; do
    if [[ -e "$GEOS_SDK/lib/$lib" && ! -e "$INSTALL_PREFIX/lib/$lib" ]]; then
        cp -a "$GEOS_SDK/lib/$lib" "$INSTALL_PREFIX/lib/"
    fi
done
if [[ -d "$GEOS_SDK/share/proj" && ! -d "$INSTALL_PREFIX/share/proj" ]]; then
    cp -a "$GEOS_SDK/share/proj" "$INSTALL_PREFIX/share/proj"
fi
if [[ -d "$GEOS_SDK/share/gdal" && ! -d "$INSTALL_PREFIX/share/gdal" ]]; then
    cp -a "$GEOS_SDK/share/gdal" "$INSTALL_PREFIX/share/gdal"
fi
for tool in gdalinfo ogrinfo ogr2ogr gdal_translate; do
    if [[ -x "$GEOS_SDK/bin/$tool" && ! -x "$INSTALL_PREFIX/bin/$tool" ]]; then
        cp -a "$GEOS_SDK/bin/$tool" "$INSTALL_PREFIX/bin/$tool"
    fi
done

INV="$INSTALL_PREFIX/driver-inventory.txt"
{
    echo "prefix=$INSTALL_PREFIX"
    echo "gdal_use_geos=OFF"
    echo "=== ldd libgdal ==="
    LD_LIBRARY_PATH="$INSTALL_PREFIX/lib:$GEOS_SDK/lib" ldd "$INSTALL_PREFIX/lib/libgdal.so.39" || true
    echo "=== geos linkage ==="
    if LD_LIBRARY_PATH="$INSTALL_PREFIX/lib:$GEOS_SDK/lib" ldd "$INSTALL_PREFIX/lib/libgdal.so.39" | grep -qi geos; then
        echo "FAIL: libgdal still links GEOS"
    else
        echo "OK: libgdal does not link GEOS"
    fi
    echo "=== formats ==="
    GDAL_DATA="$INSTALL_PREFIX/share/gdal" PROJ_DATA="$INSTALL_PREFIX/share/proj" \
        LD_LIBRARY_PATH="$INSTALL_PREFIX/lib:$GEOS_SDK/lib" \
        "$INSTALL_PREFIX/bin/gdalinfo" --formats || true
} > "$INV"

if grep -q "FAIL: libgdal still links GEOS" "$INV"; then
    die "GEOS-free GDAL still links GEOS; see $INV"
fi

PROBE_BIN="$BUILD_ROOT/gdal_ops_probe"
cc -O2 "$ROOT/native/geos-free/gdal_ops_probe.c" -o "$PROBE_BIN" \
    -I"$INSTALL_PREFIX/include" -L"$INSTALL_PREFIX/lib" -lgdal \
    -Wl,-rpath,"$INSTALL_PREFIX/lib"
{
    echo "library=$INSTALL_PREFIX/lib/libgdal.so.39"
    LD_LIBRARY_PATH="$INSTALL_PREFIX/lib:$GEOS_SDK/lib" \
        GDAL_DATA="$INSTALL_PREFIX/share/gdal" \
        "$PROBE_BIN"
} > "$INSTALL_PREFIX/operation-inventory.txt"
cat "$INSTALL_PREFIX/operation-inventory.txt"

log "GEOS-free GDAL installed at $INSTALL_PREFIX"
log "Driver inventory: $INV"
