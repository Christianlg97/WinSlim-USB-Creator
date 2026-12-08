# AI_MAP — Mapa Técnico del Proyecto para Asistentes IA

> **Regla obligatoria:** cualquier asistente que cambie código, scripts, recursos, dependencias, flujos o comportamiento del proyecto debe actualizar este archivo en el mismo cambio. Mantén el documento conciso, factual y sincronizado; no copies aquí implementaciones completas.

---

## 1. Propósito general y arquitectura

El repositorio combina dos piezas del ecosistema **WinSlim11**:
1. **WinSlim USB Creator** (`WinSlimUsbCreator/`): aplicación de escritorio nativa en **Rust + Slint** (sin WebView) para **Windows 10/11 x64** y **Linux x86_64** que localiza/descarga la última ISO de WinSlim desde SourceForge (o abre un mirror alternativo desde GitHub Releases / carga una ISO local), detecta unidades USB, instala o reutiliza **Ventoy 1.1.17** con tema GRUB personalizado y copia/verifica la ISO sin caché del sistema.
2. **Pipeline de subida de ISOs** (`SourceForge_Upload_ISO.cmd`): script independiente en Batch/PowerShell que aprovisiona `Cygwin64` (`rsync` + `openssh` en `C:\WSCore\Components\Cygwin64`) y sube ISOs locales a SourceForge FRS (`frs.sourceforge.net:/home/frs/project/winslim11-isos/`) usando `--partial-dir=.rsync-partial` para no publicar nunca una ISO incompleta en la raíz.

---

## 2. Estructura de archivos y responsabilidades

```text
WinSlim-USB-Creator/
├── AI_MAP.md                              # Este mapa técnico (mantener siempre sincronizado)
├── README.md                              # Documentación del ecosistema y de SourceForge_Upload_ISO.cmd
├── BugTrack.txt                           # Histórico/especificación de mejoras de UI y logs (no ejecutable)
├── Compilar.cmd                           # Único lanzador CMD en Windows; invoca scripts/build-windows.ps1 (acepta --no-pause)
├── SourceForge_Upload_ISO.cmd             # Subida desatendida de *.iso en la raíz hacia SourceForge vía rsync/SSH
├── .gitignore / .gitattributes            # Ignora *.iso, target/, release/, *.part; reserva Git LFS para binarios >100 MiB
└── WinSlimUsbCreator/                     # Crate Rust principal (winslim-usb-creator v0.1.0)
    ├── Cargo.toml                         # Dependencias, features Slint (backend-winit + renderer-software) y perfil release
    ├── build.rs                           # Compila ui/main.slint (estilo fluent-dark) e incrusta assets/icon.ico en Windows
    ├── README.md                          # Documentación funcional y técnica de la aplicación de escritorio
    ├── src/
    │   ├── main.rs                        # Núcleo compartido: estado, callbacks Slint, red, descarga, copia, tema Ventoy, logs y tests
    │   ├── segmented.rs                   # Descarga segmentada multifuente (SourceForge + alternativa), reanudable y verificada por MD5
    │   └── platform/
    │       ├── windows.rs                 # Implementación Windows: PowerShell/Win32, extracción/elevación Ventoy, GDI backdrop
    │       └── linux.rs                   # Implementación Linux: lsblk, udisksctl, pkexec, Ventoy2Disk.sh, libc/statvfs
    ├── ui/
    │   └── main.slint                     # Interfaz gráfica completa, componentes reutilizables, estados visuales y modales
    ├── assets/
    │   ├── icon.png / icon.ico            # Icono principal 256×256 de ventana/ejecutable
    │   ├── icon-header-40.png             # Icono pre-escalado 40×40 para la cabecera (evita downsampling en software renderer)
    │   ├── fonts/UbuntuSans-*.ttf         # Tipografía Ubuntu Sans v1.006 (Regular, Medium, SemiBold, Bold)
    │   └── ventoy-theme/                  # Tema GRUB WinSlim (background.png, icon.png 50×50, select_c.png, theme.txt)
    ├── vendor/
    │   ├── ventoy-1.1.17-windows.zip      # Paquete oficial Ventoy Windows embebido con include_bytes!
    │   └── ventoy-1.1.17-linux.tar.gz     # Paquete oficial Ventoy Linux embebido con include_bytes!
    ├── ventoy-winslim/                    # Genera vendor/ventoy-<ver>-winslim-*: Ventoy oficial + GRUB con puntero de ratón (ver su README.md)
    │   ├── build.sh                       # Linux/WSL: descarga y verifica fuentes, compila en contenedor, parchea VTOYEFI con mtools y reempaqueta
    │   ├── Dockerfile / container-build.sh # CentOS 7 (gcc 4.8.5, como el CI de Ventoy); grub-mkimage con los módulos de install.sh + embed.cfg
    │   ├── embed.cfg                      # set vtoy_pointer_grub=1 (evita repetir el salto al GRUB con puntero)
    │   ├── patches/grub-pointer.patch     # Sobre grub-2.04 + MOD_SRC de Ventoy: driver EFI de punteros, puntero en gfxmenu, Blt parcial en GOP
    │   ├── patches/grub-cfg.patch         # grub.cfg de VTOYEFI: chainloader a /grub/pointer/grub{x64,ia32}.efi tras vt_update_sb_policy
    │   ├── cursors/*.cur → pointer/*.png  # Cursores de WSCore convertidos con tools/cur2png.py (arrow/hand, 32/48/64, punto activo centrado)
    │   ├── test-qemu.sh                   # USB virtual + QEMU/OVMF (usb-mouse, usb-tablet, Secure Boot) para probar el menú
    │   └── tools/qmp.py                   # Mueve/pulsa el ratón virtual y captura pantalla por QMP
    ├── packaging/linux/
    │   └── winslim-usb-creator.desktop    # Metadatos Desktop Entry para empaquetado AppImage
    └── scripts/
        ├── build-windows.ps1              # Verifica/instala VS Build Tools + Windows SDK + Rust y genera release/WinSlim-USB-Creator.exe
        ├── build-linux.sh                 # Verifica SHA-256 de Ventoy, compila binario Linux y empaqueta AppImage con linuxdeploy
        ├── build-linux.ps1                # Puente opcional desde Windows hacia WSL para invocar scripts/build-linux.sh
        └── create-icon.ps1                # Regenera icon.png, icon-header-40.png e icon.ico mediante System.Drawing
```

