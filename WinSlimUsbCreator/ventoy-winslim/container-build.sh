#!/bin/bash
# Se ejecuta dentro del contenedor CentOS 7 (ver Dockerfile).
#   /src      arbol GRUB 2.04 + MOD_SRC de Ventoy + parche del puntero
#   /winslim  esta carpeta (solo lectura)
#   /out      salida: grubx64.efi y grubia32.efi
set -euo pipefail

cd /src
jobs=$(nproc)

# La misma lista de modulos que el grubx64_real.efi oficial (install.sh de
# Ventoy), para que el grub.cfg funcione igual en ambos GRUB.
modules=$(sed -n 's/^all_modules_uefi="\(.*\)"$/\1/p' /src/install.sh)
if [ -z "$modules" ]; then
    echo "No se encontro all_modules_uefi en install.sh" >&2
    exit 1
fi

build() {
    local target=$1 format=$2 output=$3
    local prefix=/tmp/grub-$format

    echo "======== GRUB $format ========"
    make distclean >/dev/null 2>&1 || true
    ./autogen.sh >/dev/null
    if [ "$target" = "i386" ]; then
        ./configure --target=i386 --with-platform=efi --prefix="$prefix" >/dev/null
    else
        ./configure --with-platform=efi --prefix="$prefix" >/dev/null
    fi
    make -j"$jobs" >/dev/null
    make install >/dev/null

    "$prefix/bin/grub-mkimage" \
        --directory "$prefix/lib/grub/$format" \
        --config /winslim/embed.cfg \
        --prefix '(,2)/grub' \
        --output "/out/$output" \
        --format "$format" \
        --compression auto \
        $modules
    ls -l "/out/$output"
}

build x86_64 x86_64-efi grubx64.efi
build i386 i386-efi grubia32.efi
