#!/usr/bin/env bash
# Genera los paquetes "Ventoy WinSlim" que integra WinSlim USB Creator:
# el paquete oficial de Ventoy sin cambios salvo la particion VTOYEFI, a la
# que se anade el GRUB con puntero de raton (/grub/pointer/) y el traspaso
# desde el GRUB oficial (grub.cfg). Ver README.md.
#
# Requisitos (Linux o WSL): docker o podman, curl, git, patch, xz, zip,
# unzip, mtools, dosfstools, sha256sum.
#
# Uso: ventoy-winslim/build.sh            compila y empaqueta en ../vendor
#      WORK_DIR=/ruta ventoy-winslim/build.sh
set -euo pipefail

VENTOY_VERSION=1.1.19
VENTOY_COMMIT=ddea24e438671d4ce84e2223ae050ad9f5e0766c
VENTOY_WINDOWS_SHA256=08c5b2ffabcb81da89eb24fc3607842cb58ada3ee67579f16682208aef685b00
VENTOY_LINUX_SHA256=7eaa775fc5ecaef75ee81b5f0e98c976560db8e1d4032190ea8d70144da1e4a9
GRUB_SHA256=e5292496995ad42dabe843a0192cf2a2c502e7ffcc7479398232b10a472df77d

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
project=$(dirname "$here")
work=${WORK_DIR:-$HOME/.cache/winslim-ventoy}
dl=$work/dl
image=winslim-ventoy-build:centos7
bundle=ventoy-$VENTOY_VERSION-winslim

fail() { echo "ERROR: $*" >&2; exit 1; }

for tool in curl git patch xz gzip zip unzip mcopy mmd mdir fsck.vfat sha256sum; do
    command -v "$tool" >/dev/null || fail "falta la herramienta '$tool'"
done
if [ -n "${CONTAINER_TOOL:-}" ]; then
    engine=$CONTAINER_TOOL
elif command -v docker >/dev/null; then
    engine=docker
elif command -v podman >/dev/null; then
    engine=podman
else
    fail "se necesita docker o podman"
fi

fetch() {
    local url=$1 file=$2 sha=$3
    if [ ! -f "$dl/$file" ] || ! echo "$sha  $dl/$file" | sha256sum -c --status; then
        echo "Descargando $file ..."
        curl -fL --retry 3 -o "$dl/$file.part" "$url"
        mv "$dl/$file.part" "$dl/$file"
    fi
    echo "$sha  $dl/$file" | sha256sum -c --quiet || fail "SHA-256 incorrecto: $file"
}

mkdir -p "$dl"
fetch https://ftp.gnu.org/gnu/grub/grub-2.04.tar.xz grub-2.04.tar.xz "$GRUB_SHA256"
for os in windows linux; do
    if [ "$os" = windows ]; then ext=zip sha=$VENTOY_WINDOWS_SHA256; else ext=tar.gz sha=$VENTOY_LINUX_SHA256; fi
    fetch "https://github.com/ventoy/Ventoy/releases/download/v$VENTOY_VERSION/ventoy-$VENTOY_VERSION-$os.$ext" \
        "ventoy-$VENTOY_VERSION-$os.$ext" "$sha"
done

if [ ! -d "$dl/ventoy-src/.git" ]; then
    git clone --quiet --depth 1 --branch "v$VENTOY_VERSION" https://github.com/ventoy/Ventoy.git "$dl/ventoy-src"
fi
[ "$(git -C "$dl/ventoy-src" rev-parse HEAD)" = "$VENTOY_COMMIT" ] \
    || fail "el codigo de Ventoy no corresponde al commit $VENTOY_COMMIT"

echo "Preparando el arbol de GRUB ..."
rm -rf "$work/src" "$work/out"
mkdir -p "$work/src" "$work/out"
tar -xf "$dl/grub-2.04.tar.xz" -C "$work/src" --strip-components=1
cp -a "$dl/ventoy-src/GRUB2/MOD_SRC/grub-2.04/." "$work/src/"
patch -d "$work/src" -p1 --forward --no-backup-if-mismatch < "$here/patches/grub-pointer.patch"