---

## 3. Mapa de `WinSlimUsbCreator/src/main.rs`

| Bloque / Símbolos | Descripción y responsabilidad |
| :--- | :--- |
| `FirmwareFeatureState`, `FirmwareSecurityStatus` | Estado de `tpm` y `secure_boot` (`Enabled` -> `1`, `Disabled` -> `0`, `Unknown` -> `-1`). |
| Constantes de descarga y red | `DOWNLOAD_IDLE` (`0`), `DOWNLOAD_RUNNING` (`1`), `DOWNLOAD_CANCELLED` (`2`), `DOWNLOAD_COMMITTING` (`3`); `PARALLEL_MIN_BYTES` (`64 MiB`, umbral de la descarga segmentada), `MAX_MIRROR_PROBES` (`8`), `AVAILABILITY_CONNECT_TIMEOUT` (`4 s`), `AVAILABILITY_READ_TIMEOUT` (`5 s`), `RSS`, `ALTERNATIVE_RELEASE_API`. |
| Mensajes de estado de la ISO | `ISO_ALREADY_DOWNLOADED_MESSAGE`, `ISO_ALREADY_VERIFIED_MESSAGE`, `DOWNLOAD_COMPLETED_MESSAGE`, `ISO_VERIFIED_MESSAGE`, `VERIFICATION_CANCELLED_MESSAGE`. Formato común «<qué ha pasado>. <qué hacer ahora>»: cuando la ISO queda lista se completa con `next_step(state)` («Selecciona una unidad USB para continuar.» o, con un USB ya elegido, «Continúa en el paso 03.»). Verbo único «Verificar» para el MD5 de la ISO; «Copiando la ISO al USB» y «Verificando la copia en el USB» para la preparación. |
| `Iso`, `Disk`, `Volume`, `State` | Modelos principales. `State` (`Arc<Mutex<State>>`) guarda `iso`, `local_iso`, `remote_iso` (última ISO localizada en SourceForge; «Descartar ISO local» vuelve a ella), `disks`, `selected`, `confirming` (disco exacto mostrado en el modal de confirmación) y `busy`. |
| `lock_state`, `PanicGuard`, `ui`, `show_status`, `status`, `finish`, `finish_download`, `begin` | `show_status(window, texto)` es la única forma de cambiar `status-text`: además invierte `redraw-flip` para repintar la ventana entera (ver §6, regla 8). Concurrencia segura: `lock_state` se recupera de `PoisonError`; `PanicGuard` desbloquea `State.busy`, el `AtomicU8` de la operación (descarga o verificación) y las propiedades Slint (`download-active`, `verifying`, etc.) si un worker entra en pánico; `ui()` despacha al bucle de eventos con `slint::invoke_from_event_loop`. |
| `log_event`, `clear_log`, `export_log`, `read_log`, `http_error`, `file_error` | Registro persistente con rotación a `operations.log.1` al superar `LOG_MAX_BYTES` (`5 MiB`) protegido por `LOG_LOCK`. `read_log()` lee solo los últimos `500 KB` para no bloquear la UI. `http_error` y `file_error` traducen fallos técnicos a mensajes claros en UI y guardan la causa completa en el log. |
| `fetch_latest`, `parse_latest` | Consulta el RSS de SourceForge, filtra exclusivamente `WinSlim*.iso` en la raíz del proyecto (sin `/` ni `\`, `size >= 100 MB`), extrae `<media:hash algo="md5">` válido de 32 hex y selecciona el elemento con `pubDate` más reciente. |
| `alternative_link_from_notes`, `fetch_alternative_link`, `fetch_available_alternative_link`, `alternative_availability`, `report_main_server_failure` | Respaldo cuando SourceForge falla: consulta la release `Latest_Mirror_URL` en GitHub, exige un único enlace `https://` en `body`, verifica que responda por HTTP y que no redirija a login de Google (`accounts.google.com`). |
| `parse_mirror_choices`, `available_mirrors`, `resolve_download` | Lista de espejos (`/settings/mirror_choices`) que usa `segmented::discover_sources`, y resolución del enlace `/download` (redirección directa o `http-equiv="refresh"`) para la descarga de una conexión. |
| `downloaded_copy`, `downloaded_copy_in`, `show_remote_iso`, `show_found_iso`, `show_downloaded_iso`, `forget_downloaded_iso` | `downloaded_copy` devuelve `Downloads/WinSlim/<iso.name>` si existe con el tamaño del RSS (sin leer el MD5). `show_remote_iso` muestra la ISO de SourceForge en `iso-stage` `3` (ya descargada, `iso-verified` según `iso_recently_verified`) o `1` (pendiente), guarda `remote_iso` y conserva el USB elegido solo si la ISO y la copia no cambian; la usan la búsqueda (`show_found_iso`, disponibilidad pendiente) y «Descartar ISO local». `show_downloaded_iso` deja la ISO en `3` tras descargarla o al detectarla. `forget_downloaded_iso` vuelve a `1` cuando la copia descargada se eliminó por dañada o ya no existe. |
| `check_download_available`, `confirm_download_available`, `check_servers`, `start_server_check`, `show_found_iso` | Disponibilidad del servidor principal: petición `Range: bytes=0-0` leyendo 1 byte real; acepta HTTP `200` o `206` aunque el espejo omita `Content-Length`/`Content-Range` y rechaza `text/html` o tamaños explícitos distintos a `iso.size`. `confirm_download_available` la repite hasta `AVAILABILITY_ATTEMPTS` (`3`, pausa `2 s`) porque SourceForge lista en el RSS una ISO recién subida antes de servirla (404 transitorio). `check_servers` comprueba siempre y en paralelo el servidor principal y la descarga alternativa (`alternative_availability`), y registra el resultado. `start_server_check` (arranque y temporizador) publica ambos estados a la vez. «Buscar / Volver a buscar la última ISO» (`on_lookup_iso`) muestra primero la ISO del RSS con la disponibilidad pendiente (`show_found_iso`, ambos a `0`) y después el resultado; `report_main_server_failure` (fallo del RSS) también pone ambos a `0` mientras comprueba la alternativa. Barra de estado: «Buscando última versión disponible…» hasta el final y después «ISO más reciente encontrada», `ISO_ALREADY_DOWNLOADED_MESSAGE` + `next_step` si ya estaba descargada (sin depender de los servidores) o el aviso que corresponda. |
| `DownloadOutcome`, `download_or_reuse`, `show_download_outcome` | Ambos botones de descarga (`on_download_iso`, `on_download_latest_iso`) pasan por `download_or_reuse`: si `downloaded_copy` encuentra la ISO, no se descarga ni se relee (`AlreadyPresent`) y se avisa de que ya está descargada; si no, llama a `starting` (muestra «Cancelar descarga» solo entonces) y a `download_iso`. `show_download_outcome` deja la ISO en el paso 02 y devuelve el mensaje (`ISO_ALREADY_DOWNLOADED_MESSAGE`, `ISO_ALREADY_VERIFIED_MESSAGE` o `DOWNLOAD_COMPLETED_MESSAGE` + `next_step`). |
| `download_iso`, `download_iso_to`, `download_iso_to_inner`, `retry_iso_download`, `DownloadedIso`, `is_cancellation` | Descargador en `Downloads/WinSlim`. Devuelve `DownloadedIso { path, reused }` (`reused`: la ISO apareció en la carpeta entre la comprobación de `download_or_reuse` y la descarga, y solo se verificó: «Verificando la ISO ya descargada»). Al cancelar devuelve `DOWNLOAD_DISCARDED_MESSAGE` solo si borró un `.part` y `DOWNLOAD_CANCELLED_MESSAGE` si no (`is_cancellation` reconoce ambos). Si hay MD5 y la ISO mide `>= 64 MiB` usa `segmented.rs` (ver §3.1); si no hay fuentes con rangos, convierte el `.part` a formato continuo (`convert_to_contiguous`) y usa 1 conexión con hasta 12 reintentos (backoff exponencial), reanudando el `.part` con su MD5 acumulado. Verifica tamaño y MD5 antes de renombrar `.part` a `.iso`; al cancelar borra `.part`, `.part.ranges` y la carpeta antigua `.part-segments/`. |
| `verify_file` | Verifica tamaño y MD5 de una ISO existente en disco reportando progreso a la UI y permitiendo cancelación. |
| `VERIFIED_ISO`, `remember_verified_iso`, `iso_recently_verified`, `verify_iso_for_usb` | Caché en memoria de la última ISO con MD5 verificado (ruta, tamaño, fecha de modificación, MD5); también decide `iso-verified` en la UI. `download_iso_to` la rellena al terminar; `prepare` llama a `verify_iso_for_usb()` («Verificando la integridad de la ISO») y omite la relectura completa si el archivo no cambió. Si una ISO de SourceForge no coincide, `discard_corrupt_download` la elimina y la preparación termina sin tocar el USB; `on_confirm_prepare` actualiza después `iso-verified` o vuelve al paso 01 (`forget_downloaded_iso`). En una ISO local (sin MD5) solo puede fallar el tamaño. |
| `verify_downloaded_iso`, `discard_corrupt_download`, `discard_corrupt_download_in` | Botón «Verificar integridad de la ISO» (`on_verify_iso`, cancelable con `verify_state` y `on_cancel_verification`): relee la ISO descargada; si coincide la recuerda y muestra `ISO_VERIFIED_MESSAGE` + `next_step`; si no, la elimina (solo dentro de `Downloads/WinSlim`) y el paso 01 vuelve a ofrecer la descarga; si ya no existe, también. Sin MD5 en el RSS solo comprueba el tamaño y lo indica. |
| `UsbAction`, `usb_action` | Determina si la preparación debe `CopyExisting`, `InstallFresh` o `Reinstall`, abortando si la presencia de Ventoy cambió entre la selección y la ejecución. |
| `winslim_ventoy_config`, `install_winslim_ventoy_theme` | Escribe el tema en `/ventoy/winslim-theme/` y actualiza atómicamente `/ventoy/ventoy.json` (idioma inicial `es_ES`, modo `GUI`, texto de versión de Ventoy oculto en `#000000` sobre fondo negro). Conserva configuraciones previas y no sobrescribe temas personalizados ajenos. |
| `unused_iso_path`, `usb_copy_temp_path`, `remove_stale_usb_copies`, `copy_with_progress`, `copy_and_verify`, `read_back_md5` | Limpia `.winslim-copy-*.part` huérfanos, copia la ISO al USB con doble búfer de `8 MiB` en paralelo (lectura + MD5 de origen simultáneos a la escritura), exige que el MD5 de origen coincida con `iso.md5` (`expected_md5`), sincroniza (`sync_all`) y verifica releyendo del USB sin caché del SO (`open_uncached`). |
| `main` | Inicializa `MainWindow`, aplica workaround de repintado en Windows (`redraw-flip`), lanza detección inicial de USB, estado de TPM/Secure Boot y disponibilidad del servidor, activa timers (`log_timer` cada 700 ms; `server_timer` cada `SERVER_RECHECK_INTERVAL` = 120 s, que solo comprueba cada 600 s si el servidor estaba disponible) y conecta todos los callbacks de Slint. «Descartar ISO local» (`on_discard_local_iso`) restaura `remote_iso` con `show_remote_iso` (paso 01 en `1` o `3`) o, si nunca se localizó una ISO en línea, vuelve a `iso-stage` `0` y lanza la búsqueda; no borra el archivo. «Abrir carpeta de descargas» (`on_open_downloads_folder`) crea `downloads_dir()` si falta y la abre con `open_folder` desde un hilo. |
| `mod tests` | Pruebas unitarias de parseo RSS, enlaces alternativos, espejos, disponibilidad HTTP `200`/`206` y reintento tras 404, descarga por rangos, reanudación, cancelación, fallo MD5, detección de la ISO ya descargada, verificación a petición (correcta, cancelada, dañada, ausente), borrado de ISO dañada solo en la carpeta de descargas, copia verificada sin caché, configuración de Ventoy e invariantes de discos USB. Las pruebas que escriben en `VERIFIED_ISO` (global) se serializan con `verified_iso_tests()`. |

## 3.1. Mapa de `WinSlimUsbCreator/src/segmented.rs`

Contexto medido: los espejos que sirven la ISO varían (2026-11-11: solo `master.dl.sourceforge.net`, URL firmada que caduca en ~24 h, a ~150-300 KB/s por conexión; 2026-11-12: 7-8 espejos, ~1 MB/s por conexión); la descarga alternativa (Google Drive) da ~25 MB/s por conexión pero tiene una cuota diaria de descargas («Quota exceeded»).

| Bloque / Símbolos | Descripción y responsabilidad |
| :--- | :--- |
| Constantes | `ALTERNATIVE_CONNECTIONS` (`12`, satura ~50 MB/s), `SOURCEFORGE_CONNECTIONS` (`16` si es la única fuente; no subir: más conexiones solo cargarían un servidor compartido), `SOURCEFORGE_CONNECTIONS_WITH_ALTERNATIVE` (`4`), `SOURCE_GRACE` (`45 s`; ×4 si es la última fuente). |
| `SegmentConfig` | Tramos: `min_split` 1 MiB, `initial_chunk` 4 MiB, `max_chunk` 256 MiB, `target_chunk_seconds` 20 s, `steal_after` 3 s, `max_source_failures` 8. |
| `Source`, `discover_sources`, `sourceforge_endpoints`, `alternative_endpoint`, `probe_range_source`, `direct_download_url` | Descubre en paralelo los espejos de SourceForge (sin repetir servidor) y la alternativa de GitHub (`Latest_Mirror_URL`; enlaces de Drive → `drive.usercontent.google.com/download?...&confirm=t`). Cada fuente se valida con `Range: bytes=0-0`: `206`, `Content-Range` con el tamaño del RSS, sin HTML y `Content-Disposition` con el mismo nombre. Las URL de SourceForge se renuevan (`refresh`) ante 401/403/404/410. |
| `Ranges`, `SavedProgress`, `state_path`, `prepare_part`, `save_progress`, `convert_to_contiguous` | Intervalos completados; progreso persistente en `<iso>.part.ranges` cada 2 s. `prepare_part` adopta un `.part` antiguo (prefijo continuo) y reserva el tamaño completo; `convert_to_contiguous` deja el `.part` en el formato de la descarga de una conexión. |
| `Engine`, `Job`, `next_job`, `finish_job` | Planificador: entrega primero los tramos pendientes de menor posición (el MD5 avanza a la vez); sin pendientes divide por la mitad el tramo con más trabajo (`>= 2 × min_split`) o rescata entero un tramo lento/atascado (antigüedad `>= steal_after`, velocidad efectiva ×4 menor). **Un rescate nunca se vuelve a rescatar** (evita el bloqueo en el que las conexiones ociosas se robaban el último tramo sin descargarlo). |
| `run_worker`, `fetch_range`, `write_all_at` | Una conexión por hilo con `ureq::Agent` propio (keep-alive), escritura posicional en el `.part`, tramo adaptado a su velocidad, reintentos con backoff y descarte de la fuente tras fallos continuados; si se descarta una fuente, las demás abren más conexiones hasta su máximo. |
| `run_hasher`, `download_segmented` | MD5 en orden sobre el prefijo completado; monitor con velocidad en ventana de 5 s, progreso en la UI («· N conexiones»), cancelación y comprobación final del MD5. Si no coincide se borra todo y la alternativa queda desactivada en la sesión (`ALTERNATIVE_DISTRUSTED`). El botón «Descarga alternativa» de la UI no usa este módulo: abre el enlace de Drive en el navegador. |

---

## 4. Contrato entre `main.rs` y `src/platform/{windows,linux}.rs`

Ambos módulos exponen exactamente la misma interfaz `pub(super)` hacia `main.rs`:

| Función `pub(super)` | Implementación Windows (`platform/windows.rs`) | Implementación Linux (`platform/linux.rs`) |
| :--- | :--- | :--- |
| `os_version()` | `RtlGetVersion` (`ntdll`). | `uname -r`. |
| `firmware_security_status()` | Nativo sin elevación: `Tbsi_GetDeviceInfo` (TBS; `TBS_E_TPM_NOT_FOUND` = deshabilitado) y registro `UEFISecureBootEnabled` (`RegGetValueW`; sin clave y `GetFirmwareType == Bios` = deshabilitado). | `/sys/class/tpm/tpm*/device/{enabled,active,temp_deactivated}` y `/sys/firmware/efi/efivars/SecureBoot-*`. |
| `disks()` | Nativo sin elevación (no usar `Get-Disk`/`Get-Partition`: devuelven vacío sin admin en algunos equipos). Abre `\\.\PhysicalDrive0..255` con acceso 0: `IOCTL_STORAGE_QUERY_PROPERTY` (`BusTypeUsb`, modelo, serie), `IOCTL_DISK_GET_DRIVE_GEOMETRY_EX` (tamaño; sin medio = se omite), `IOCTL_DISK_GET_DRIVE_LAYOUT_EX` (particiones), `IOCTL_DISK_IS_WRITABLE` + `IOCTL_DISK_GET_DISK_ATTRIBUTES` (solo lectura). Volúmenes con `FindFirstVolumeW` + `IOCTL_STORAGE_GET_DEVICE_NUMBER` + `GetVolumeInformationW`/`GetVolumePathNamesForVolumeNameW`. Excluye discos de Windows y de la partición de sistema (`protected_disks`: `IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS` sobre `%SystemRoot%` y `HKLM\SYSTEM\Setup\SystemPartition`). | `lsblk --json --bytes` (`type == "disk"`, `tran == "usb"`, excluye discos con `/`, `/boot` o `/boot/efi`). |
| `same_disk(a, b)` | Compara `number`, `size`, `bus_type == "USB"`, `!is_boot`, `!is_system`, `!is_read_only` y `serial_number`. | Compara `device_path`, `size`, `serial_number`, `bus_type == "USB"`, `!is_boot`, `!is_system` y `!is_read_only`. |
| `ventoy_data_location(disk)` | Busca partición `VTOYEFI` (`FAT`/`FAT32`, 8–256 MiB) + partición 1 con letra (`exFAT`/`NTFS`/`FAT32`). Error si parece Ventoy incompleto. | Busca partición `VTOYEFI` (`vfat`, 8–256 MiB) + partición 1 (`exfat`/`ntfs`/`vfat`). Error si parece Ventoy incompleto. |
| `iso_on_selected_disk(path, disk)` | Resuelve el disco físico del volumen de `path` (`GetVolumePathNameW` + extensiones de volumen, válido para carpetas de montaje); respaldo por letra de unidad (admite prefijo `\\?\`). | Compara `MetadataExt::dev()` del archivo con los puntos de montaje del disco. |
| `prepare(...)` | Verifica ISO y disco; si instala/reinstala: valida SHA-256 del ZIP de Ventoy, verifica/extrae en `%LOCALAPPDATA%\WinSlimUsbCreator\ventoy-1.1.17`, ejecuta `Ventoy2Disk_X64.exe VTOYCLI` con `ShellExecuteExW("runas")` (`run_elevated`, espera y lee el código de salida; UAC cancelado = `ERROR_CANCELLED`), valida `cli_done.txt == "0"`, etiqueta `WinSlim USB` (`SetVolumeLabelW`); luego copia/verifica ISO e instala tema. | Verifica ISO, disco y herramientas (`udisksctl`, `pkexec`, `tar`, `mkfs.ntfs`); resuelve `/dev/disk/by-id/usb-*`, extrae tar.gz validado por SHA-256 en caché temporal, parchea `Ventoy2Disk.sh` (`"$@"`), instala con `pkexec`, formatea NTFS si se eligió, monta con `udisksctl`, copia/verifica ISO e instala tema. |
| `publish_iso(from, to)` | `MoveFileW` (falla si el destino ya existe; nunca sobrescribe). | `libc::renameat2(..., RENAME_NOREPLACE)`. |
| `publish_config(from, to)` | `MoveFileExW` con `MOVEFILE_REPLACE_EXISTING \| MOVEFILE_WRITE_THROUGH`. | `fs::rename(from, to)`. |
| `open_uncached(path)` | `OpenOptions` con `FILE_FLAG_NO_BUFFERING`. | `File::open` + `libc::posix_fadvise(..., POSIX_FADV_DONTNEED)`. |
| `fs_free_bytes(root)` | `GetDiskFreeSpaceExW`. | `libc::statvfs` (`f_bavail * f_frsize`). |
| `blurred_backdrop(window)` | Captura cliente Win32 (`BitBlt`/`GetDIBits`), reduce a 1/4 y aplica `imageops::blur`. | Devuelve `None` (Wayland no permite captura sin portal). |
| `size_initial_window(window)` | Ajusta a `SPI_GETWORKAREA` y `GetDpiForSystem()` (máx. `1200×1040`, mín. `680×530`). | Ajusta al tamaño del monitor activo vía winit (`1200×1040` máx., `680×530` mín.). |
| `log_path()` | `%LOCALAPPDATA%\WinSlimUsbCreator\operations.log`. | `$XDG_STATE_HOME` (o `~/.local/state`) + `/winslim-usb-creator/operations.log`. |
| `downloads_dir()` | `%USERPROFILE%\Downloads\WinSlim`. | `xdg-user-dir DOWNLOAD` (fallback `~/Downloads`) + `/WinSlim`. |
| `restart_to_usb()` | `shutdown.exe /r /o /t 0` (Inicio avanzado de Windows). | `systemctl reboot --firmware-setup`. |
| `open_folder` / `open_url` | `explorer.exe` / `ShellExecuteW("open", ...)`. | `xdg-open`. |

---

## 5. Mapa de `WinSlimUsbCreator/ui/main.slint`

- **Componentes internos:**
  - `DiskRow` (`struct`): `{ label, detail, number }`.
  - `LiveText`: `Text` cuyo color (`base-color` en lugar de `color`) alterna un 1 % de opacidad con cada cambio de `text`, para esquivar un fallo de Slint 1.18.1 (ver §6, regla 8). Lo usan la barra de estado, el paso 01 (descripción, nombre/tamaño de ISO, disponibilidad, ruta local), los avisos y filas de discos, el paso 03, TPM/Secure Boot, las etiquetas de `ActionButton`/`RoundedSelect` y los textos variables de los modales de éxito y cierre.
  - `ActionButton`: botón con variantes `primary`, `quiet`, `destructive`, `enabled` y popup de ayuda contextual tras 2500 ms de hover (`PopupWindow`).
  - `HeaderButton`: botón cuadrado de 38×38 de la cabecera con ayuda contextual; el icono va como hijo (`@children`). A la izquierda, carpeta con flecha de descarga (`Path` con trazo de 2 px, `open-downloads-folder`); a la derecha, hoja del registro (`show-logs`).
  - `RoundedSelect` y `FormatSelect`: selector desplegable personalizado para esquema de partición (`MBR` / `GPT`) y sistema de archivos (`exFAT` / `NTFS`).
  - `StepBadge`: indicador numérico o `✓` para los pasos `01`, `02` y `03`.
- **Propiedades clave de `MainWindow`:**
  - Origen ISO (Paso 01): `iso-name`, `iso-size`, `local-file`, `iso-stage` (`0` sin ISO, `1` remota localizada, `2` local cargada, `3` descargada), `iso-verified` (la ISO descargada superó el MD5 y no ha cambiado), `verifying` y `verification-cancelling` («Verificar integridad de la ISO» en curso), `server-availability` (`-1` no disponible, `0` comprobando, `1` disponible), `alternative-availability` (`-1` no disponible, `0` comprobando, `1` disponible), `operation-active`, `alternative-only` y `alternative-mode` (privadas; `alternative-mode` solo en `iso-stage == 0`: con la ISO descargada no se ofrece otra descarga). La fila de disponibilidad (privadas `local-iso-shown`, `downloaded-shown`, `servers-pending`, `sources-shown`, `main-tone`) muestra «ISO local cargada», en `3` «ISO descargada: integridad verificada / sin verificar / verificando su integridad…» (verde/gris), «Conectando con los servidores de descarga…» mientras alguno vale `0`, o dos indicadores: «Servidor principal: disponible/no disponible» y «Descarga alternativa: disponible/no disponible» (verde/rojo).
  - Botones del paso 01 por `iso-stage`: `0` «Buscar última ISO de WinSlim en línea» (primario) + «Cargar ISO local»; `1` los cuatro de la ISO localizada; `2` «Descartar ISO local» (primario, `discard-local-iso`), «Descargar última ISO» (o «Descarga alternativa de la ISO») y «Cambiar ISO local»; `3` «Verificar integridad de la ISO» (`verify-iso`), «Volver a buscar la última ISO» y «Cargar ISO local», sin botón primario porque el siguiente paso es el 02 (dos filas por debajo de 900 px). Con `operation-active` solo se muestra «Cancelar descarga» o «Cancelar verificación» (`cancel-verification`).
  - Unidades USB y formato (Pasos 02 y 03): `disks`, `selected-disk` (`-1` ninguno), `usb-detecting`, `reuse-ventoy`, `gpt` (`false` = MBR por defecto), `ntfs` (`false` = exFAT por defecto).
  - Estado y bloqueo de operaciones: `busy`, `download-active`, `download-cancelling`, `preparing`, `preparation-complete`, `active-step` (`1..4`), `progress` (`0.0..1.0`), `status-text`.
  - Seguridad firmware (barra inferior y modal de éxito): `tpm-status` y `secure-boot-status` (`-2` comprobando, `-1` no se pudo comprobar, `0` deshabilitado, `1` habilitado).
  - Modales:
    - Confirmación de preparación: `confirm-visible`, `confirm-reinstall`, `confirm-disk`.
    - Registro y diagnóstico: `logs-visible`, `log-text`.
    - Éxito y reinicio: `success-visible`, `success-detail`, `success-backdrop`, `restart-instructions`, `restart-message`, `restart-pending`.
    - Confirmación de cierre con operación en curso: `close-confirm-visible`.

---

## 6. Reglas e invariantes críticas (No romper)

1. **Seguridad de discos USB:** nunca formatear, instalar Ventoy ni copiar sin revalidar inmediatamente antes que el disco seleccionado (`confirming` == `selected`) sigue conectado, conserva exactamente la misma identidad (`same_disk`), no es disco de arranque/sistema/solo lectura y su estado de Ventoy coincide con lo confirmado (`usb_action`).
2. **Protección de archivos del usuario:** nunca sobrescribir una ISO existente en el USB (`publish_iso` usa `MoveFileW` / `RENAME_NOREPLACE` y `unused_iso_path` añade sufijos `(2)`, `(3)` al reutilizar Ventoy). Rechazar preparar con borrado si la ISO local reside en el mismo USB seleccionado (`iso_on_selected_disk`). La aplicación solo elimina ISO completas de su propia carpeta `Downloads/WinSlim` y únicamente si no superan el MD5 (`discard_corrupt_download_in` comprueba la carpeta); «Descartar ISO local» nunca borra el archivo.
3. **Atomicidad de temporales:** las descargas usan `<iso>.part` (en la descarga segmentada, con su tabla de tramos `<iso>.part.ranges`); las copias al USB usan `.winslim-copy-<pid>-<nanos>.part`. Nunca publicar un archivo sin haber completado su verificación de tamaño y MD5 (con lectura sin caché en el USB).
4. **Hilos y UI Slint:** toda la lógica de negocio vive en Rust. Nunca bloquear el hilo de la UI con red, disco o procesos externos; desde hilos secundarios actualizar Slint únicamente mediante `ui(weak, ...)` y proteger cada worker con `PanicGuard`.
5. **Disponibilidad e ISOs de SourceForge:** no fijar nombres de ISO ni URLs de espejos en el código. Aceptar solo `WinSlim*.iso` en la raíz del proyecto (ignorando `.rsync-partial/` u otras subcarpetas). En `check_download_available()`, no exigir `Content-Length` ni `Content-Range` obligatorios (algunos espejos válidos usan transferencia chunked o ignoran `Range` devolviendo `200`), pero rechazar siempre `text/html` o tamaños declarados que contradigan el RSS.
6. **Integridad de Ventoy embebido:** los paquetes en `vendor/` se validan por SHA-256 antes de usarse. En Windows, la copia extraída en `%LOCALAPPDATA%` debe verificarse archivo por archivo (`extracted_ventoy_matches`) antes de reutilizarse con elevación UAC. No modificar los archivos de `vendor/` salvo actualización explícita de versión y hash.
6.1. **Ventoy WinSlim (puntero de ratón):** no tocar la cadena firmada oficial (`BOOTX64.EFI` shim → `fbx64.efi` VtoyShim → `grubx64_real.efi`, cuyo hash comprueba VtoyShim). El puntero vive en un GRUB aparte (`/grub/pointer/`) al que el `grub.cfg` oficial salta con `chainloader` después de `vt_update_sb_policy`. El salto se omite con `VTOY_SECURE_BOOT_POLICY=1`, tftp y BIOS Legacy, y si falla sigue el GRUB oficial. Ese GRUB debe compilarse desde el mismo release de Ventoy, con la misma lista de módulos (`all_modules_uefi`) y `--prefix '(,2)/grub'`: carga los módulos externos del VTOYEFI oficial. Los parches viven en `ventoy-winslim/patches/` y los paquetes se regeneran solo con `ventoy-winslim/build.sh`. La VTOYEFI descomprimida debe medir exactamente 32 MiB y comprimirse con `xz --check=crc32` (lo exige Ventoy2Disk.exe).
7. **Paridad multiplataforma:** cualquier cambio en el flujo o en la interfaz `pub(super)` de `platform` debe mantenerse sincronizado entre `src/platform/windows.rs` y `src/platform/linux.rs`.
8. **Texto de estado → `show_status`; demás textos variables → `LiveText`:** la barra de estado se quedó congelada en Windows (el valor cambiaba y la barra de progreso avanzaba, pero el texto en pantalla no; Alt+Tab, que repinta todo, lo corregía) incluso con `LiveText`, sin poder reproducirlo en pruebas; por eso `show_status` fuerza un repintado completo en cada cambio (1-4 ms, máx. ~4/s). `redraw-flip` alterna el fondo de `MainWindow` entre `#101010` y un degradado con ambas paradas en `#101010`: valores distintos (invalidan toda la ventana) que pintan el mismo píxel. No usar dos colores distintos: con `#101011` el fondo parpadeaba en azul oscuro durante la descarga. Además, con el renderizado parcial de Slint 1.18.1, tras más de 1024 cambios de texto en la sesión (`ENTRY_LIMIT` de su `TextLayoutCache`) la caché descarta entradas y el `Text` pierde la dependencia con su contenido: si cambia el texto pero no su color ni su geometría, la zona no se repinta (se veía un mensaje antiguo hasta recuperar el foco). Todo `Text` con contenido variable debe ser `LiveText` con `base-color`. Revisar si una versión posterior de Slint lo corrige antes de quitarlo.

---

## 7. Comandos de validación y compilación

Ejecutar desde `WinSlimUsbCreator/`:

```powershell
cargo fmt --check
cargo check
cargo test
```

- **Pruebas opcionales con red o hardware real** (marcadas con `#[ignore]`):
  - `cargo test sourceforge_rss_is_readable -- --ignored`
  - `cargo test sourceforge_supports_resume -- --ignored`
  - `cargo test usb_enumeration_is_readable -- --ignored --nocapture` (lista discos, particiones y detección de Ventoy; solo lectura)
  - `cargo test firmware_status_is_readable -- --ignored --nocapture` (Windows: estado TPM/Secure Boot)
- **Compilación de paquetes de distribución:**
  - Windows (`.exe` en `WinSlimUsbCreator/release/WinSlim-USB-Creator.exe`): `.\Compilar.cmd --no-pause`
  - Linux (`.AppImage` en `WinSlimUsbCreator/release/WinSlim-USB-Creator-x86_64.AppImage`): `bash WinSlimUsbCreator/scripts/build-linux.sh`
- **Advertencia:** la preparación real de un USB formatea unidades físicas; no ejecutarla en pruebas automatizadas sin autorización explícita del usuario.

---

## 8. Historial de cambios relevantes

- **2026-12-08:** `scripts/build-windows.ps1` busca rustup en `%CARGO_HOME%\bin` cuando `CARGO_HOME` está definido (antes solo en `%USERPROFILE%\.cargo\bin`, así que con Rust instalado en otra ruta decía «Rust no esta instalado» e intentaba reinstalarlo). Además, el instalador se guarda como `rustup-init.exe` en una carpeta temporal propia: rustup-init decide qué hacer por el nombre del ejecutable y, guardado como `winslim-rustup-init.exe`, fallaba con «unknown proxy name».
- **2026-12-08:** nuevo `WinSlimUsbCreator/ventoy-winslim/`: soporte de puntero de ratón en el menú UEFI de Ventoy y paso a Ventoy 1.1.19 (último release, commit `ddea24e`). Cómo se usa: hover selecciona, clic izquierdo al soltar = Enter, clic derecho = Esc, rueda = flechas, y la actividad cancela la cuenta atrás. Cursores flecha/mano de WSCore. Admite Simple Pointer y Absolute Pointer. Ajustes y diagnóstico: `pointer_speed` y `pointer_info`. **Pendiente:** compilar con `build.sh` (requiere WSL2/Linux con docker), probar en QEMU y, con los hashes generados, cambiar `vendor/`, `windows.rs`, `linux.rs` y los scripts de `ventoy-1.1.17` a `ventoy-1.1.19-winslim`. Hasta entonces la aplicación sigue embebiendo 1.1.17. Raíz `.gitattributes`: `ventoy-winslim/**` con `eol=lf`.
- **2026-11-12:** flujo de la ISO ya descargada y mensajes coherentes. Antes, pulsar la descarga con la ISO ya en `Downloads/WinSlim` la releía entera mientras el paso 01 decía «Buscando o descargando la ISO» y el botón «Cancelar descarga… elimina el archivo incompleto», y terminaba con «La ISO ya estaba descargada y se ha verificado». Ahora la búsqueda y ambos botones de descarga detectan la copia (`downloaded_copy`), pasan al paso 02 y avisan «La última ISO ya está descargada en el equipo. Selecciona una unidad USB para continuar.»; la verificación es el botón «Verificar integridad de la ISO» (cancelable; si falla elimina la ISO dañada y vuelve a ofrecer la descarga). Nuevo «Descartar ISO local» (primario, vuelve a la última ISO localizada sin borrar el archivo) y botón de cabecera para abrir la carpeta de descargas. Mensajes unificados con el formato «<qué ha pasado>. <qué hacer ahora>» y el verbo «Verificar»; «Copiando la ISO al USB» / «Verificando la copia en el USB» en la preparación; «pulsa Descargar» sustituido por «vuelve a iniciar la descarga». Diseño revisado renderizando `ui/main.slint` con el renderizador software a 1200, 900, 899 y 680 px.
- **2026-11-12:** la barra de estado volvió a congelarse con `LiveText` (se vio «5 unidad(es) USB detectada(s)» durante una verificación). No se reprodujo en pruebas de píxeles con la interfaz real, ni en ventana Windows real con/sin foco, hover y clics rápidos; se añadió `show_status` (repintado completo en cada cambio de estado, el mecanismo de Alt+Tab). Mensajes corregidos para que solo describan lo ocurrido: el paso 01 muestra «Conectando con los servidores de descarga…» y después el estado del servidor principal y de la descarga alternativa (ahora se comprueban siempre y en paralelo); la barra de estado dice «Buscando última versión disponible…»; «La ISO ya estaba descargada y se ha verificado» y la cancelación solo menciona el borrado si hubo `.part`.
- **2026-11-12:** corregida la barra de estado congelada durante la descarga («Buscando servidores de descarga…» hasta pulsar Alt+Tab). Causa: fallo de dependencias de la caché de texto de Slint 1.18.1 con renderizado parcial (§6, regla 8), reproducido con el mismo renderizador (8/8 actualizaciones sin repintar tras >1024 cambios de texto; 0/8 con la corrección). Nuevo componente `LiveText` aplicado a los 19 textos variables de `ui/main.slint`.
- **2026-11-12:** «Volver a buscar la última ISO» repite la comprobación de disponibilidad y actualiza `server-availability`/`alternative-availability` (antes solo leía el RSS y el aviso «ISO no disponible en el servidor principal» del arranque se quedaba fijo junto a la ISO encontrada). La comprobación reintenta 3 veces (una ISO recién subida da 404 en SourceForge unos minutos) y, mientras falla, el temporizador la repite cada 2 min en lugar de cada 10.
- **2026-11-11:** la descarga alternativa vuelve a abrir el enlace de Drive en el navegador y su mensaje indica que después se use «Cargar ISO local»; el diálogo de «Cargar ISO local» se abre en la carpeta Descargas y el texto de estado (`status-text`) admite dos líneas (`wrap: word-wrap`).
- **2026-11-11:** `scripts/build-windows.ps1` compila con `rustup.exe run stable-x86_64-pc-windows-msvc cargo ...` en lugar del proxy `.cargo\bin\cargo.exe`: si los proxies de rustup son enlaces simbólicos, Windows PowerShell no puede ejecutarlos («No hay ninguna aplicación asociada con el archivo»).
- **2026-11-12:** `scripts/build-windows.ps1` fija `RUSTC` al `rustc.exe` real de la toolchain (`rustup which`). Cargo lanzaba `rustc` por nombre y Windows lo resolvía al proxy `.cargo\bin\rustc.exe`; si ese proxy es un enlace simbólico creado sin elevar y el CMD se ejecuta como administrador, Windows bloquea el enlace («punto de montaje no confiable», os error 448).
- **2026-11-11:** nuevo `src/segmented.rs`: descarga segmentada multifuente (SourceForge + alternativa de Drive) con reparto dinámico, escritura posicional, reanudación por tramos y MD5 incremental. Medido en una línea de ~50 MB/s: antes 0,83 MB/s (4 conexiones por lotes a SourceForge); ahora ~50 MB/s con la alternativa disponible y ~5 MB/s solo con SourceForge (16 conexiones). Eliminados `download_range`, `download_iso_parallel`, `probe_mirror` y `choose_download_mirror`.
- **2026-11-11:** corregida la detección de USB en Windows: `Get-Disk`/`Get-Partition` devolvían una lista vacía sin elevación (la app se ejecuta como usuario normal), así que no aparecía ninguna unidad. `disks()`, `firmware_security_status()` e `install_ventoy()` pasan a APIs Win32 nativas y el módulo Windows ya no usa PowerShell (sin consolas visibles; detección en milisegundos). Además: se detectan los USB UAS, se limpian los caracteres de control de los números de serie, `iso_on_selected_disk` resuelve el disco físico real, se reutiliza la verificación MD5 reciente de la ISO al preparar, `copy_and_verify` comprueba el MD5 de origen y la lista de discos ya no muestra huecos de particiones sin formato.
- **2026-10-28:** ampliado y estructurado `AI_MAP.md` con la arquitectura completa del repositorio, desglose de módulos/símbolos de `src/main.rs`, contrato multiplataforma `windows.rs`/`linux.rs`, propiedades/modales de `ui/main.slint` e invariantes de seguridad.
- **2026-10-24:** unificados los lanzadores de compilación en `Compilar.cmd` para Windows; corregida la comprobación de disponibilidad de SourceForge (`check_download_available`) eliminando la petición previa redundante, ajustando timeouts a 4/5 s y aceptando respuestas `200`/`206` sin cabeceras de tamaño estrictas.
