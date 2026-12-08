# Ventoy WinSlim (puntero de ratón)

Genera los paquetes `vendor/ventoy-1.1.19-winslim-*` que instala WinSlim USB
Creator. Son los paquetes oficiales de Ventoy 1.1.19. Solo cambia la partición
VTOYEFI (`ventoy/ventoy.disk.img.xz`), que recibe:

- `/grub/pointer/grubx64.efi` y `grubia32.efi`: el GRUB de Ventoy 1.1.19
  compilado con el parche `patches/grub-pointer.patch`. Usa la misma lista de
  módulos y el mismo `--prefix` que el GRUB oficial, más `embed.cfg`, que
  define `vtoy_pointer_grub=1`.
- `/grub/pointer/{arrow,hand}_{32,48,64}.png`: los cursores de WSCore
  (`cursors/*.cur`), convertidos con `tools/cur2png.py`.
- `/grub/grub.cfg` con `patches/grub-cfg.patch`.

## Cómo funciona

La cadena de arranque firmada de Ventoy no cambia:
shim → VtoyShim → `grubx64_real.efi`. El GRUB oficial ejecuta su `grub.cfg`
hasta `vt_update_sb_policy`. En ese punto, en UEFI x64/IA32, salta con
`chainloader` al GRUB con puntero. Este vuelve a ejecutar el mismo
`grub.cfg`, con `vtoy_pointer_grub` definido para no repetir el salto.

El salto no se hace en estos casos, y el GRUB oficial sigue igual que siempre:

- BIOS Legacy.
- `VTOY_SECURE_BOOT_POLICY=1`: con esa política solo arrancan imágenes firmadas.
- Arranque por red (tftp).
- El archivo no existe o falla al cargarse.

En el menú gráfico:

- El puntero aparece al mover el ratón por primera vez.
- Pasar por encima de una entrada la selecciona y el puntero cambia a la mano.
- Clic izquierdo (al soltar) en una entrada = Enter.
- Clic derecho = Esc (volver atrás).
- La rueda equivale a las flechas.
- Cualquier actividad del ratón detiene la cuenta atrás.

Fuera del menú (preguntas de Ventoy), el clic izquierdo es Enter y el derecho
es Esc. Admite ratones y touchpads (`EFI_SIMPLE_POINTER_PROTOCOL`) y pantallas
táctiles, tabletas y máquinas virtuales (`EFI_ABSOLUTE_POINTER_PROTOCOL`).

Ajustes desde la consola de GRUB o un `grub.cfg` propio:

- `set pointer_speed=150`: velocidad en %, de 10 a 1000.
- `pointer_info`: lista los dispositivos y muestra su estado en vivo.

Un tema puede incluir sus propios cursores en `pointer/` junto a su
`theme.txt`, con los mismos nombres. El punto activo es el centro de la imagen.

## Compilar

Desde Linux o WSL2, con docker o podman:

```sh
sudo apt install docker.io mtools dosfstools xz-utils zip unzip curl git patch
WinSlimUsbCreator/ventoy-winslim/build.sh
```

El script descarga GRUB 2.04, el código de Ventoy v1.1.19 y sus paquetes
oficiales, y comprueba el SHA-256 o el commit de cada uno. Compila en CentOS 7,
el mismo entorno que el CI de Ventoy, y deja en `vendor/` los paquetes y sus
SHA-256. Después hay que actualizar `VENTOY_SHA256` en
`src/platform/windows.rs` y la tabla de `AI_MAP.md`.

## Probar en QEMU

```sh
sudo apt install qemu-system-x86 ovmf xorriso exfatprogs python3
sudo WinSlimUsbCreator/ventoy-winslim/test-qemu.sh prepare --theme
sudo WinSlimUsbCreator/ventoy-winslim/test-qemu.sh run          # --tablet, --sb
WinSlimUsbCreator/ventoy-winslim/tools/qmp.py /var/tmp/winslim-ventoy-test/qmp.sock \
    sleep 20 shot menu.png rel 150 -60 sleep 1 shot hover.png click left
sudo WinSlimUsbCreator/ventoy-winslim/test-qemu.sh stop
```

## Actualizar a otra versión de Ventoy

1. Cambia en `build.sh` la versión, el commit y los SHA-256 de los paquetes.
2. Revisa que los dos parches se apliquen sin errores. `grub-cfg.patch` se
   ancla en `vt_update_sb_policy` y en `# terminal_input --append mouse`.
3. Compila, prueba en QEMU y actualiza la aplicación y `AI_MAP.md`.