echo "Compilando GRUB en el contenedor ($engine) ..."
"$engine" build -q -t "$image" "$here" >/dev/null
"$engine" run --rm \
    -v "$work/src:/src" -v "$here:/winslim:ro" -v "$work/out:/out" \
    "$image" bash /winslim/container-build.sh

package() {
    local os=$1 archive=$2
    local root=$work/pkg/$os
    local pkg=$root/ventoy-$VENTOY_VERSION
    local img=$work/pkg/ventoy.disk.img

    echo "Empaquetando $os ..."
    rm -rf "$root"
    mkdir -p "$root"
    case "$archive" in
        *.zip) unzip -q "$dl/$archive" -d "$root" ;;
        *) tar -xzf "$dl/$archive" -C "$root" ;;
    esac
    [ -f "$pkg/ventoy/ventoy.disk.img.xz" ] || fail "estructura inesperada en $archive"

    xz -dc "$pkg/ventoy/ventoy.disk.img.xz" > "$img"
    export MTOOLS_SKIP_CHECK=1
    # Fechas fijas en la FAT para que dos compilaciones den el mismo paquete.
    export SOURCE_DATE_EPOCH
    SOURCE_DATE_EPOCH=$(git -C "$dl/ventoy-src" log -1 --format=%ct)
    mmd -i "$img" ::/grub/pointer
    mcopy -i "$img" "$work/out/grubx64.efi" "$work/out/grubia32.efi" ::/grub/pointer/
    mcopy -i "$img" "$here"/pointer/*.png ::/grub/pointer/

    rm -rf "$work/pkg/cfg"
    mkdir -p "$work/pkg/cfg/grub"
    mcopy -i "$img" ::/grub/grub.cfg "$work/pkg/cfg/grub/grub.cfg"
    patch -d "$work/pkg/cfg" -p1 --forward --no-backup-if-mismatch < "$here/patches/grub-cfg.patch"
    mcopy -o -i "$img" "$work/pkg/cfg/grub/grub.cfg" ::/grub/grub.cfg

    fsck.vfat -n "$img" >/dev/null || fail "la imagen VTOYEFI quedo inconsistente"
    [ "$(stat -c %s "$img")" = 33554432 ] || fail "la imagen VTOYEFI debe medir 32 MiB"
    echo "  VTOYEFI: $(mdir -i "$img" ::/ | tail -n 1 | sed 's/^ *//')"
    # Mismo formato que el original: LZMA2 preset 6 y CRC32, que es lo que
    # admite el descompresor integrado en Ventoy2Disk.exe.
    xz --check=crc32 -6 -c "$img" > "$pkg/ventoy/ventoy.disk.img.xz"
    rm -f "$img"

    local out=$project/vendor/$bundle-$os
    case "$archive" in
        *.zip)
            rm -f "$out.zip"
            (cd "$root" && find "ventoy-$VENTOY_VERSION" | LC_ALL=C sort | zip -q -X -9 "$out.zip" -@)
            sha256sum "$out.zip"
            ;;
        *)
            rm -f "$out.tar.gz"
            tar --sort=name --owner=0 --group=0 --numeric-owner \
                -C "$root" -cf - "ventoy-$VENTOY_VERSION" | gzip -n -9 > "$out.tar.gz"
            sha256sum "$out.tar.gz"
            ;;
    esac
}

package windows "ventoy-$VENTOY_VERSION-windows.zip"
package linux "ventoy-$VENTOY_VERSION-linux.tar.gz"
echo "Listo. GRUB con puntero en $work/out; paquetes en $project/vendor."
echo "Actualiza VENTOY_SHA256 (windows.rs) y la tabla de AI_MAP.md con los hashes anteriores."
