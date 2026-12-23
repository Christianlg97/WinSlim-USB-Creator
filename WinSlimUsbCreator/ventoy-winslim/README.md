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
- `/grub/grub.cfg` con `patches/grub-cfg.patch`, que añade también la marca
  `#WinSlim-Revision: N`. La aplicación la lee (junto a `VENTOY_VERSION`) para
  saber si un USB tiene este Ventoy al día y ofrecer actualizarlo. El parche
  traduce además la entrada que aparece cuando el USB no tiene ISO: Ventoy la
  deja en inglés para todos los idiomas, y con el menú en `es_ES` se muestra
  en español.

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
- Botones del tema (componentes `image` con `id` y `hover_file`): los de
  energía (`vtoy_power_fwsetup`, `vtoy_power_reboot`, `vtoy_power_halt`)
  ejecutan `fwsetup`, `reboot` o `halt`, y los de atajos (`vtoy_hotkey_f1`…
  `f6`, `vtoy_hotkey_l`) equivalen a pulsar la tecla. Se iluminan al pasar el
  ratón y actúan al soltar el clic sobre el mismo botón. Los atajos se ocultan
  donde Ventoy no los admite (submenús, herramientas de F5, etc.).

Fuera del menú (preguntas de Ventoy), el clic izquierdo es Enter y el derecho
es Esc. Admite ratones y touchpads (`EFI_SIMPLE_POINTER_PROTOCOL`) y pantallas
táctiles, tabletas y máquinas virtuales (`EFI_ABSOLUTE_POINTER_PROTOCOL`).

Ajustes desde la consola de GRUB o un `grub.cfg` propio:

- `set pointer_speed=150`: velocidad en %, de 10 a 1000.
- `pointer_info`: lista los dispositivos y muestra su estado en vivo.

Un tema puede incluir sus propios cursores en `pointer/` junto a su
`theme.txt`, con los mismos nombres. El punto activo es el centro de la imagen.

## Interfaz del menú (tema)

El tema que instala la aplicación (`assets/ventoy-theme/`) se genera con
`theme/build-theme.py` (Python 3 con PIL y `grub-mkfont`; en WSL:
`sudo apt install python3-pil grub-common fonts-noto-core`):

```sh
cd WinSlimUsbCreator && python3 ventoy-winslim/theme/build-theme.py
```

Crea las fuentes PF2, tres juegos de imágenes y `theme-*.txt` (`l` para
1920×1080, `m` para 1600×900 y `s` para 1366×768, 1280×720 y 1024×768, que
Ventoy elige con `resolution_fit`) y `theme.json`, el bloque `theme` que la
aplicación escribe en `ventoy.json`. El fondo usa `theme/source/waves.png`.
No edites `assets/ventoy-theme/` a mano. Tres detalles de GRUB que el
generador ya tiene en cuenta: el primer componente declarado se pinta encima
de los siguientes; las posiciones en % solo admiten enteros (`1.5%` invalida
el tema entero); y la barra de desplazamiento no se dibuja si
`scrollbar_width` es menor que los bordes de su guía.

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
`src/platform/windows.rs` y `src/platform/linux.rs`, el SHA-256 de
`scripts/build-linux.sh` y `AI_MAP.md`.

## Probar en QEMU

```sh
sudo apt install qemu-system-x86 ovmf xorriso exfatprogs python3
sudo WinSlimUsbCreator/ventoy-winslim/test-qemu.sh prepare --theme   # --empty: sin ISO
sudo WinSlimUsbCreator/ventoy-winslim/test-qemu.sh run          # --tablet, --sb
WinSlimUsbCreator/ventoy-winslim/tools/qmp.py /var/tmp/winslim-ventoy-test/qmp.sock \
    sleep 20 shot menu.png rel 150 -60 sleep 1 shot hover.png click left
sudo WinSlimUsbCreator/ventoy-winslim/test-qemu.sh stop
```

`qmp.py` también pulsa teclas (`key f5`, `key esc`) y escribe texto con
`type TEXTO` (teclado US). OVMF no trae controlador de ratón USB, así que el
menú solo ve el puntero en QEMU si se carga uno: compila `UsbMouseDxe.efi`
del `MdeModulePkg` de EDK2, cópialo a la partición de datos del USB virtual y,
en el menú, pulsa `c` y ejecuta `fwload (hd0,1)/UsbMouseDxe.efi`.

Para probar la actualización desde otro Ventoy, prepara el USB con ese
paquete (`BUNDLE=/ruta/ventoy-1.1.17-linux.tar.gz ... prepare --theme`) y
después ejecuta `./Ventoy2Disk.sh -u /dev/loopN` del paquete WinSlim sobre la
imagen montada con `losetup -P`.

En QEMU, 1366×768 se ve torcido (QEMU redondea el ancho a 1360) también con
el Ventoy oficial: es cosa del emulador.

## Actualizar a otra versión de Ventoy

1. Cambia en `build.sh` la versión, el commit y los SHA-256 de los paquetes.
2. Revisa que los dos parches se apliquen sin errores. `grub-cfg.patch` se
   ancla en `vt_update_sb_policy` y en `# terminal_input --append mouse`.
3. Compila y prueba en QEMU.
4. En la aplicación: `BUNDLED_VENTOY_VERSION` (`src/main.rs`), los nombres de
   `vendor/` en `windows.rs`, `linux.rs` y los scripts de `scripts/`, los
   SHA-256 y `AI_MAP.md`.

Si cambian los archivos de arranque sin cambiar la versión de Ventoy (por
ejemplo, una corrección del parche), incrementa a la vez `#WinSlim-Revision`
en `patches/grub-cfg.patch` y `WINSLIM_VENTOY_REVISION` en `src/main.rs`: así
la aplicación ofrece actualizar los USB que ya tenían esa versión.
