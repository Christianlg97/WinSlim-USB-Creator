#!/usr/bin/env bash
# Prueba del menu de Ventoy WinSlim en QEMU + OVMF (UEFI) con raton virtual.
#
#   sudo ventoy-winslim/test-qemu.sh prepare [--theme] [--mbr] [--empty]  crea el USB virtual
#   sudo ventoy-winslim/test-qemu.sh run [--tablet] [--sb]      arranca QEMU en segundo plano
#   ventoy-winslim/tools/qmp.py /var/tmp/winslim-ventoy-test/qmp.sock ...
#   sudo ventoy-winslim/test-qemu.sh stop
#
#   --theme   instala el tema WinSlim igual que la aplicacion (ventoy.json)
#   --mbr     tabla de particiones MBR en vez de GPT
#   --empty   sin ISO de muestra (entrada "No se han encontrado archivos ISO...")
#   --tablet  puntero absoluto (usb-tablet) en vez de raton relativo (usb-mouse)
#   --sb      Secure Boot activo (OVMF con las claves de Microsoft)
#
# La pantalla tambien se ve por VNC en 127.0.0.1:5900.
# Requisitos: qemu-system-x86, ovmf, xorriso, exfatprogs, python3.
set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
project=$(dirname "$here")
work=${TEST_DIR:-/var/tmp/winslim-ventoy-test}
bundle=${BUNDLE:-$project/vendor/ventoy-1.1.19-winslim-linux.tar.gz}

fail() { echo "ERROR: $*" >&2; exit 1; }

action=${1:-}
[ $# -gt 0 ] && shift
theme=0 gpt=-g pointer=usb-mouse sb=0 empty=0
for arg in "$@"; do
    case "$arg" in
        --theme) theme=1 ;;
        --mbr) gpt= ;;
        --empty) empty=1 ;;
        --tablet) pointer=usb-tablet ;;
        --sb) sb=1 ;;
        *) fail "opcion desconocida: $arg" ;;
    esac
done

prepare() {
    [ "$(id -u)" = 0 ] || fail "prepare necesita root (losetup y mount)"
    [ -f "$bundle" ] || fail "no existe $bundle; ejecuta antes build.sh"
    command -v xorriso >/dev/null || fail "falta xorriso"

    rm -rf "$work"
    mkdir -p "$work/pkg" "$work/mnt" "$work/isodir" "$work/shots"
    tar -xzf "$bundle" -C "$work/pkg"
    truncate -s 2G "$work/usb.img"

    loop=$(losetup -f --show -P "$work/usb.img")
    trap 'mountpoint -q "$work/mnt" && umount "$work/mnt"; losetup -d "$loop"' EXIT

    pkgdir=$(echo "$work"/pkg/ventoy-*)
    (cd "$pkgdir" && printf 'y\ny\n' | ./Ventoy2Disk.sh -I $gpt "$loop")
    partx -u "$loop" 2>/dev/null || true
    udevadm settle 2>/dev/null || true

    mount -t exfat "${loop}p1" "$work/mnt" 2>/dev/null \
        || mount.exfat-fuse "${loop}p1" "$work/mnt" \
        || fail "no se pudo montar la particion exFAT"

    # ISO de muestra (no arrancan) para llenar y desplazar la lista.
    echo "WinSlim test" > "$work/isodir/readme.txt"
    [ "$empty" = 1 ] || for name in "Windows 11 24H2 WinSlim" "Windows 10 22H2 WinSlim" \
                "Ubuntu 24.04 LTS" "Debian 12" "Fedora 41" "Linux Mint 22" \
                "Clonezilla" "GParted Live" "Hirens BootCD PE" "Kali Linux" \
                "openSUSE Tumbleweed" "Arch Linux" "Rescue Disk" "MemTest86"; do
        xorriso -as mkisofs -quiet -V TEST -o "$work/mnt/$name.iso" "$work/isodir"
    done

    if [ "$theme" = 1 ]; then
        mkdir -p "$work/mnt/ventoy/winslim-theme"
        cp -r "$project"/assets/ventoy-theme/. "$work/mnt/ventoy/winslim-theme/"
        # El mismo ventoy.json que escribe la aplicacion (main.rs): el bloque
        # "theme" sale de theme.json, generado junto al tema.
        python3 - "$project/assets/ventoy-theme/theme.json" > "$work/mnt/ventoy/ventoy.json" <<'EOF'
import json, sys
theme = json.load(open(sys.argv[1], encoding="utf-8"))
print(json.dumps({
    "control": [
        {"VTOY_DEFAULT_MENU_MODE": "0"},
        {"VTOY_FILT_DOT_UNDERSCORE_FILE": "1"},
        {"VTOY_MENU_LANGUAGE": "es_ES"},
    ],
    "theme": theme,
    "menu_class": [{"key": "WinSlim", "class": "winslim"}],
}, indent=2, ensure_ascii=False))
EOF
    fi
    sync
    echo "USB virtual listo: $work/usb.img"
}

firmware() {
    local name
    for name in "$@"; do
        for dir in /usr/share/OVMF /usr/share/edk2/ovmf /usr/share/qemu; do
            if [ -f "$dir/$name" ]; then
                echo "$dir/$name"
                return
            fi
        done
    done
    fail "no se encontro el firmware OVMF ($*)"
}

run() {
    [ -f "$work/usb.img" ] || fail "ejecuta antes: test-qemu.sh prepare"
    local code vars machine accel
    local extra=()
    if [ "$sb" = 1 ]; then
        code=$(firmware OVMF_CODE_4M.secboot.fd OVMF_CODE.secboot.fd)
        vars=$work/vars-sb.fd
        [ -f "$vars" ] || cp "$(firmware OVMF_VARS_4M.ms.fd OVMF_VARS.ms.fd)" "$vars"
        machine=q35,smm=on
        extra=(-global driver=cfi.pflash01,property=secure,value=on)
    else
        code=$(firmware OVMF_CODE_4M.fd OVMF_CODE.fd)
        vars=$work/vars.fd
        [ -f "$vars" ] || cp "$(firmware OVMF_VARS_4M.fd OVMF_VARS.fd)" "$vars"
        machine=q35
    fi
    if [ -w /dev/kvm ]; then accel=kvm; else accel=tcg; fi

    rm -f "$work/qmp.sock"
    qemu-system-x86_64 -machine "$machine" -accel "$accel" -m 2048 -smp 2 \
        "${extra[@]}" \
        -drive if=pflash,format=raw,unit=0,readonly=on,file="$code" \
        -drive if=pflash,format=raw,unit=1,file="$vars" \
        -device qemu-xhci,id=xhci \
        -drive if=none,id=usbdisk,format=raw,file="$work/usb.img" \
        -device usb-storage,bus=xhci.0,drive=usbdisk,bootindex=0 \
        -device "$pointer",bus=xhci.0 -device usb-kbd,bus=xhci.0 \
        -vga std -display none -vnc 127.0.0.1:0 \
        -qmp unix:"$work/qmp.sock",server=on,wait=off \
        -serial file:"$work/serial.log" \
        -daemonize -pidfile "$work/qemu.pid"
    echo "QEMU en marcha ($accel, $pointer, Secure Boot=$sb). QMP: $work/qmp.sock"
}

stop() {
    if [ -f "$work/qemu.pid" ]; then
        kill "$(cat "$work/qemu.pid")" 2>/dev/null || true
        rm -f "$work/qemu.pid"
    fi
}

case "$action" in
    prepare) prepare ;;
    run) run ;;
    stop) stop ;;
    *) sed -n '2,16p' "$0"; exit 1 ;;
esac
