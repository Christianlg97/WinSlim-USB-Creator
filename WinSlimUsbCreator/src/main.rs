#![cfg_attr(
    all(target_os = "windows", not(debug_assertions)),
    windows_subsystem = "windows"
)]

slint::include_modules!();

#[cfg(target_os = "windows")]
#[path = "platform/windows.rs"]
mod platform;
#[cfg(target_os = "linux")]
#[path = "platform/linux.rs"]
mod platform;
use platform::*;
mod segmented;

use serde::Deserialize;
use sha2::{Digest, Sha256};
use slint::winit_030::winit::event::WindowEvent;
use slint::winit_030::{EventResult, WinitWindowAccessor};
use slint::{ModelRc, SharedString, Timer, TimerMode, VecModel};
use std::{
    cell::Cell,
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    process::Command,
    rc::Rc,
    sync::{
        atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering},
        mpsc, Arc, Mutex, MutexGuard, PoisonError,
    },
    thread,
    time::{Duration, Instant, SystemTime},
};

#[derive(Clone, Copy, Debug)]
enum FirmwareFeatureState {
    Enabled,
    Disabled,
    Unknown,
}

impl FirmwareFeatureState {
    fn ui_value(self) -> i32 {
        match self {
            Self::Enabled => 1,
            Self::Disabled => 0,
            Self::Unknown => -1,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct FirmwareSecurityStatus {
    tpm: FirmwareFeatureState,
    secure_boot: FirmwareFeatureState,
}

const DOWNLOAD_IDLE: u8 = 0;
const DOWNLOAD_RUNNING: u8 = 1;
const DOWNLOAD_CANCELLED: u8 = 2;
const DOWNLOAD_COMMITTING: u8 = 3;
const DOWNLOAD_CANCELLED_MESSAGE: &str = "Descarga cancelada";
/// Cancelación que además borró el archivo parcial de la descarga.
const DOWNLOAD_DISCARDED_MESSAGE: &str =
    "Descarga cancelada. Se ha eliminado la parte ya descargada.";

fn is_cancellation(error: &str) -> bool {
    error == DOWNLOAD_CANCELLED_MESSAGE || error == DOWNLOAD_DISCARDED_MESSAGE
}

// Mensajes de estado de la ISO. Cuando la ISO queda lista se completan con el
// siguiente paso (`next_step`), con el formato «<qué ha pasado>. <qué hacer ahora>».
/// La ISO del RSS ya estaba en la carpeta de descargas: no se descarga ni se relee.
const ISO_ALREADY_DOWNLOADED_MESSAGE: &str = "La última ISO ya está descargada en el equipo.";
/// La ISO apareció en la carpeta de descargas al empezar a descargarla y se verificó.
const ISO_ALREADY_VERIFIED_MESSAGE: &str =
    "La ISO ya estaba descargada y se ha verificado su integridad.";
const DOWNLOAD_COMPLETED_MESSAGE: &str = "Descarga completada y verificada.";
/// El MD5 de referencia es el del RSS de SourceForge o, para una ISO que no está en su
/// RSS, el que calcula Internet Archive (los dos coinciden si es la misma ISO).
const MD5_MISMATCH_MESSAGE: &str = "La suma MD5 de la descarga no coincide con la publicada. Se ha descartado la descarga; vuelve a iniciarla para repetirla.";
const ISO_VERIFIED_MESSAGE: &str = "Integridad de la ISO verificada.";
const VERIFICATION_CANCELLED_MESSAGE: &str =
    "Verificación cancelada. La ISO descargada no se ha modificado.";

/// ISO lista en la carpeta de descargas, con tamaño y MD5 comprobados.
#[derive(Debug)]
struct DownloadedIso {
    path: PathBuf,
    /// Ya estaba descargada: solo se verificó, no se descargó nada.
    reused: bool,
    /// Servidor de la descarga directa que aportó datos (`None` si no se descargó
    /// nada o todo vino de la descarga alternativa).
    source: Option<DirectSource>,
}
/// A partir de este tamaño la ISO se descarga por tramos y desde varias fuentes.
const PARALLEL_MIN_BYTES: u64 = 64 * 1024 * 1024;
const MAX_MIRROR_PROBES: usize = 8;
/// Lectura del RSS de SourceForge: responde enseguida, así que un fallo se muestra pronto.
const RSS_CONNECT_TIMEOUT: Duration = Duration::from_secs(4);
const RSS_READ_TIMEOUT: Duration = Duration::from_secs(5);
/// Comprobación de la ISO en SourceForge. Su `/download` redirige a
/// master.dl.sourceforge.net cuando ningún espejo sirve la ISO, y ese servidor puede
/// tardar más de 10 s en el saludo TLS (que en ureq cuenta como lectura) y hasta 20 s en
/// entregar el primer byte.
const AVAILABILITY_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const AVAILABILITY_READ_TIMEOUT: Duration = Duration::from_secs(20);
/// Intentos de la comprobación de disponibilidad antes de dar la ISO por no disponible.
const AVAILABILITY_ATTEMPTS: u32 = 2;
const AVAILABILITY_RETRY_DELAY: Duration = Duration::from_secs(2);
/// Periodo del temporizador de disponibilidad. Con el servidor disponible solo se
/// comprueba una de cada `SERVER_RECHECK_OK_TICKS` veces (cada diez minutos).
const SERVER_RECHECK_INTERVAL: Duration = Duration::from_secs(120);
const SERVER_RECHECK_OK_TICKS: u32 = 5;

fn check_download_cancellation(download_state: &AtomicU8) -> Result<(), String> {
    if download_state.load(Ordering::Acquire) == DOWNLOAD_CANCELLED {
        Err(DOWNLOAD_CANCELLED_MESSAGE.into())
    } else {
        Ok(())
    }
}

fn commit_download(download_state: &AtomicU8) -> Result<(), String> {
    download_state
        .compare_exchange(
            DOWNLOAD_RUNNING,
            DOWNLOAD_COMMITTING,
            Ordering::AcqRel,
            Ordering::Acquire,
        )
        .map(|_| ())
        .map_err(|_| DOWNLOAD_CANCELLED_MESSAGE.into())
}

const RSS: &str = "https://sourceforge.net/projects/winslim11-isos/rss?path=/";
/// Releases de WinSlim_Mirroring que publican los enlaces de descarga, cada una con un
/// único enlace `https://` en sus notas. Se identifican por su etiqueta.
/// Se leen del canal Atom público de las releases, que no cuenta para el límite de la
/// API de GitHub (60 consultas por hora y por IP sin autenticar, compartidas por todas
/// las copias abiertas de la aplicación). La API queda de respaldo.
const MIRROR_RELEASES_FEED: &str =
    "https://github.com/Christianlg97/WinSlim_Mirroring/releases.atom";
const MIRROR_RELEASES_API: &str =
    "https://api.github.com/repos/Christianlg97/WinSlim_Mirroring/releases?per_page=100";
/// Descarga alternativa (Google Drive): el botón la abre en el navegador.
const ALTERNATIVE_RELEASE_TAG: &str = "Gdrive";
/// Internet Archive: servidor principal de la descarga directa («Mirror 1»).
const ARCHIVE_RELEASE_TAG: &str = "IArchive";
const ARCHIVE_METADATA_API: &str = "https://archive.org/metadata";
/// Una consulta correcta de las releases se reutiliza este tiempo: cada comprobación
/// de servidores lee las dos a la vez.
const MIRROR_RELEASES_CACHE: Duration = Duration::from_secs(60);
/// Si fallan el canal y la API (y no hay una consulta anterior que reutilizar), el
/// error se repite este tiempo sin volver a consultar.
const MIRROR_RELEASES_RETRY: Duration = Duration::from_secs(30);
const ARCHIVE_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const ARCHIVE_READ_TIMEOUT: Duration = Duration::from_secs(15);
const DIRECT_UNAVAILABLE_MESSAGE: &str =
    "La ISO no está disponible para descarga directa. Prueba con la descarga alternativa externa.";
const SOURCEFORGE_FALLBACK_MESSAGE: &str =
    "Internet Archive no está disponible: ISO más reciente encontrada en SourceForge.";
#[derive(Clone, Debug, PartialEq, Eq)]
struct Iso {
    name: String,
    /// Enlace `/download` de SourceForge. Vacío si la ISO no está en SourceForge
    /// (ISO local o publicada solo en Internet Archive).
    url: String,
    size: u64,
    md5: Option<String>,
    published: u64,
    /// Enlace de la release `IArchive` comprobado para esta misma ISO.
    archive_url: Option<String>,
}

/// Servidor de la descarga directa (en la aplicación): Internet Archive («Mirror 1»,
/// el principal) y SourceForge («Mirror 2», solo cuando Internet Archive no ofrece la
/// ISO). Internet Archive es más rápido y se cae menos.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DirectSource {
    InternetArchive,
    SourceForge,
}

impl DirectSource {
    /// Marca en el paso 01 este servidor como disponible («Mirror 1» o «Mirror 2»).
    fn show_available(self, window: &MainWindow) {
        match self {
            Self::InternetArchive => window.set_archive_availability(1),
            Self::SourceForge => window.set_sourceforge_availability(1),
        }
    }

    fn log_name(self) -> &'static str {
        match self {
            Self::InternetArchive => "internet_archive",
            Self::SourceForge => "sourceforge",
        }
    }
}

/// ISO que ofrece la descarga directa y servidor que la sirve.
#[derive(Debug)]
struct DirectIso {
    iso: Iso,
    source: DirectSource,
}

/// Resultado de comprobar la descarga directa de la última ISO en los dos servidores.
#[derive(Debug)]
struct DirectCheck {
    /// ISO que se ofrece y servidor que la sirve (Internet Archive si puede); el error
    /// de Internet Archive si ninguno la sirve.
    found: Result<DirectIso, String>,
    /// SourceForge sirve esa misma ISO, también cuando la sirve Internet Archive.
    sourceforge: bool,
}

impl DirectCheck {
    /// Valores de `sourceforge-availability` y `archive-availability`.
    fn ui_values(&self) -> (i32, i32) {
        let archive = matches!(
            self.found,
            Ok(DirectIso {
                source: DirectSource::InternetArchive,
                ..
            })
        );
        (
            if self.sourceforge { 1 } else { -1 },
            if archive { 1 } else { -1 },
        )
    }
}

/// Indicadores del paso 01 («Mirror 1» = Internet Archive, «Mirror 2» = SourceForge y
/// descarga alternativa externa): `-1` no disponible, `0` comprobando, `1` disponible.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Availability {
    sourceforge: i32,
    archive: i32,
    alternative: i32,
}

impl Availability {
    /// «Conectando con los servidores de descarga…» hasta tener el resultado.
    const CHECKING: Self = Self {
        sourceforge: 0,
        archive: 0,
        alternative: 0,
    };

    fn show(self, window: &MainWindow) {
        window.set_sourceforge_availability(self.sourceforge);
        window.set_archive_availability(self.archive);
        window.set_alternative_availability(self.alternative);
    }
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Disk {
    number: u32,
    #[serde(default)]
    #[cfg_attr(target_os = "windows", allow(dead_code))]
    device_path: Option<String>,
    friendly_name: String,
    serial_number: Option<String>,
    size: u64,
    bus_type: String,
    is_boot: bool,
    is_system: bool,
    is_read_only: bool,
    #[serde(default)]
    volumes: Vec<Volume>,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Volume {
    letter: Option<String>,
    #[serde(default)]
    #[cfg_attr(target_os = "windows", allow(dead_code))]
    mount_path: Option<String>,
    /// Linux: `/dev/sdX1`. Windows: ruta del volumen (`\\?\Volume{…}\`).
    #[serde(default)]
    device_path: Option<String>,
    label: Option<String>,
    file_system: Option<String>,
    #[serde(default)]
    size: u64,
    #[serde(default)]
    partition_number: u32,
}

#[derive(Default)]
struct State {
    iso: Option<Iso>,
    local_iso: Option<PathBuf>,
    // Última ISO localizada en línea (SourceForge o Internet Archive). «Descartar ISO
    // local» vuelve a ella.
    remote_iso: Option<Iso>,
    disks: Vec<Disk>,
    selected: Option<u32>,
    // Disco mostrado en el diálogo de confirmación: se prepara ese y no otro.
    confirming: Option<u32>,
    busy: bool,
}

/// Un pánico en un hilo envenena el Mutex; el estado sigue siendo coherente
/// porque cada sección solo asigna campos, así que se recupera en vez de abortar.
fn lock_state(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Si un hilo de trabajo entra en pánico, `finish` no llega a ejecutarse.
/// Este guardián libera la interfaz para que no quede bloqueada como ocupada.
struct PanicGuard {
    weak: slint::Weak<MainWindow>,
    state: Arc<Mutex<State>>,
    download_state: Option<Arc<AtomicU8>>,
}

impl PanicGuard {
    fn new(
        weak: &slint::Weak<MainWindow>,
        state: &Arc<Mutex<State>>,
        download_state: Option<&Arc<AtomicU8>>,
    ) -> Self {
        Self {
            weak: weak.clone(),
            state: state.clone(),
            download_state: download_state.cloned(),
        }
    }
}

impl Drop for PanicGuard {
    fn drop(&mut self) {
        if !thread::panicking() {
            return;
        }
        lock_state(&self.state).busy = false;
        if let Some(download_state) = &self.download_state {
            download_state.store(DOWNLOAD_IDLE, Ordering::Release);
        }
        log_event("ERROR etapa=hilo_trabajo panico=true interfaz_liberada".into());
        ui(self.weak.clone(), |window| {
            window.set_busy(false);
            window.set_usb_detecting(false);
            window.set_download_active(false);
            window.set_download_cancelling(false);
            window.set_verifying(false);
            window.set_verification_cancelling(false);
            window.set_preparing(false);
            window.set_progress(0.0);
            show_status(
                &window,
                "Error interno inesperado. Consulta el Registro.".into(),
            );
        });
    }
}

fn ui<F: FnOnce(MainWindow) + Send + 'static>(weak: slint::Weak<MainWindow>, f: F) {
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(window) = weak.upgrade() {
            f(window);
        }
    });
}

/// Cambia el texto de la barra de estado y repinta la ventana entera.
///
/// Con el renderizado parcial de Slint 1.18.1 en Windows, el texto de estado se
/// quedó congelado en pantalla aunque su valor cambiaba (la barra de progreso de
/// al lado sí avanzaba) y solo se corregía al repintar toda la ventana con
/// Alt+Tab. Invertir `redraw-flip` provoca ese mismo repintado completo, que
/// cuesta 1-4 ms y ocurre como mucho cuatro veces por segundo.
/// Todo cambio del texto de estado debe pasar por aquí.
fn show_status(window: &MainWindow, text: slint::SharedString) {
    window.set_status_text(text);
    window.set_redraw_flip(!window.get_redraw_flip());
}

fn status(weak: slint::Weak<MainWindow>, message: impl Into<String>) {
    let message = message.into();
    ui(weak, move |window| show_status(&window, message.into()));
}

fn finish(weak: slint::Weak<MainWindow>, result: Result<String, String>, state: Arc<Mutex<State>>) {
    lock_state(&state).busy = false;
    log_event(match &result {
        Ok(message) => format!("INFO resultado=OK detalle={message}"),
        Err(message) => format!("ERROR resultado=FALLO detalle={message}"),
    });
    ui(weak, move |window| {
        window.set_busy(false);
        window.set_preparing(false);
        show_status(
            &window,
            match result {
                Ok(message) => message.into(),
                Err(message) => format!("Error: {message}").into(),
            },
        );
    });
}

fn finish_download(
    weak: slint::Weak<MainWindow>,
    result: Result<String, String>,
    state: Arc<Mutex<State>>,
    download_state: Arc<AtomicU8>,
) {
    let cancelled = result
        .as_ref()
        .err()
        .is_some_and(|error| is_cancellation(error));
    download_state.store(DOWNLOAD_IDLE, Ordering::Release);
    ui(weak.clone(), move |window| {
        window.set_download_active(false);
        window.set_download_cancelling(false);
        if cancelled {
            window.set_progress(0.0);
        }
    });
    // Una cancelación no es un error: se muestra su mensaje tal cual.
    finish(
        weak,
        if cancelled {
            Ok(result.unwrap_err())
        } else {
            result
        },
        state,
    );
}

// Al superar este tamaño, el registro pasa a operations.log.1 y se empieza otro.
const LOG_MAX_BYTES: u64 = 5 * 1024 * 1024;
const LOG_VIEW_BYTES: u64 = 500_000;
// Varios hilos registran a la vez (p. ej. las conexiones paralelas); el cerrojo
// evita líneas mezcladas y que dos hilos roten el archivo al mismo tiempo.
static LOG_LOCK: Mutex<()> = Mutex::new(());

fn rotated_log_path(path: &Path) -> PathBuf {
    path.with_extension("log.1")
}

fn log_event(message: String) {
    let Some(path) = log_path() else {
        return;
    };
    let Some(dir) = path.parent() else {
        return;
    };
    // La línea completa se forma antes de escribir para enviarla en una sola escritura.
    let line = format!("{} {message}\n", httpdate::fmt_http_date(SystemTime::now()));
    let _lock = LOG_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    if fs::create_dir_all(dir).is_err() {
        return;
    }
    if fs::metadata(&path).is_ok_and(|metadata| metadata.len() >= LOG_MAX_BYTES) {
        let _ = fs::rename(&path, rotated_log_path(&path));
    }
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&path) {
        let _ = file.write_all(line.as_bytes());
    }
}

fn clear_log() -> Result<(), String> {
    let path = log_path().ok_or("No se encontró el directorio del registro")?;
    let _lock = LOG_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    match fs::remove_file(rotated_log_path(&path)) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.to_string()),
    }
    fs::write(&path, "").map_err(|error| error.to_string())
}

/// Guarda el registro completo: la parte rotada (más antigua) seguida de la actual.
fn export_log(source: &Path, target: &Path) -> Result<(), String> {
    let _lock = LOG_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    let mut output = File::create(target).map_err(|error| error.to_string())?;
    for path in [rotated_log_path(source), source.to_path_buf()] {
        match File::open(&path) {
            Ok(mut input) => {
                std::io::copy(&mut input, &mut output).map_err(|error| error.to_string())?;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.to_string()),
        }
    }
    output.sync_all().map_err(|error| error.to_string())
}

fn read_log() -> String {
    let Some(path) = log_path() else {
        return "No se encontró el directorio del registro".into();
    };
    let mut file = match File::open(&path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return "El registro está vacío".into()
        }
        Err(e) => return format!("No se pudo leer el registro: {e}"),
    };
    // Solo se lee el final: el registro puede ocupar varios MB y esta función
    // se ejecuta en el hilo de la interfaz mientras el panel está abierto.
    let length = file.metadata().map(|metadata| metadata.len()).unwrap_or(0);
    let start = length.saturating_sub(LOG_VIEW_BYTES);
    let mut bytes = Vec::new();
    if let Err(e) = file
        .seek(SeekFrom::Start(start))
        .and_then(|_| file.read_to_end(&mut bytes))
    {
        return format!("No se pudo leer el registro: {e}");
    }
    let mut contents = String::from_utf8_lossy(&bytes).into_owned();
    if start > 0 {
        // El corte puede caer a mitad de línea o de carácter: se empieza en la siguiente línea.
        if let Some(newline) = contents.find('\n') {
            contents.drain(..=newline);
        }
        contents.insert_str(0, "[Se muestran los últimos 500 KB del registro]\n");
    }
    contents
}

fn http_error(stage: &str, error: ureq::Error) -> String {
    let (summary, technical) = match error {
        ureq::Error::Status(code, response) => (
            format!("HTTP {code} al acceder a SourceForge"),
            format!(
                "status={code} url={}",
                response.get_url().split('?').next().unwrap_or("")
            ),
        ),
        ureq::Error::Transport(transport) => {
            let mut details = format!(
                "kind={:?} message={:?} url={:?}",
                transport.kind(),
                transport.message(),
                transport
                    .url()
                    .map(|u| u.as_str().split('?').next().unwrap_or(""))
            );
            let mut source = std::error::Error::source(&transport);
            while let Some(cause) = source {
                details.push_str(&format!(" -> {cause}"));
                source = cause.source();
            }
            let lower = details.to_ascii_lowercase();
            let summary = if transport.kind() == ureq::ErrorKind::Dns {
                "Error DNS al localizar SourceForge"
            } else if transport.kind() == ureq::ErrorKind::TooManyRedirects {
                "Demasiadas redirecciones de descarga"
            } else if lower.contains("timed out") || lower.contains("timeout") {
                "Tiempo de espera agotado"
            } else if lower.contains("tls") || lower.contains("certificate") {
                "Error de seguridad HTTPS/TLS"
            } else if transport.kind() == ureq::ErrorKind::ConnectionFailed {
                "Sin conexión con el servidor"
            } else {
                "Error de red al acceder a SourceForge"
            };
            (summary.into(), details)
        }
    };
    log_event(format!("ERROR etapa={stage} detalle={technical}"));
    format!("{summary} ({stage}; consulta Registro)")
}

fn file_error(stage: &str, path: &Path, error: std::io::Error) -> String {
    let summary = if matches!(error.raw_os_error(), Some(112 | 28)) {
        "No hay espacio suficiente en el disco"
    } else if error.kind() == std::io::ErrorKind::PermissionDenied {
        "No hay permiso para escribir el archivo"
    } else {
        "Error de archivo"
    };
    log_event(format!(
        "ERROR etapa={stage} ruta={} kind={:?} os_code={:?} detalle={error}",
        path.display(),
        error.kind(),
        error.raw_os_error()
    ));
    format!("{summary} ({stage}; consulta Registro)")
}

fn begin(state: &Arc<Mutex<State>>, window: &MainWindow) -> bool {
    let mut state = lock_state(state);
    if state.busy {
        return false;
    }
    state.busy = true;
    window.set_busy(true);
    window.set_progress(0.0);
    window.set_preparation_complete(false);
    true
}

fn fetch_latest() -> Result<Iso, String> {
    log_event(format!("INFO etapa=consultar_iso url={RSS}"));
    let response = ureq::builder()
        .timeout_connect(RSS_CONNECT_TIMEOUT)
        .timeout_read(RSS_READ_TIMEOUT)
        .build()
        .get(RSS)
        .set("User-Agent", "WinSlimUsbCreator/0.1")
        .call()
        .map_err(|e| http_error("consultar RSS", e))?;
    log_event(format!(
        "DEBUG etapa=consultar_iso http={} url={}",
        response.status(),
        response.get_url().split('?').next().unwrap_or("")
    ));
    let xml = response
        .into_string()
        .map_err(|e| format!("Respuesta RSS inválida: {e}"))?;
    let iso = parse_latest(&xml)?;
    log_event(format!(
        "INFO etapa=consultar_iso iso={} bytes={} md5={:?}",
        iso.name, iso.size, iso.md5
    ));
    Ok(iso)
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
struct MirrorRelease {
    tag_name: String,
    body: Option<String>,
}

/// Releases de WinSlim_Mirroring ya consultadas.
struct MirrorReleasesCache {
    /// Última consulta correcta. Pasado `MIRROR_RELEASES_CACHE` se vuelve a consultar,
    /// pero se sigue usando si GitHub no responde.
    releases: Option<(Instant, Vec<MirrorRelease>)>,
    /// Último fallo del canal y de la API, sin consulta anterior que reutilizar.
    failure: Option<(Instant, String)>,
}

static MIRROR_RELEASES: Mutex<MirrorReleasesCache> = Mutex::new(MirrorReleasesCache {
    releases: None,
    failure: None,
});

/// Releases de WinSlim_Mirroring en una sola petición, reutilizada durante
/// `MIRROR_RELEASES_CACHE`. El bloqueo se mantiene durante la consulta para que las
/// comprobaciones simultáneas de Drive e Internet Archive hagan una sola petición.
/// Primero el canal Atom y, si falla, la API; si fallan los dos, la última consulta
/// correcta aunque haya caducado.
fn mirror_releases() -> Result<Vec<MirrorRelease>, String> {
    let mut cache = MIRROR_RELEASES
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if let Some((fetched, releases)) = &cache.releases {
        if fetched.elapsed() < MIRROR_RELEASES_CACHE {
            return Ok(releases.clone());
        }
    }
    if let Some((failed, error)) = &cache.failure {
        if failed.elapsed() < MIRROR_RELEASES_RETRY {
            return Err(error.clone());
        }
    }
    let fetched = fetch_releases_feed().or_else(|feed_error| {
        log_event(format!(
            "WARNING etapa=consultar_releases fuente=atom detalle={feed_error}"
        ));
        fetch_releases_api().map_err(|api_error| {
            log_event(format!(
                "WARNING etapa=consultar_releases fuente=api detalle={api_error}"
            ));
            api_error
        })
    });
    match fetched {
        Ok(releases) => {
            cache.releases = Some((Instant::now(), releases.clone()));
            cache.failure = None;
            Ok(releases)
        }
        Err(error) => match &cache.releases {
            Some((_, releases)) => {
                log_event("WARNING etapa=consultar_releases usar=consulta_anterior".into());
                Ok(releases.clone())
            }
            None => {
                cache.failure = Some((Instant::now(), error.clone()));
                Err(error)
            }
        },
    }
}

fn fetch_releases_feed() -> Result<Vec<MirrorRelease>, String> {
    log_event(format!(
        "INFO etapa=consultar_releases url={MIRROR_RELEASES_FEED}"
    ));
    let response = ureq::builder()
        .timeout_connect(Duration::from_secs(10))
        .timeout_read(Duration::from_secs(10))
        .build()
        .get(MIRROR_RELEASES_FEED)
        .set("User-Agent", "WinSlimUsbCreator/0.1")
        .call()
        .map_err(|error| format!("No se pudo consultar el canal de releases de GitHub: {error}"))?;
    let mut feed = String::new();
    response
        .into_reader()
        .take(1024 * 1024)
        .read_to_string(&mut feed)
        .map_err(|error| format!("No se pudo leer el canal de releases de GitHub: {error}"))?;
    let releases = releases_from_feed(&feed);
    if releases.is_empty() {
        return Err("El canal de releases de GitHub no contiene ninguna release".into());
    }
    Ok(releases)
}

fn fetch_releases_api() -> Result<Vec<MirrorRelease>, String> {
    log_event(format!(
        "INFO etapa=consultar_releases url={MIRROR_RELEASES_API}"
    ));
    let response = ureq::get(MIRROR_RELEASES_API)
        .set("User-Agent", "WinSlimUsbCreator/0.1")
        .set("Accept", "application/vnd.github+json")
        .timeout(Duration::from_secs(15))
        .call()
        .map_err(|error| format!("No se pudieron consultar las releases de GitHub: {error}"))?;
    serde_json::from_reader(response.into_reader())
        .map_err(|error| format!("La respuesta de GitHub no es válida: {error}"))
}

/// Releases del canal Atom de GitHub: la etiqueta sale del enlace `…/releases/tag/<etiqueta>`
/// de cada `<entry>` y las notas, de su `<content type="html">` (HTML escapado en XML;
/// `release_link_from_notes` ya entiende el `&amp;` que queda en los enlaces).
fn releases_from_feed(feed: &str) -> Vec<MirrorRelease> {
    fn between<'a>(text: &'a str, start: &str, end: &str) -> Option<&'a str> {
        let (_, rest) = text.split_once(start)?;
        rest.split_once(end).map(|(inside, _)| inside)
    }
    feed.split("<entry>")
        .skip(1)
        .filter_map(|entry| {
            let tag = between(entry, "/releases/tag/", "\"")?;
            let body = between(entry, "<content type=\"html\">", "</content>").unwrap_or("");
            Some(MirrorRelease {
                tag_name: tag.to_owned(),
                body: Some(
                    body.replace("&lt;", "<")
                        .replace("&gt;", ">")
                        .replace("&quot;", "\"")
                        .replace("&#39;", "'")
                        .replace("&apos;", "'")
                        .replace("&amp;", "&"),
                ),
            })
        })
        .collect()
}

/// Único enlace HTTPS de las notas de la release con la etiqueta `tag`.
fn fetch_release_link(tag: &str) -> Result<url::Url, String> {
    let releases = mirror_releases()?;
    let release = releases
        .iter()
        .find(|release| release.tag_name == tag)
        .ok_or_else(|| format!("GitHub no tiene la release «{tag}»"))?;
    release_link_from_notes(release.body.as_deref().unwrap_or(""))
}

fn release_link_from_notes(notes: &str) -> Result<url::Url, String> {
    let mut selected = None;
    for (start, _) in notes.match_indices("https://") {
        // match_indices devuelve la coincidencia, no el resto de la URL.
        let raw = notes[start..]
            .split(|character: char| {
                character.is_whitespace() || matches!(character, ')' | ']' | '>' | '<' | '"' | '\'')
            })
            .next()
            .unwrap_or("")
            .trim_end_matches(['.', ',', ';']);
        let decoded = raw.replace("&amp;", "&");
        if let Ok(link) = url::Url::parse(&decoded) {
            if link.scheme() == "https"
                && link.host_str().is_some()
                && link.username().is_empty()
                && link.password().is_none()
            {
                if selected.as_ref().is_some_and(|previous| previous != &link) {
                    return Err("Las notas de la release contienen varios enlaces HTTPS; no se puede identificar la descarga".into());
                }
                selected = Some(link);
            }
        }
    }
    selected.ok_or_else(|| {
        "Las notas de la release no contienen un enlace HTTPS de descarga válido".into()
    })
}

/// Enlace de la descarga alternativa externa (release `Gdrive`).
fn fetch_alternative_link() -> Result<url::Url, String> {
    log_event(format!(
        "INFO etapa=consultar_descarga_alternativa release={ALTERNATIVE_RELEASE_TAG}"
    ));
    fetch_release_link(ALTERNATIVE_RELEASE_TAG)
}

fn fetch_available_alternative_link() -> Result<url::Url, String> {
    let link = fetch_alternative_link()?;
    // Solo leemos las cabeceras: un enlace borrado o privado no cuenta como alternativa.
    let response = ureq::builder()
        .timeout_connect(Duration::from_secs(10))
        .timeout_read(Duration::from_secs(10))
        .build()
        .get(link.as_str())
        .set("User-Agent", "WinSlimUsbCreator/0.1")
        .call()
        .map_err(|error| match error {
            ureq::Error::Status(code, _) => {
                format!("La descarga alternativa externa respondió HTTP {code}")
            }
            ureq::Error::Transport(transport) => {
                format!("No se pudo acceder a la descarga alternativa externa: {transport}")
            }
        })?;
    let final_host = url::Url::parse(response.get_url())
        .ok()
        .and_then(|url| url.host_str().map(str::to_owned));
    if final_host.as_deref() == Some("accounts.google.com") {
        return Err("La descarga alternativa externa requiere iniciar sesión en Google".into());
    }
    Ok(link)
}

fn alternative_availability() -> i32 {
    match fetch_available_alternative_link() {
        Ok(link) => {
            log_event(format!(
                "INFO etapa=comprobar_alternativa disponible=true dominio={}",
                link.host_str().unwrap_or("")
            ));
            1
        }
        Err(error) => {
            log_event(format!(
                "WARNING etapa=comprobar_alternativa disponible=false detalle={error}"
            ));
            -1
        }
    }
}

#[derive(Deserialize)]
struct ArchiveFiles {
    #[serde(default)]
    result: Vec<ArchiveFile>,
}

#[derive(Deserialize)]
struct ArchiveFile {
    name: String,
    size: Option<String>,
    md5: Option<String>,
    mtime: Option<String>,
}

/// Item y archivo de un enlace `https://archive.org/download/<item>/<archivo>`. Solo
/// se admiten `[A-Za-z0-9._-]` (los que usa `InternetArchive_Upload_ISO.cmd`), así que
/// no hay nada que decodificar.
fn archive_item_and_file(link: &url::Url) -> Result<(String, String), String> {
    let valid = |segment: &str| {
        !segment.is_empty()
            && !segment.starts_with('.')
            && segment
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
    };
    let segments = link
        .path_segments()
        .map(|segments| segments.collect::<Vec<_>>())
        .unwrap_or_default();
    match (link.host_str().unwrap_or(""), segments.as_slice()) {
        ("archive.org" | "www.archive.org", ["download", item, file])
            if valid(item) && valid(file) =>
        {
            Ok(((*item).to_owned(), (*file).to_owned()))
        }
        _ => Err(format!(
            "El enlace de Internet Archive no tiene la forma https://archive.org/download/<item>/<archivo>: {link}"
        )),
    }
}

/// ISO del enlace `link` según los metadatos de su item (`files`): Internet Archive
/// calcula el tamaño y el MD5 de cada archivo subido, y solo el dueño del item puede
/// cambiarlo.
fn archive_iso_from_files(link: &url::Url, files: ArchiveFiles) -> Result<Iso, String> {
    let (item, name) = archive_item_and_file(link)?;
    let lower = name.to_ascii_lowercase();
    if !lower.starts_with("winslim") || !lower.ends_with(".iso") {
        return Err(format!(
            "El enlace de Internet Archive no es una ISO de WinSlim: {name}"
        ));
    }
    let file = files
        .result
        .into_iter()
        .find(|file| file.name == name)
        .ok_or_else(|| format!("Internet Archive no tiene {name} en el item {item}"))?;
    let size = file
        .size
        .as_deref()
        .and_then(|size| size.parse::<u64>().ok())
        .filter(|&size| size >= 100_000_000)
        .ok_or_else(|| format!("Internet Archive no publica un tamaño válido de {name}"))?;
    let md5 = file
        .md5
        .filter(|hash| hash.len() == 32 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .ok_or_else(|| format!("Internet Archive no publica el MD5 de {name}"))?
        .to_ascii_lowercase();
    Ok(Iso {
        name,
        url: String::new(),
        size,
        md5: Some(md5),
        published: file
            .mtime
            .as_deref()
            .and_then(|mtime| mtime.parse().ok())
            .unwrap_or(0),
        archive_url: Some(link.to_string()),
    })
}

/// ISO publicada en la release `IArchive`, con su tamaño y MD5 en Internet Archive.
fn fetch_archive_iso() -> Result<Iso, String> {
    let link = fetch_release_link(ARCHIVE_RELEASE_TAG)?;
    let (item, _) = archive_item_and_file(&link)?;
    let url = format!("{ARCHIVE_METADATA_API}/{item}/files");
    log_event(format!("INFO etapa=consultar_internet_archive url={url}"));
    let response = ureq::builder()
        .timeout_connect(ARCHIVE_CONNECT_TIMEOUT)
        .timeout_read(ARCHIVE_READ_TIMEOUT)
        .build()
        .get(&url)
        .set("User-Agent", "WinSlimUsbCreator/0.1")
        .call()
        .map_err(|error| http_error("consultar Internet Archive", error))?;
    let files: ArchiveFiles = serde_json::from_reader(response.into_reader())
        .map_err(|error| format!("La respuesta de Internet Archive no es válida: {error}"))?;
    archive_iso_from_files(&link, files)
}

/// Mismo archivo: mismo nombre y tamaño y, si ambos lo publican, mismo MD5.
fn same_iso(a: &Iso, b: &Iso) -> bool {
    a.name == b.name
        && a.size == b.size
        && match (&a.md5, &b.md5) {
            (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
            _ => true,
        }
}

/// ISO de la release `IArchive`, si Internet Archive la sirve.
fn check_archive_iso() -> Result<Iso, String> {
    let archived = fetch_archive_iso()?;
    check_download_available_at(
        archived.archive_url.as_deref().unwrap_or(""),
        &archived,
        ARCHIVE_CONNECT_TIMEOUT,
        ARCHIVE_READ_TIMEOUT,
    )?;
    Ok(archived)
}

/// Une las comprobaciones de los dos servidores. `archived` es la ISO de la release
/// `IArchive` si Internet Archive la sirve y `sourceforge`, la del RSS (`listed`) si
/// SourceForge la sirve. Se ofrece la de Internet Archive (con los datos y el enlace
/// del RSS si es la misma, para que SourceForge quede de respaldo); si Internet Archive
/// no sirve ninguna, la de SourceForge. Si ninguno la sirve, el error de Internet Archive.
fn direct_check_result(
    listed: Option<&Iso>,
    sourceforge: Result<Iso, String>,
    archived: Result<Iso, String>,
) -> DirectCheck {
    match (archived, sourceforge) {
        (Ok(archived), sourceforge) => DirectCheck {
            sourceforge: sourceforge.is_ok_and(|iso| same_iso(&iso, &archived)),
            found: Ok(DirectIso {
                iso: match listed {
                    Some(iso) if same_iso(iso, &archived) => Iso {
                        archive_url: archived.archive_url,
                        ..iso.clone()
                    },
                    _ => archived,
                },
                source: DirectSource::InternetArchive,
            }),
        },
        (Err(_), Ok(iso)) => DirectCheck {
            sourceforge: true,
            found: Ok(DirectIso {
                iso,
                source: DirectSource::SourceForge,
            }),
        },
        (Err(error), Err(_)) => DirectCheck {
            sourceforge: false,
            found: Err(error),
        },
    }
}

/// Comprueba a la vez si Internet Archive sirve la ISO de la release `IArchive` y si
/// SourceForge sirve la de su RSS (`listed`, con los reintentos de
/// `confirm_download_available`). El paso 01 muestra los dos por separado.
fn check_direct_download(listed: &Result<Iso, String>) -> DirectCheck {
    let (sourceforge, archived) = thread::scope(|scope| {
        let archived = scope.spawn(check_archive_iso);
        let sourceforge = listed
            .clone()
            .and_then(|iso| confirm_download_available(&iso).map(|()| iso));
        let archived = archived
            .join()
            .unwrap_or_else(|_| Err("La comprobación de Internet Archive falló".into()));
        (sourceforge, archived)
    });
    if let Err(error) = &archived {
        log_event(format!(
            "WARNING etapa=comprobar_servidor servidor=internet_archive iso_disponible=false detalle={error}"
        ));
    }
    match (&archived, &sourceforge) {
        (_, Err(error)) => log_event(format!(
            "WARNING etapa=comprobar_servidor servidor=sourceforge iso_disponible=false detalle={error}"
        )),
        (Ok(archived), Ok(iso)) if !same_iso(iso, archived) => log_event(format!(
            "WARNING etapa=comprobar_servidor servidor=sourceforge iso_disponible=false detalle=publica otra ISO ({})",
            iso.name
        )),
        _ => {}
    }
    direct_check_result(listed.as_ref().ok(), sourceforge, archived)
}

/// Ni Internet Archive ni SourceForge ofrecen la ISO: marca la descarga directa como no
/// disponible y comprueba si queda la alternativa. Devuelve si está disponible.
fn report_direct_unavailable(weak: slint::Weak<MainWindow>) -> bool {
    ui(weak.clone(), |window| Availability::CHECKING.show(&window));
    let alternative = alternative_availability();
    ui(weak, move |window| {
        Availability {
            sourceforge: -1,
            archive: -1,
            alternative,
        }
        .show(&window)
    });
    alternative == 1
}

/// Copia de `iso` en la carpeta de descargas de la aplicación, si existe con el
/// tamaño publicado. Su MD5 no se comprueba aquí: lo hace «Verificar integridad de
/// la ISO» a petición y, en todo caso, la preparación antes de copiarla al USB.
fn downloaded_copy(iso: &Iso) -> Option<PathBuf> {
    downloaded_copy_in(&downloads_dir().ok()?, iso)
}

fn downloaded_copy_in(dir: &Path, iso: &Iso) -> Option<PathBuf> {
    let path = dir.join(&iso.name);
    fs::metadata(&path)
        .is_ok_and(|metadata| metadata.is_file() && metadata.len() == iso.size)
        .then_some(path)
}

/// Siguiente paso una vez la ISO está lista, según haya ya un USB elegido o no.
fn next_step(state: &Mutex<State>) -> &'static str {
    if lock_state(state).selected.is_some() {
        "Continúa en el paso 03."
    } else {
        "Selecciona una unidad USB para continuar."
    }
}

/// Muestra en el paso 01 la ISO en línea `iso`: lista para el paso 02 si ya está
/// en la carpeta de descargas, o pendiente de descargar si no. Con `availability_pending`
/// los indicadores de los servidores quedan en «Conectando…» hasta la comprobación.
/// Devuelve si la ISO ya estaba descargada.
fn show_remote_iso(
    weak: &slint::Weak<MainWindow>,
    state: &Arc<Mutex<State>>,
    iso: &Iso,
    availability_pending: bool,
) -> bool {
    let downloaded = downloaded_copy(iso);
    let mut current = lock_state(state);
    // Misma versión y misma copia que ya se mostraban: se conserva el USB elegido.
    let unchanged = current.local_iso == downloaded
        && current.iso.as_ref().is_some_and(|previous| {
            previous.url == iso.url
                && previous.name == iso.name
                && previous.size == iso.size
                && previous.md5 == iso.md5
        });
    current.iso = Some(iso.clone());
    current.remote_iso = Some(iso.clone());
    current.local_iso = downloaded.clone();
    if !unchanged {
        current.selected = None;
    }
    drop(current);
    let verified = downloaded
        .as_ref()
        .is_some_and(|path| iso_recently_verified(path, iso));
    if let Some(path) = &downloaded {
        log_event(format!(
            "INFO etapa=consultar_iso ya_descargada=true verificada={verified} ruta={}",
            path.display()
        ));
    }
    let name = iso.name.clone();
    let size = human(iso.size);
    let stage = if downloaded.is_some() { 3 } else { 1 };
    let local_file = downloaded
        .as_ref()
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_else(|| "Sin descargar".into());
    ui(weak.clone(), move |w| {
        w.set_iso_name(name.into());
        w.set_iso_size(size.into());
        w.set_iso_stage(stage);
        w.set_iso_verified(verified);
        w.set_local_file(local_file.into());
        if availability_pending {
            // El paso 01 muestra «Conectando con los servidores de descarga…» hasta
            // que la comprobación publica el resultado.
            Availability::CHECKING.show(&w);
        }
        if !unchanged {
            w.set_selected_disk(-1);
            w.set_reuse_ventoy(false);
            w.set_preparation_complete(false);
        }
    });
    stage == 3
}

/// Muestra en el paso 01 la ISO encontrada en el RSS, con su disponibilidad pendiente
/// de confirmar. Devuelve si ya estaba descargada.
fn show_found_iso(weak: &slint::Weak<MainWindow>, state: &Arc<Mutex<State>>, iso: &Iso) -> bool {
    show_remote_iso(weak, state, iso, true)
}

/// Deja en el paso 01 la ISO en línea `iso`, guardada en `path`, lista para el
/// paso 02 (tras descargarla o al comprobar que ya estaba descargada).
fn show_downloaded_iso(
    weak: &slint::Weak<MainWindow>,
    state: &Arc<Mutex<State>>,
    iso: &Iso,
    path: &Path,
) {
    {
        let mut current = lock_state(state);
        current.iso = Some(iso.clone());
        current.remote_iso = Some(iso.clone());
        current.local_iso = Some(path.to_path_buf());
        current.selected = None;
    }
    let verified = iso_recently_verified(path, iso);
    let name = iso.name.clone();
    let size = human(iso.size);
    let local_file = path.to_string_lossy().into_owned();
    ui(weak.clone(), move |w| {
        w.set_iso_name(name.into());
        w.set_iso_size(size.into());
        w.set_local_file(local_file.into());
        w.set_iso_stage(3);
        w.set_iso_verified(verified);
        w.set_preparation_complete(false);
        w.set_selected_disk(-1);
        w.set_reuse_ventoy(false);
    });
}

/// La ISO descargada ya no se puede usar (estaba dañada y se eliminó, o se borró fuera
/// de la aplicación): el paso 01 vuelve a ofrecer la descarga de la misma versión.
fn forget_downloaded_iso(weak: &slint::Weak<MainWindow>, state: &Arc<Mutex<State>>) {
    {
        let mut current = lock_state(state);
        current.local_iso = None;
        current.selected = None;
    }
    ui(weak.clone(), |w| {
        w.set_iso_stage(1);
        w.set_iso_verified(false);
        w.set_local_file("Sin descargar".into());
        w.set_progress(0.0);
        w.set_selected_disk(-1);
        w.set_reuse_ventoy(false);
    });
}

/// Elimina una ISO descargada que no supera la verificación: no sirve para preparar el
/// USB y, mientras siga en la carpeta de descargas, se seguiría dando por descargada.
/// Solo borra archivos de la carpeta de descargas de la aplicación. Devuelve el mensaje
/// para la interfaz.
fn discard_corrupt_download(path: &Path) -> String {
    log_event(format!(
        "ERROR etapa=verificar_iso iso_descargada_no_coincide ruta={}",
        path.display()
    ));
    discard_corrupt_download_in(path, downloads_dir().ok().as_deref())
}

fn discard_corrupt_download_in(path: &Path, downloads: Option<&Path>) -> String {
    if downloads.is_some_and(|dir| path.parent() == Some(dir)) {
        match fs::remove_file(path) {
            Ok(()) => {
                log_event(format!(
                    "INFO etapa=verificar_iso iso_danada_eliminada ruta={}",
                    path.display()
                ));
                return "La ISO descargada está dañada o incompleta (su suma MD5 no coincide con la publicada) y se ha eliminado. Descárgala de nuevo.".into();
            }
            Err(error) => {
                file_error("eliminar ISO dañada", path, error);
            }
        }
    }
    "La ISO descargada está dañada o incompleta (su suma MD5 no coincide con la publicada). Descárgala de nuevo.".into()
}

fn parse_latest(xml: &str) -> Result<Iso, String> {
    let doc = roxmltree::Document::parse(&xml).map_err(|e| format!("RSS inválido: {e}"))?;
    let mut choices = Vec::new();
    for item in doc.descendants().filter(|n| n.has_tag_name("item")) {
        let get = |name: &str| {
            item.children()
                .find(|n| n.is_element() && n.tag_name().name() == name)
                .and_then(|n| n.text())
                .map(str::trim)
        };
        // Solo se aceptan ISOs de la raíz del proyecto: la descarga y la
        // comprobación de espejos esperan /project/winslim11-isos/<nombre>, y
        // así se ignoran subcarpetas como la .rsync-partial de una subida a medias.
        let name = get("title").unwrap_or("").trim_start_matches('/');
        if !name.to_ascii_lowercase().starts_with("winslim")
            || !name.to_ascii_lowercase().ends_with(".iso")
            || name.contains(['/', '\\'])
        {
            continue;
        }
        let Some(url) = get("link") else { continue };
        let Some(file_part) = url
            .strip_prefix("https://sourceforge.net/projects/winslim11-isos/files/")
            .and_then(|rest| rest.strip_suffix("/download"))
        else {
            continue;
        };
        if file_part.contains('/') {
            continue;
        }
        let media = item
            .descendants()
            .find(|n| n.is_element() && n.tag_name().name() == "content");
        let size = media
            .and_then(|n| n.attribute("filesize"))
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0);
        if size < 100_000_000 {
            continue;
        }
        // SourceForge publica <media:hash algo="md5">; se exige el algoritmo y el
        // formato para no comparar nunca el MD5 con otro tipo de suma.
        let md5 = media
            .and_then(|n| {
                n.descendants().find(|n| {
                    n.is_element()
                        && n.tag_name().name() == "hash"
                        && n.attribute("algo")
                            .is_some_and(|algo| algo.eq_ignore_ascii_case("md5"))
                })
            })
            .and_then(|n| n.text())
            .map(str::trim)
            .filter(|hash| hash.len() == 32 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()))
            .map(str::to_owned);
        let published = get("pubDate")
            .and_then(|s| httpdate::parse_http_date(&s.replace(" UT", " GMT")).ok())
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        choices.push(Iso {
            name: name.to_owned(),
            url: url.to_owned(),
            size,
            md5,
            published,
            archive_url: None,
        });
    }
    choices
        .into_iter()
        .max_by_key(|iso| iso.published)
        .ok_or_else(|| "No se encontró ninguna ISO válida en el RSS de SourceForge".into())
}

fn disk_label(disk: &Disk) -> String {
    let letters = disk
        .volumes
        .iter()
        .filter_map(volume_display)
        .collect::<Vec<_>>()
        .join(", ");
    let letter_part = if letters.is_empty() {
        "sin montar".to_owned()
    } else {
        letters
    };
    format!(
        "Disco {} · {} · {} · {}",
        disk.number,
        disk.friendly_name,
        human(disk.size),
        letter_part
    )
}

fn disk_rows(disks: &[Disk]) -> Vec<DiskRow> {
    disks
        .iter()
        .map(|disk| DiskRow {
            label: SharedString::from(disk_label(disk)),
            detail: SharedString::from(format!(
                "USB · {}{}{}",
                // Las particiones sin formato no deben dejar huecos («exFAT /  / FAT»).
                disk.volumes
                    .iter()
                    .filter_map(|volume| volume.file_system.as_deref())
                    .filter(|file_system| !file_system.is_empty())
                    .collect::<Vec<_>>()
                    .join(" / "),
                disk.volumes
                    .iter()
                    .filter_map(|volume| volume.label.as_deref())
                    .filter(|label| !label.is_empty())
                    .map(|label| format!(" · {label}"))
                    .collect::<String>(),
                if disk.is_read_only {
                    " · solo lectura"
                } else {
                    ""
                }
            )),
            number: disk.number as i32,
        })
        .collect()
}

fn human(bytes: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = KIB * 1024;
    const GIB: u64 = MIB * 1024;
    if bytes >= GIB {
        format!("{:.2} GiB", bytes as f64 / GIB as f64).replace('.', ",")
    } else if bytes >= MIB {
        format!("{:.1} MiB", bytes as f64 / MIB as f64).replace('.', ",")
    } else if bytes >= KIB {
        format!("{:.1} KiB", bytes as f64 / KIB as f64).replace('.', ",")
    } else {
        format!("{bytes} B")
    }
}

fn retry_iso_download(
    weak: slint::Weak<MainWindow>,
    attempts: &mut u32,
    downloaded: u64,
    reason: &str,
    download_state: &AtomicU8,
) -> Result<(), String> {
    if download_state.load(Ordering::Acquire) == DOWNLOAD_CANCELLED {
        return Err(DOWNLOAD_CANCELLED_MESSAGE.into());
    }
    const MAX_RETRIES: u32 = 12;
    log_event(format!(
        "WARNING etapa=descargar_iso reintento={} bytes={} motivo={reason}",
        *attempts + 1,
        downloaded
    ));
    if *attempts >= MAX_RETRIES {
        return Err(format!(
            "Descarga interrumpida tras {}. Se ha guardado el progreso; vuelve a iniciar la descarga para reanudarla. Último error: {reason}",
            human(downloaded)
        ));
    }
    *attempts += 1;
    let delay = (1u64 << (*attempts).min(4)).min(20);
    status(
        weak,
        format!(
            "Conexión interrumpida · reintentando {}/{} desde {} en {} s…",
            *attempts,
            MAX_RETRIES,
            human(downloaded),
            delay
        ),
    );
    let until = Instant::now() + Duration::from_secs(delay);
    while Instant::now() < until {
        if download_state.load(Ordering::Acquire) == DOWNLOAD_CANCELLED {
            return Err(DOWNLOAD_CANCELLED_MESSAGE.into());
        }
        thread::sleep(Duration::from_millis(200));
    }
    Ok(())
}

fn download_iso(
    iso: &Iso,
    weak: slint::Weak<MainWindow>,
    download_state: &AtomicU8,
) -> Result<DownloadedIso, String> {
    let dir = downloads_dir()?;
    download_iso_to(iso, weak, &dir, download_state)
}

/// Resultado de pulsar un botón de descarga.
enum DownloadOutcome {
    /// La ISO ya estaba en la carpeta de descargas: no se ha descargado ni releído.
    AlreadyPresent(PathBuf),
    Downloaded(DownloadedIso),
}

/// Descarga `iso`, salvo que ya esté en la carpeta de descargas: entonces se avisa y
/// se pasa al paso 02 sin releerla (eso lo hace «Verificar integridad de la ISO»).
/// `starting` se ejecuta justo antes de empezar a descargar.
fn download_or_reuse(
    iso: &Iso,
    weak: &slint::Weak<MainWindow>,
    download_state: &AtomicU8,
    starting: impl FnOnce(),
) -> Result<DownloadOutcome, String> {
    if let Some(path) = downloaded_copy(iso) {
        log_event(format!(
            "INFO etapa=descargar_iso ya_descargada=true descarga_omitida ruta={}",
            path.display()
        ));
        return Ok(DownloadOutcome::AlreadyPresent(path));
    }
    starting();
    download_iso(iso, weak.clone(), download_state).map(DownloadOutcome::Downloaded)
}

/// Deja la ISO lista para el paso 02 y devuelve el mensaje de estado del resultado.
fn show_download_outcome(
    weak: &slint::Weak<MainWindow>,
    state: &Arc<Mutex<State>>,
    iso: &Iso,
    outcome: DownloadOutcome,
) -> String {
    let (path, summary, downloaded_now) = match outcome {
        DownloadOutcome::AlreadyPresent(path) => (path, ISO_ALREADY_DOWNLOADED_MESSAGE, None),
        DownloadOutcome::Downloaded(DownloadedIso {
            path, reused: true, ..
        }) => (path, ISO_ALREADY_VERIFIED_MESSAGE, None),
        DownloadOutcome::Downloaded(DownloadedIso {
            path,
            reused: false,
            source,
        }) => (path, DOWNLOAD_COMPLETED_MESSAGE, Some(source)),
    };
    show_downloaded_iso(weak, state, iso, &path);
    ui(weak.clone(), move |w| {
        if let Some(source) = downloaded_now {
            // La descarga ha funcionado: ese servidor de la descarga directa está disponible.
            if let Some(source) = source {
                source.show_available(&w);
            }
            w.set_progress(1.0);
        } else {
            w.set_progress(0.0);
        }
    });
    format!("{summary} {}", next_step(state))
}

fn download_iso_to(
    iso: &Iso,
    weak: slint::Weak<MainWindow>,
    dir: &Path,
    download_state: &AtomicU8,
) -> Result<DownloadedIso, String> {
    let result = download_iso_to_inner(iso, weak, dir, download_state);
    if let Ok(downloaded) = &result {
        // Todas las salidas correctas han comprobado tamaño y MD5.
        remember_verified_iso(&downloaded.path, iso);
    }
    if download_state.load(Ordering::Acquire) == DOWNLOAD_CANCELLED
        || result
            .as_ref()
            .err()
            .is_some_and(|error| error == DOWNLOAD_CANCELLED_MESSAGE)
    {
        let part = dir.join(format!("{}.part", iso.name));
        let segments = dir.join(format!("{}.part-segments", iso.name));
        // Al cancelar la verificación de una ISO ya descargada no hay nada parcial
        // que borrar, y el mensaje no debe decir lo contrario.
        let discarded = match fs::remove_file(&part) {
            Ok(()) => {
                log_event(format!(
                    "INFO etapa=descargar_iso cancelada archivo_parcial_eliminado={}",
                    part.display()
                ));
                true
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
            Err(error) => return Err(file_error("eliminar descarga cancelada", &part, error)),
        };
        // Carpeta de fragmentos de versiones anteriores del descargador.
        if segments.exists() {
            fs::remove_dir_all(&segments)
                .map_err(|error| file_error("eliminar fragmentos cancelados", &segments, error))?;
        }
        let progress = segmented::state_path(&part);
        match fs::remove_file(&progress) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(file_error("eliminar progreso cancelado", &progress, error)),
        }
        return Err(if discarded {
            DOWNLOAD_DISCARDED_MESSAGE
        } else {
            DOWNLOAD_CANCELLED_MESSAGE
        }
        .into());
    }
    result
}

fn download_iso_to_inner(
    iso: &Iso,
    weak: slint::Weak<MainWindow>,
    dir: &Path,
    download_state: &AtomicU8,
) -> Result<DownloadedIso, String> {
    check_download_cancellation(download_state)?;
    fs::create_dir_all(dir).map_err(|e| file_error("crear carpeta de descarga", dir, e))?;
    let final_path = dir.join(&iso.name);
    log_event(format!(
        "INFO etapa=descargar_iso inicio nombre={} bytes={} destino={}",
        iso.name,
        iso.size,
        final_path.display()
    ));
    if final_path.exists()
        && verify_file(
            &final_path,
            iso,
            &weak,
            "Verificando la ISO ya descargada",
            Some(download_state),
        )?
    {
        commit_download(download_state)?;
        log_event(format!(
            "INFO etapa=descargar_iso archivo_existente_verificado ruta={}",
            final_path.display()
        ));
        return Ok(DownloadedIso {
            path: final_path,
            reused: true,
            source: None,
        });
    }
    let part = dir.join(format!("{}.part", iso.name));
    // Las ISO grandes con MD5 publicado se descargan por tramos desde todas las
    // fuentes disponibles; la descarga de una conexión queda como respaldo.
    if iso.md5.is_some() && iso.size >= PARALLEL_MIN_BYTES {
        status(weak.clone(), "Buscando servidores de descarga…");
        let sources = segmented::discover_sources(iso);
        check_download_cancellation(download_state)?;
        if sources.is_empty() {
            log_event("INFO etapa=descargar_iso sin_fuentes_con_rangos usar_una_conexion".into());
        } else {
            segmented::download_segmented(
                iso,
                &sources,
                &part,
                &weak,
                download_state,
                segmented::SegmentConfig::default(),
            )?;
            commit_download(download_state)?;
            if final_path.exists() {
                fs::remove_file(&final_path)
                    .map_err(|e| file_error("reemplazar ISO antigua", &final_path, e))?;
            }
            fs::rename(&part, &final_path)
                .map_err(|e| file_error("finalizar descarga", &final_path, e))?;
            log_event(format!(
                "INFO etapa=descargar_iso completada ruta={}",
                final_path.display()
            ));
            return Ok(DownloadedIso {
                path: final_path,
                reused: false,
                source: segmented::direct_source(&sources),
            });
        }
    }
    // La descarga de una conexión espera un `.part` continuo desde el principio.
    segmented::convert_to_contiguous(&part)?;
    let mut downloaded = fs::metadata(&part)
        .map(|metadata| metadata.len())
        .unwrap_or(0);
    if downloaded > iso.size {
        fs::remove_file(&part)
            .map_err(|e| file_error("descartar descarga parcial inválida", &part, e))?;
        downloaded = 0;
    }
    if fs_free_bytes(&dir)? < iso.size.saturating_sub(downloaded) {
        return Err(format!(
            "No hay espacio suficiente para descargar {}",
            human(iso.size.saturating_sub(downloaded))
        ));
    }
    let mut hash = md5::Context::new();
    let mut buffer = vec![0u8; 1024 * 1024];
    if downloaded > 0 {
        status(weak.clone(), "Verificando la descarga parcial…");
        let mut existing =
            File::open(&part).map_err(|e| file_error("abrir descarga parcial", &part, e))?;
        loop {
            check_download_cancellation(download_state)?;
            let len = existing
                .read(&mut buffer)
                .map_err(|e| file_error("leer descarga parcial", &part, e))?;
            if len == 0 {
                break;
            }
            hash.consume(&buffer[..len]);
        }
        log_event(format!(
            "INFO etapa=descargar_iso reanudar_desde_bytes={downloaded}"
        ));
    }
    if downloaded == iso.size {
        // El bucle anterior ya calculó el MD5 del archivo completo; no se vuelve a leer.
        let complete = std::mem::replace(&mut hash, md5::Context::new());
        let valid = iso.md5.as_ref().is_none_or(|expected| {
            format!("{:x}", complete.compute()).eq_ignore_ascii_case(expected)
        });
        if valid {
            commit_download(download_state)?;
            if final_path.exists() {
                fs::remove_file(&final_path)
                    .map_err(|e| file_error("reemplazar ISO antigua", &final_path, e))?;
            }
            fs::rename(&part, &final_path)
                .map_err(|e| file_error("finalizar descarga", &final_path, e))?;
            // Completada en una sesión anterior: no se sabe de qué servidor.
            return Ok(DownloadedIso {
                path: final_path,
                reused: false,
                source: None,
            });
        }
        fs::remove_file(&part)
            .map_err(|e| file_error("descartar descarga incorrecta", &part, e))?;
        downloaded = 0;
    }
    let mut initial_bytes = downloaded;
    let mut start = Instant::now();
    let mut last_update = Instant::now() - Duration::from_secs(2);
    let mut last_log = Instant::now();
    let mut attempts = 0;
    let mut used_source = None;
    while downloaded < iso.size {
        check_download_cancellation(download_state)?;
        status(weak.clone(), "Conectando con el servidor de descarga…");
        let direct_url = match resolve_direct_download(iso) {
            Ok((url, source)) => {
                used_source = Some(source);
                url
            }
            Err(error) => {
                retry_iso_download(
                    weak.clone(),
                    &mut attempts,
                    downloaded,
                    &error,
                    download_state,
                )?;
                continue;
            }
        };
        check_download_cancellation(download_state)?;
        // Un límite para toda la petición cortaría una ISO de varios GB aunque
        // siguiera llegando; solo limitamos la conexión y los periodos sin datos.
        let agent = ureq::builder()
            .timeout_connect(Duration::from_secs(10))
            .timeout_read(Duration::from_secs(10))
            .build();
        let mut request = agent
            .get(&direct_url)
            .set("User-Agent", "WinSlimUsbCreator/0.1");
        if downloaded > 0 {
            request = request.set("Range", &format!("bytes={downloaded}-"));
        }
        let response = match request.call() {
            Ok(response) => response,
            Err(error) => {
                let reason = http_error("descargar ISO", error);
                retry_iso_download(
                    weak.clone(),
                    &mut attempts,
                    downloaded,
                    &reason,
                    download_state,
                )?;
                continue;
            }
        };
        check_download_cancellation(download_state)?;
        log_event(format!(
            "INFO etapa=descargar_iso http={} url_final={} content_type={:?} content_length={:?}",
            response.status(),
            response.get_url().split('?').next().unwrap_or(""),
            response.header("Content-Type"),
            response.header("Content-Length")
        ));
        if response
            .header("Content-Type")
            .is_some_and(|value| value.to_ascii_lowercase().contains("text/html"))
        {
            retry_iso_download(
                weak.clone(),
                &mut attempts,
                downloaded,
                "El servidor devolvió una página HTML en vez de la ISO",
                download_state,
            )?;
            continue;
        }
        if downloaded > 0 && response.status() == 200 {
            log_event("WARNING etapa=descargar_iso servidor_ignoro_range reiniciando".into());
            downloaded = 0;
            hash = md5::Context::new();
            initial_bytes = 0;
            start = Instant::now();
        } else if downloaded > 0 {
            let expected = format!("bytes {downloaded}-");
            if response.status() != 206
                || !response
                    .header("Content-Range")
                    .is_some_and(|value| value.starts_with(&expected))
            {
                retry_iso_download(
                    weak.clone(),
                    &mut attempts,
                    downloaded,
                    "El servidor no confirmó la posición de reanudación de la ISO",
                    download_state,
                )?;
                continue;
            }
        } else if response.status() != 200 {
            retry_iso_download(
                weak.clone(),
                &mut attempts,
                downloaded,
                "Respuesta inesperada al iniciar la descarga",
                download_state,
            )?;
            continue;
        }
        if response
            .header("Content-Length")
            .and_then(|s| s.parse::<u64>().ok())
            .is_some_and(|n| n != iso.size.saturating_sub(downloaded))
        {
            retry_iso_download(
                weak.clone(),
                &mut attempts,
                downloaded,
                "El tamaño servido no coincide con el RSS",
                download_state,
            )?;
            continue;
        }
        let mut reader = response.into_reader();
        let mut file = if downloaded > 0 {
            OpenOptions::new()
                .append(true)
                .open(&part)
                .map_err(|e| file_error("reanudar descarga temporal", &part, e))?
        } else {
            File::create(&part).map_err(|e| file_error("crear descarga temporal", &part, e))?
        };
        let connection_start = downloaded;
        let mut interrupted = None;
        while downloaded < iso.size {
            if download_state.load(Ordering::Acquire) == DOWNLOAD_CANCELLED {
                interrupted = Some(DOWNLOAD_CANCELLED_MESSAGE.into());
                break;
            }
            let read_limit = buffer.len().min((iso.size - downloaded) as usize);
            let len = match reader.read(&mut buffer[..read_limit]) {
                Ok(0) => {
                    interrupted =
                        Some("El espejo cerró la conexión antes de completar la ISO".to_owned());
                    break;
                }
                Ok(len) => len,
                Err(error) => {
                    interrupted = Some(format!("{} (os error {:?})", error, error.raw_os_error()));
                    break;
                }
            };
            if download_state.load(Ordering::Acquire) == DOWNLOAD_CANCELLED {
                interrupted = Some(DOWNLOAD_CANCELLED_MESSAGE.into());
                break;
            }
            file.write_all(&buffer[..len])
                .map_err(|e| file_error("escribir descarga temporal", &part, e))?;
            hash.consume(&buffer[..len]);
            downloaded += len as u64;
            if last_log.elapsed() >= Duration::from_secs(10) {
                log_event(format!(
                    "DEBUG etapa=descargar_iso progreso_bytes={} esperado_bytes={}",
                    downloaded, iso.size
                ));
                last_log = Instant::now();
            }
            if last_update.elapsed() >= Duration::from_millis(250) {
                let speed = downloaded.saturating_sub(initial_bytes) as f64
                    / start.elapsed().as_secs_f64().max(0.1);
                let remaining =
                    (iso.size.saturating_sub(downloaded) as f64 / speed.max(1.0)) as u64;
                let message = format!(
                    "Descargando · {} / {} · {}/s · {} restantes",
                    human(downloaded),
                    human(iso.size),
                    human(speed as u64),
                    format_duration(remaining)
                );
                let fraction = (downloaded as f64 / iso.size as f64).clamp(0.0, 1.0) as f32;
                ui(weak.clone(), move |window| {
                    show_status(&window, message.into());
                    window.set_progress(fraction);
                });
                last_update = Instant::now();
            }
        }
        file.sync_all()
            .map_err(|e| file_error("guardar descarga", &part, e))?;
        drop(file);
        check_download_cancellation(download_state)?;
        // El límite de reintentos cuenta cortes seguidos sin avance, no todos los
        // cortes de una ISO de varios GB: si esta conexión recibió datos, se reinicia.
        if downloaded > connection_start {
            attempts = 0;
        }
        if let Some(reason) = interrupted {
            retry_iso_download(
                weak.clone(),
                &mut attempts,
                downloaded,
                &reason,
                download_state,
            )?;
        }
    }
    if downloaded != iso.size {
        return Err(format!(
            "Descarga incompleta: {} de {}",
            human(downloaded),
            human(iso.size)
        ));
    }
    if let Some(expected) = &iso.md5 {
        status(weak.clone(), "Verificando la integridad de la ISO…");
        let actual = format!("{:x}", hash.compute());
        if !actual.eq_ignore_ascii_case(expected) {
            log_event(format!(
                "ERROR etapa=verificar_iso md5_esperado={expected} md5_obtenido={actual}"
            ));
            // Un archivo completo con otro MD5 no se puede reanudar: conservarlo solo
            // obligaría al siguiente intento a leerlo entero antes de descartarlo.
            if let Err(error) = fs::remove_file(&part) {
                file_error("descartar descarga con MD5 incorrecto", &part, error);
            }
            return Err(MD5_MISMATCH_MESSAGE.into());
        }
    }
    commit_download(download_state)?;
    if final_path.exists() {
        fs::remove_file(&final_path)
            .map_err(|e| file_error("reemplazar ISO antigua", &final_path, e))?;
    }
    fs::rename(&part, &final_path).map_err(|e| file_error("finalizar descarga", &final_path, e))?;
    log_event(format!(
        "INFO etapa=descargar_iso completada bytes={} segundos={} ruta={}",
        downloaded,
        start.elapsed().as_secs(),
        final_path.display()
    ));
    Ok(DownloadedIso {
        path: final_path,
        reused: false,
        source: used_source,
    })
}

/// Enlace de la descarga de una conexión: el de Internet Archive comprobado para esta
/// ISO si responde o, si no (o la ISO no está allí), el espejo de SourceForge. Se
/// comprueba en cada intento: si solo se probara al fallar la descarga, un Internet
/// Archive caído agotaría los reintentos sin llegar a probar SourceForge.
fn resolve_direct_download(iso: &Iso) -> Result<(String, DirectSource), String> {
    let archive = match &iso.archive_url {
        Some(url) => {
            check_download_available_at(url, iso, ARCHIVE_CONNECT_TIMEOUT, ARCHIVE_READ_TIMEOUT)
                .map(|()| url.clone())
        }
        None => Err("La ISO no está publicada en Internet Archive".to_owned()),
    };
    match archive {
        Ok(url) => Ok((url, DirectSource::InternetArchive)),
        Err(error) if !iso.url.is_empty() => {
            log_event(format!(
                "WARNING etapa=resolver_enlace internet_archive_no_disponible={error} usar=sourceforge"
            ));
            resolve_download(iso).map(|url| (url, DirectSource::SourceForge))
        }
        Err(error) => Err(error),
    }
}

fn parse_mirror_choices(html: &str) -> Vec<String> {
    let Some(list) = html.split_once("<ul id=\"mirrorList\">") else {
        return Vec::new();
    };
    let Some((list, _)) = list.1.split_once("</ul>") else {
        return Vec::new();
    };
    let mut mirrors = Vec::new();
    for item in list.split("<li id=\"").skip(1) {
        let Some((name, _)) = item.split_once('"') else {
            continue;
        };
        if name != "autoselect"
            && !name.is_empty()
            && name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
            && !mirrors.iter().any(|known: &String| known.as_str() == name)
        {
            mirrors.push(name.to_owned());
        }
    }
    mirrors
}

fn available_mirrors(iso: &Iso) -> Result<Vec<String>, String> {
    let response = ureq::get("https://sourceforge.net/settings/mirror_choices")
        .query("projectname", "winslim11-isos")
        .query("filename", &iso.name)
        .set("User-Agent", "WinSlimUsbCreator/0.1")
        .timeout(Duration::from_secs(8))
        .call()
        .map_err(|error| http_error("consultar espejos", error))?;
    let mut html = String::new();
    response
        .into_reader()
        .take(256 * 1024)
        .read_to_string(&mut html)
        .map_err(|error| format!("No se pudo leer la lista de espejos: {error}"))?;
    Ok(parse_mirror_choices(&html))
}

fn resolve_download(iso: &Iso) -> Result<String, String> {
    log_event(format!("DEBUG etapa=resolver_enlace url={}", iso.url));
    let response = ureq::get(&iso.url)
        .set("User-Agent", "WinSlimUsbCreator/0.1")
        .timeout(Duration::from_secs(10))
        .call()
        .map_err(|e| http_error("resolver espejo", e))?;
    log_event(format!(
        "DEBUG etapa=resolver_enlace http={} url_final={} content_type={:?}",
        response.status(),
        response.get_url().split('?').next().unwrap_or(""),
        response.header("Content-Type")
    ));
    if !response
        .header("Content-Type")
        .is_some_and(|value| value.to_ascii_lowercase().contains("text/html"))
    {
        return Ok(response.get_url().to_owned());
    }
    let html = response.into_string().map_err(|e| e.to_string())?;
    let refresh = html
        .find("http-equiv=\"refresh\"")
        .ok_or("SourceForge no proporcionó un espejo de descarga")?;
    let rest = &html[refresh..];
    let start = rest.find("url=").ok_or("Enlace de espejo inválido")? + 4;
    let rest = &rest[start..];
    let end = rest.find('"').ok_or("Enlace de espejo incompleto")?;
    let url = rest[..end].replace("&amp;", "&");
    let expected = format!(
        "https://downloads.sourceforge.net/project/winslim11-isos/{}?",
        iso.name
    );
    if !url.starts_with(&expected) {
        log_event(format!(
            "ERROR etapa=resolver_enlace destino_inesperado={}",
            url.split('?').next().unwrap_or("")
        ));
        return Err("SourceForge devolvió un espejo inesperado".into());
    }
    log_event(format!(
        "INFO etapa=resolver_enlace espejo={}",
        url.split('?').next().unwrap_or("")
    ));
    Ok(url)
}

fn check_download_available(iso: &Iso) -> Result<(), String> {
    // La URL /download de SourceForge ya redirige al espejo. Resolverla con
    // otra petición duplicaba la espera y podía probar un espejo diferente.
    check_download_available_at(
        &iso.url,
        iso,
        AVAILABILITY_CONNECT_TIMEOUT,
        AVAILABILITY_READ_TIMEOUT,
    )
}

/// `url` sirve la ISO `iso`: pide el primer byte y comprueba tipo y tamaño.
fn check_download_available_at(
    url: &str,
    iso: &Iso,
    connect_timeout: Duration,
    read_timeout: Duration,
) -> Result<(), String> {
    if url.is_empty() {
        return Err("La ISO no está publicada en este servidor".into());
    }
    let response = ureq::builder()
        .timeout_connect(connect_timeout)
        .timeout_read(read_timeout)
        .build()
        .get(url)
        .set("User-Agent", "WinSlimUsbCreator/0.1")
        .set("Accept-Encoding", "identity")
        .set("Range", "bytes=0-0")
        .call()
        .map_err(|error| http_error("comprobar disponibilidad de ISO", error))?;
    if response
        .header("Content-Type")
        .is_some_and(|value| value.to_ascii_lowercase().contains("text/html"))
    {
        return Err("El servidor devolvió una página HTML en lugar de la ISO".into());
    }
    // Algunos espejos ignoran Range o responden sin Content-Length al usar
    // transferencia fragmentada. Eso no impide descargar: solo rechazamos el
    // tamaño cuando el espejo lo declara y contradice los metadatos del RSS.
    match response.status() {
        206 => {
            if let Some(total) = response
                .header("Content-Range")
                .and_then(|value| value.rsplit_once('/'))
                .and_then(|(_, total)| total.parse::<u64>().ok())
            {
                if total != iso.size {
                    return Err(
                        "El servidor devolvió un tamaño de ISO distinto al publicado".into(),
                    );
                }
            }
        }
        200 => {
            if let Some(length) = response
                .header("Content-Length")
                .and_then(|value| value.parse::<u64>().ok())
            {
                if length != iso.size {
                    return Err(
                        "El servidor devolvió un tamaño de ISO distinto al publicado".into(),
                    );
                }
            }
        }
        _ => return Err("El servidor no ofreció una descarga válida de la ISO".into()),
    }
    let mut reader = response.into_reader();
    let mut first_byte = [0u8; 1];
    if reader
        .read(&mut first_byte)
        .map_err(|error| format!("No se pudo leer la ISO: {error}"))?
        != 1
    {
        return Err("El servidor no entregó datos de la ISO".into());
    }
    Ok(())
}

/// Repite `check_download_available` antes de rendirse: SourceForge publica una
/// ISO recién subida en el RSS antes de servirla (su /download responde 404 un
/// rato) y a veces tarda en contestar, así que un único fallo no es concluyente.
fn confirm_download_available(iso: &Iso) -> Result<(), String> {
    let mut attempt = 1;
    loop {
        match check_download_available(iso) {
            Ok(()) => return Ok(()),
            Err(error) if attempt < AVAILABILITY_ATTEMPTS => {
                log_event(format!(
                    "WARNING etapa=comprobar_servidor intento={attempt} detalle={error}"
                ));
                attempt += 1;
                thread::sleep(AVAILABILITY_RETRY_DELAY);
            }
            Err(error) => return Err(error),
        }
    }
}

/// Comprueba a la vez la descarga directa (`direct_check`) y la descarga alternativa,
/// que el paso 01 muestra siempre por separado. Devuelve el resultado de la descarga
/// directa y los valores de sus indicadores.
fn check_servers(direct_check: impl FnOnce() -> DirectCheck) -> (DirectCheck, Availability) {
    thread::scope(|scope| {
        let alternative = scope.spawn(alternative_availability);
        let check = direct_check();
        match &check.found {
            Ok(found) => log_event(format!(
                "INFO etapa=comprobar_servidor iso_disponible=true servidor={} sourceforge={} iso={}",
                found.source.log_name(),
                check.sourceforge,
                found.iso.name
            )),
            Err(error) => log_event(format!(
                "WARNING etapa=comprobar_servidor iso_disponible=false detalle={error}"
            )),
        }
        let (sourceforge, archive) = check.ui_values();
        let availability = Availability {
            sourceforge,
            archive,
            alternative: alternative.join().unwrap_or(-1),
        };
        (check, availability)
    })
}

fn start_server_check(weak: slint::Weak<MainWindow>, running: Arc<AtomicBool>) {
    if running.swap(true, Ordering::AcqRel) {
        return;
    }
    thread::spawn(move || {
        // Se libera aunque el hilo falle; si no, no habría más comprobaciones.
        struct Release(Arc<AtomicBool>);
        impl Drop for Release {
            fn drop(&mut self) {
                self.0.store(false, Ordering::Release);
            }
        }
        let _release = Release(running);
        // Ambos estados se publican juntos: el paso 01 muestra «Conectando con los
        // servidores de descarga…» hasta tener los dos.
        let (_, availability) = check_servers(|| check_direct_download(&fetch_latest()));
        ui(weak, move |window| availability.show(&window));
    });
}

/// Comprueba tamaño y MD5 de una ISO. Leer varios GB tarda, así que muestra el
/// avance con `label` y, si se indica `cancel`, se detiene al cancelar la descarga.
fn verify_file(
    path: &Path,
    iso: &Iso,
    weak: &slint::Weak<MainWindow>,
    label: &str,
    cancel: Option<&AtomicU8>,
) -> Result<bool, String> {
    let length = fs::metadata(path)
        .map_err(|e| file_error("comprobar ISO", path, e))?
        .len();
    if length != iso.size {
        return Ok(false);
    }
    let Some(expected) = &iso.md5 else {
        return Ok(true);
    };
    status(weak.clone(), format!("{label}…"));
    let mut input = File::open(path).map_err(|e| file_error("abrir ISO", path, e))?;
    let mut hash = md5::Context::new();
    let mut buffer = vec![0u8; 1024 * 1024];
    let mut checked = 0u64;
    let mut last_update = Instant::now();
    loop {
        if let Some(cancel) = cancel {
            check_download_cancellation(cancel)?;
        }
        let len = input
            .read(&mut buffer)
            .map_err(|e| file_error("leer ISO", path, e))?;
        if len == 0 {
            break;
        }
        hash.consume(&buffer[..len]);
        checked += len as u64;
        if last_update.elapsed() >= Duration::from_millis(250) {
            let message = format!("{label} · {} / {}", human(checked), human(iso.size));
            let fraction = (checked as f64 / iso.size as f64).clamp(0.0, 1.0) as f32;
            ui(weak.clone(), move |window| {
                show_status(&window, message.into());
                window.set_progress(fraction);
            });
            last_update = Instant::now();
        }
    }
    // La barra vuelve a cero para la fase siguiente (descarga o copia al USB).
    ui(weak.clone(), |window| window.set_progress(0.0));
    Ok(format!("{:x}", hash.compute()).eq_ignore_ascii_case(expected))
}

/// Última ISO con MD5 ya comprobado: ruta, tamaño, fecha de modificación y MD5.
/// Preparar justo después de descargar (o repetir una preparación) no vuelve a
/// leer varios GB; la copia al USB comprueba de todos modos el MD5 de origen.
static VERIFIED_ISO: Mutex<Option<(PathBuf, u64, SystemTime, String)>> = Mutex::new(None);

fn file_stamp(path: &Path) -> Option<(u64, SystemTime)> {
    let metadata = fs::metadata(path).ok()?;
    Some((metadata.len(), metadata.modified().ok()?))
}

fn remember_verified_iso(path: &Path, iso: &Iso) {
    let (Some(md5), Some((size, modified))) = (&iso.md5, file_stamp(path)) else {
        return;
    };
    if size == iso.size {
        *VERIFIED_ISO.lock().unwrap_or_else(PoisonError::into_inner) =
            Some((path.to_path_buf(), size, modified, md5.clone()));
    }
}

fn iso_recently_verified(path: &Path, iso: &Iso) -> bool {
    let Some(md5) = &iso.md5 else {
        return false;
    };
    let stamp = file_stamp(path);
    VERIFIED_ISO
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
        .is_some_and(|(verified, size, modified, hash)| {
            verified == path
                && *size == iso.size
                && hash.eq_ignore_ascii_case(md5)
                && stamp == Some((*size, *modified))
        })
}

/// Comprueba la ISO antes de tocar el USB (antes de formatear nada).
fn verify_iso_for_usb(
    path: &Path,
    iso: &Iso,
    weak: &slint::Weak<MainWindow>,
) -> Result<(), String> {
    if iso_recently_verified(path, iso) {
        log_event(format!(
            "INFO etapa=verificar_iso verificacion_previa_reutilizada ruta={}",
            path.display()
        ));
        return Ok(());
    }
    if !verify_file(path, iso, weak, "Verificando la integridad de la ISO", None)? {
        // Solo las ISO en línea tienen MD5; en una ISO local solo puede fallar el tamaño.
        return Err(if iso.md5.is_some() {
            discard_corrupt_download(path)
        } else {
            "La ISO local ha cambiado de tamaño desde que se cargó. Vuelve a cargarla.".into()
        });
    }
    remember_verified_iso(path, iso);
    Ok(())
}

/// «Verificar integridad de la ISO»: relee entera la ISO descargada y compara su MD5
/// con el publicado. Si no coincide, la elimina y el paso 01 vuelve a ofrecer la descarga.
fn verify_downloaded_iso(
    iso: &Iso,
    path: &Path,
    weak: &slint::Weak<MainWindow>,
    state: &Arc<Mutex<State>>,
    cancel: &AtomicU8,
) -> Result<String, String> {
    log_event(format!(
        "INFO etapa=verificar_iso_descargada inicio ruta={}",
        path.display()
    ));
    if !path.is_file() {
        forget_downloaded_iso(weak, state);
        return Err(
            "La ISO descargada ya no está en la carpeta de descargas. Descárgala de nuevo.".into(),
        );
    }
    match verify_file(
        path,
        iso,
        weak,
        "Verificando la integridad de la ISO",
        Some(cancel),
    ) {
        // Sin MD5 publicado, verify_file solo puede comprobar el tamaño.
        Ok(true) if iso.md5.is_none() => Ok(
            "La ISO tiene el tamaño correcto. SourceForge no publica su suma MD5, por lo que no se puede comprobar su contenido."
                .into(),
        ),
        Ok(true) => {
            remember_verified_iso(path, iso);
            log_event(format!(
                "INFO etapa=verificar_iso_descargada correcta ruta={}",
                path.display()
            ));
            ui(weak.clone(), |w| {
                w.set_iso_verified(true);
                w.set_progress(1.0);
            });
            Ok(format!("{ISO_VERIFIED_MESSAGE} {}", next_step(state)))
        }
        Ok(false) => {
            let message = discard_corrupt_download(path);
            forget_downloaded_iso(weak, state);
            Err(message)
        }
        Err(error) if is_cancellation(&error) => {
            log_event("INFO etapa=verificar_iso_descargada cancelada".into());
            ui(weak.clone(), |w| w.set_progress(0.0));
            Ok(VERIFICATION_CANCELLED_MESSAGE.into())
        }
        Err(error) => Err(error),
    }
}

fn format_duration(seconds: u64) -> String {
    if seconds >= 3600 {
        format!("{} h {} min", seconds / 3600, seconds % 3600 / 60)
    } else {
        format!("{} min {} s", seconds / 60, seconds % 60)
    }
}

/// Lo que pide el usuario en el paso 03 (`request-prepare` de la interfaz).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PrepareMode {
    /// Instalar Ventoy si no está; si está, solo copiar la ISO.
    Default,
    /// Formatear y preparar de nuevo.
    Reinstall,
    /// Actualizar o reparar el Ventoy del USB (sin borrar datos ni copiar ISO).
    UpdateOnly,
}

impl PrepareMode {
    fn from_ui(value: i32) -> Self {
        match value {
            1 => Self::Reinstall,
            2 => Self::UpdateOnly,
            _ => Self::Default,
        }
    }

    fn ui_value(self) -> i32 {
        match self {
            Self::Default => 0,
            Self::Reinstall => 1,
            Self::UpdateOnly => 2,
        }
    }

    fn copies_iso(self) -> bool {
        self != Self::UpdateOnly
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UsbAction {
    CopyExisting,
    UpdateOnly,
    InstallFresh,
    Reinstall,
}

impl UsbAction {
    /// Conserva las particiones y archivos del USB.
    fn keeps_data(self) -> bool {
        matches!(self, Self::CopyExisting | Self::UpdateOnly)
    }
}

fn usb_action(
    ventoy_expected: bool,
    ventoy_found: bool,
    mode: PrepareMode,
) -> Result<UsbAction, String> {
    if ventoy_expected && !ventoy_found {
        return Err("Ventoy ya no se detecta en el USB. No se ha formateado; actualiza la lista y vuelve a seleccionarlo.".into());
    }
    if !ventoy_expected && ventoy_found {
        return Err("El USB cambió desde la selección: ahora se detecta Ventoy. No se ha formateado; actualiza la lista y confirma de nuevo.".into());
    }
    match mode {
        PrepareMode::Default if ventoy_found => Ok(UsbAction::CopyExisting),
        PrepareMode::Default => Ok(UsbAction::InstallFresh),
        PrepareMode::Reinstall if ventoy_found => Ok(UsbAction::Reinstall),
        PrepareMode::Reinstall => {
            Err("No se puede reinstalar Ventoy porque ya no está presente en el USB.".into())
        }
        PrepareMode::UpdateOnly if ventoy_found => Ok(UsbAction::UpdateOnly),
        PrepareMode::UpdateOnly => Err(
            "No se puede actualizar ni reparar Ventoy porque ya no está presente en el USB.".into(),
        ),
    }
}

/// Versión de Ventoy incluida en `vendor/ventoy-<versión>-winslim-*`.
const BUNDLED_VENTOY_VERSION: &str = "1.1.19";
/// Revisión de las modificaciones de WinSlim sobre esa versión: la línea
/// `#WinSlim-Revision: N` que `ventoy-winslim/patches/grub-cfg.patch` añade
/// a `/grub/grub.cfg` de VTOYEFI. Se incrementa cuando cambian los archivos de
/// arranque del paquete sin cambiar la versión de Ventoy, para que la
/// aplicación ofrezca actualizar los USB ya preparados.
const WINSLIM_VENTOY_REVISION: u32 = 2;

/// Ventoy instalado en un USB, según su `/grub/grub.cfg` de VTOYEFI.
#[derive(Clone, Debug, PartialEq, Eq)]
struct InstalledVentoy {
    version: String,
    /// `None`: Ventoy oficial, sin las modificaciones de WinSlim.
    winslim_revision: Option<u32>,
}

impl InstalledVentoy {
    fn label(&self) -> String {
        match self.winslim_revision {
            Some(revision) => format!("{} WinSlim (rev. {revision})", self.version),
            None => format!("{} oficial", self.version),
        }
    }
}

/// El Ventoy que instala la aplicación.
fn bundled_ventoy() -> InstalledVentoy {
    InstalledVentoy {
        version: BUNDLED_VENTOY_VERSION.into(),
        winslim_revision: Some(WINSLIM_VENTOY_REVISION),
    }
}

fn parse_installed_ventoy(grub_cfg: &str) -> Option<InstalledVentoy> {
    let mut version = None;
    let mut winslim_revision = None;
    for line in grub_cfg.lines().map(str::trim) {
        if let Some(value) = line.strip_prefix("set VENTOY_VERSION=") {
            version.get_or_insert_with(|| value.trim_matches('"').to_owned());
        } else if let Some(value) = line.strip_prefix("#WinSlim-Revision:") {
            winslim_revision = value.trim().parse().ok();
        }
    }
    version
        .filter(|version| {
            !version.is_empty() && version.chars().all(|ch| ch.is_ascii_digit() || ch == '.')
        })
        .map(|version| InstalledVentoy {
            version,
            winslim_revision,
        })
}

fn compare_versions(a: &str, b: &str) -> std::cmp::Ordering {
    let numbers = |text: &str| -> Vec<u64> {
        text.split('.')
            .map(|part| part.parse().unwrap_or(0))
            .collect()
    };
    let (mut a, mut b) = (numbers(a), numbers(b));
    let len = a.len().max(b.len());
    a.resize(len, 0);
    b.resize(len, 0);
    a.cmp(&b)
}

/// Qué se puede ofrecer para el Ventoy de un USB.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum VentoyUpdate {
    /// Ya tiene esta versión con las modificaciones de WinSlim al día.
    UpToDate,
    /// Tiene una versión anterior, o la misma sin las modificaciones al día.
    Available,
    /// Tiene una versión más reciente que la incluida: no se ofrece volver atrás.
    Newer,
    /// No se pudo leer su versión.
    Unknown,
}

impl VentoyUpdate {
    /// Valores de `ventoy-state` (`0` es «comprobando»).
    fn ui_value(self) -> i32 {
        match self {
            Self::UpToDate => 1,
            Self::Available => 2,
            Self::Newer => 3,
            Self::Unknown => 4,
        }
    }
}

fn ventoy_update(installed: Option<&InstalledVentoy>) -> VentoyUpdate {
    let Some(installed) = installed else {
        return VentoyUpdate::Unknown;
    };
    match compare_versions(&installed.version, BUNDLED_VENTOY_VERSION) {
        std::cmp::Ordering::Less => VentoyUpdate::Available,
        std::cmp::Ordering::Greater => VentoyUpdate::Newer,
        std::cmp::Ordering::Equal
            if installed.winslim_revision.unwrap_or(0) < WINSLIM_VENTOY_REVISION =>
        {
            VentoyUpdate::Available
        }
        std::cmp::Ordering::Equal => VentoyUpdate::UpToDate,
    }
}

/// Texto del paso 02 para un USB con Ventoy.
fn ventoy_status_text(installed: Option<&InstalledVentoy>) -> String {
    let Some(found) = installed else {
        return "Ventoy detectado (versión desconocida): puedes copiar la ISO sin borrar, repararlo con la llave inglesa de arriba o formatear de nuevo".into();
    };
    let name = format!("Ventoy {}", found.label());
    match ventoy_update(installed) {
        VentoyUpdate::Available => format!(
            "{name} detectado · disponible {}: actualízalo con la llave inglesa de arriba sin borrar tus archivos",
            bundled_ventoy().label()
        ),
        VentoyUpdate::UpToDate => {
            format!("{name} detectado y al día: puedes copiar la ISO sin borrar o formatear de nuevo")
        }
        VentoyUpdate::Newer | VentoyUpdate::Unknown => format!(
            "{name} detectado: puedes copiar la ISO sin borrar o formatear de nuevo"
        ),
    }
}

/// Lee en segundo plano la versión de Ventoy del USB `number` (en Linux puede
/// tener que montar VTOYEFI) y, si sigue seleccionado, la muestra en el paso 02
/// y en el panel de Ventoy (llave inglesa de la cabecera).
fn check_installed_ventoy(weak: &slint::Weak<MainWindow>, state: &Arc<Mutex<State>>, number: u32) {
    let Some(disk) = lock_state(state)
        .disks
        .iter()
        .find(|disk| disk.number == number)
        .cloned()
    else {
        return;
    };
    let weak = weak.clone();
    let state = state.clone();
    thread::spawn(move || {
        let installed = read_ventoy_grub_cfg(&disk).and_then(|text| parse_installed_ventoy(&text));
        let update = ventoy_update(installed.as_ref());
        log_event(format!(
            "INFO etapa=version_ventoy disco={number} instalado={installed:?} actualizacion={update:?}"
        ));
        let status = ventoy_status_text(installed.as_ref());
        if lock_state(&state).selected != Some(number) {
            return;
        }
        ui(weak, move |w| {
            if w.get_selected_disk() != number as i32 || !w.get_reuse_ventoy() {
                return;
            }
            w.set_ventoy_status(status.into());
            w.set_ventoy_installed(
                installed
                    .map_or("Desconocida".into(), |found| found.label())
                    .into(),
            );
            w.set_ventoy_state(update.ui_value());
        });
    });
}

/// Carpeta del tema de arranque de WinSlim en la partición de datos de Ventoy.
const WINSLIM_THEME_DIR: &str = "/ventoy/winslim-theme";
/// Archivos del tema (`assets/ventoy-theme`, generado por
/// `ventoy-winslim/theme/build-theme.py`); `build.rs` crea la lista.
const WINSLIM_THEME_FILES: &[(&str, &[u8])] =
    include!(concat!(env!("OUT_DIR"), "/ventoy_theme.rs"));
/// Bloque `theme` de ventoy.json que acompaña a esos archivos.
const WINSLIM_THEME_JSON: &str = include_str!("../assets/ventoy-theme/theme.json");
/// Plugin `menu_class` de Ventoy: las ISO cuyo nombre contiene la clave usan el
/// icono `icons/winslim.png` del tema.
const WINSLIM_MENU_CLASS_KEY: &str = "WinSlim";
const WINSLIM_MENU_CLASS: &str = "winslim";

/// El tema configurado es el de WinSlim (de esta versión o de una anterior,
/// que usaba `/ventoy/winslim-theme/theme.txt`) o no hay ninguno.
fn theme_is_winslim(theme: &serde_json::Map<String, serde_json::Value>) -> bool {
    let ours = |value: &serde_json::Value| {
        value
            .as_str()
            .is_some_and(|path| path.starts_with(&format!("{WINSLIM_THEME_DIR}/")))
    };
    match theme.get("file") {
        None | Some(serde_json::Value::Null) => true,
        Some(serde_json::Value::Array(files)) => !files.is_empty() && files.iter().all(ours),
        Some(file) => ours(file),
    }
}

fn winslim_ventoy_config(existing: Option<&[u8]>) -> Result<Option<Vec<u8>>, String> {
    let mut config: serde_json::Value = if let Some(bytes) = existing {
        serde_json::from_slice(bytes)
            .map_err(|error| format!("La configuración de Ventoy no es JSON válido: {error}"))?
    } else {
        serde_json::json!({
            "control": [
                {"VTOY_DEFAULT_MENU_MODE": "0"},
                {"VTOY_FILT_DOT_UNDERSCORE_FILE": "1"},
                {"VTOY_MENU_LANGUAGE": "es_ES"}
            ]
        })
    };
    let settings = config
        .as_object_mut()
        .ok_or("La configuración de Ventoy debe ser un objeto JSON")?;
    if let Some(theme) = settings.get("theme") {
        if !theme.as_object().is_some_and(theme_is_winslim) {
            return Ok(None);
        }
    }
    let controls = settings
        .entry("control")
        .or_insert_with(|| serde_json::json!([]))
        .as_array_mut()
        .ok_or("El campo control de Ventoy debe ser una lista JSON")?;
    let language_found = controls.iter().any(|control| {
        control
            .as_object()
            .is_some_and(|object| object.contains_key("VTOY_MENU_LANGUAGE"))
    });
    if !language_found {
        controls.push(serde_json::json!({"VTOY_MENU_LANGUAGE": "es_ES"}));
    }
    let theme: serde_json::Value = serde_json::from_str(WINSLIM_THEME_JSON)
        .map_err(|error| format!("El tema de WinSlim incluido no es JSON válido: {error}"))?;
    settings.insert("theme".into(), theme);
    let class = serde_json::json!({"key": WINSLIM_MENU_CLASS_KEY, "class": WINSLIM_MENU_CLASS});
    match settings
        .entry("menu_class")
        .or_insert_with(|| serde_json::json!([]))
    {
        serde_json::Value::Array(classes) => {
            let present = classes.iter().any(|entry| {
                entry.get("key").and_then(serde_json::Value::as_str) == Some(WINSLIM_MENU_CLASS_KEY)
            });
            if !present {
                classes.push(class);
            }
        }
        // Un menu_class con otro formato es del usuario: se respeta.
        _ => {}
    }
    serde_json::to_vec_pretty(&config)
        .map(Some)
        .map_err(|error| format!("No se pudo serializar la configuración de Ventoy: {error}"))
}

fn install_winslim_ventoy_theme(root: &Path) -> Result<bool, String> {
    let config_dir = root.join("ventoy");
    let config_path = config_dir.join("ventoy.json");
    let existing = if config_path.exists() {
        Some(
            fs::read(&config_path)
                .map_err(|error| file_error("leer Ventoy", &config_path, error))?,
        )
    } else {
        None
    };
    let Some(config_bytes) = winslim_ventoy_config(existing.as_deref())? else {
        return Ok(false);
    };

    let theme_dir = theme_dir_on_usb(root);
    let mut written = Vec::with_capacity(WINSLIM_THEME_FILES.len());
    for (name, contents) in WINSLIM_THEME_FILES {
        let path = name
            .split('/')
            .fold(theme_dir.clone(), |path, part| path.join(part));
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|error| file_error("crear tema", parent, error))?;
        }
        fs::write(&path, contents).map_err(|error| file_error("guardar tema", &path, error))?;
        written.push(path);
    }

    // Sustituir el JSON solo cuando todos los archivos del tema estén presentes.
    let pending = config_dir.join(format!("ventoy.json.winslim-{}.tmp", std::process::id()));
    let result = (|| -> Result<(), String> {
        let mut file = File::create(&pending)
            .map_err(|error| file_error("crear configuración temporal", &pending, error))?;
        file.write_all(&config_bytes)
            .map_err(|error| file_error("escribir configuración temporal", &pending, error))?;
        file.sync_all()
            .map_err(|error| file_error("sincronizar configuración temporal", &pending, error))?;
        drop(file);
        publish_config(&pending, &config_path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&pending);
        return result.map(|_| true);
    }
    // Con el JSON ya apuntando al tema nuevo, se borran los archivos de temas
    // anteriores (p. ej. background.png o theme.txt de versiones previas).
    remove_stale_theme_files(&theme_dir, &written);
    Ok(true)
}

fn theme_dir_on_usb(root: &Path) -> PathBuf {
    WINSLIM_THEME_DIR
        .trim_start_matches('/')
        .split('/')
        .fold(root.to_path_buf(), |path, part| path.join(part))
}

/// Borra lo que haya en la carpeta del tema y no sea `keep`. Los errores se
/// ignoran: un archivo sobrante no afecta al tema.
fn remove_stale_theme_files(dir: &Path, keep: &[PathBuf]) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let is_dir = entry.file_type().is_ok_and(|kind| kind.is_dir());
        if is_dir {
            remove_stale_theme_files(&path, keep);
            // Solo se borra si quedó vacía.
            let _ = fs::remove_dir(&path);
        } else if !keep.contains(&path) {
            log_event(format!(
                "INFO etapa=configurar_ventoy tema_obsoleto_borrado={}",
                path.display()
            ));
            let _ = fs::remove_file(&path);
        }
    }
}

fn unused_iso_path(root: &Path, name: &str) -> PathBuf {
    let original = root.join(name);
    if !original.exists() {
        return original;
    }
    let stem = name
        .strip_suffix(".iso")
        .or_else(|| name.strip_suffix(".ISO"))
        .unwrap_or(name);
    for number in 2.. {
        let candidate = root.join(format!("{stem} ({number}).iso"));
        if !candidate.exists() {
            return candidate;
        }
    }
    unreachable!()
}

// Prefijo de la copia temporal de la ISO en el USB, común a ambas plataformas.
const USB_COPY_PREFIX: &str = ".winslim-copy-";

fn usb_copy_temp_path(root: &Path) -> Result<PathBuf, String> {
    let nanos = SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_nanos();
    Ok(root.join(format!(
        "{USB_COPY_PREFIX}{}-{nanos}.part",
        std::process::id()
    )))
}

/// Borra copias temporales que quedaron en el USB al cerrar la aplicación o
/// desconectar la unidad en mitad de una copia; pueden ocupar una ISO entera.
fn remove_stale_usb_copies(root: &Path) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !name.starts_with(USB_COPY_PREFIX)
            || !name.ends_with(".part")
            || !entry.file_type().is_ok_and(|kind| kind.is_file())
        {
            continue;
        }
        let path = entry.path();
        match fs::remove_file(&path) {
            Ok(()) => log_event(format!(
                "INFO etapa=limpiar_usb copia_temporal_eliminada={}",
                path.display()
            )),
            Err(error) => log_event(format!(
                "WARNING etapa=limpiar_usb ruta={} detalle={error}",
                path.display()
            )),
        }
    }
}

fn copy_with_progress(
    from: &Path,
    to: &Path,
    iso: &Iso,
    weak: slint::Weak<MainWindow>,
) -> Result<(), String> {
    let total = iso.size;
    copy_and_verify(from, to, total, iso.md5.as_deref(), |copied, verifying| {
        // «Verificando la copia» distingue esta lectura del USB de la verificación de
        // la ISO de origen («Verificando la integridad de la ISO»).
        let label = if verifying {
            "Verificando la copia en el USB"
        } else {
            "Copiando la ISO al USB"
        };
        let message = format!("{} · {} / {}", label, human(copied), human(total));
        let fraction = (copied as f64 / total as f64).clamp(0.0, 1.0) as f32;
        ui(weak.clone(), move |window| {
            show_status(&window, message.into());
            window.set_progress(fraction);
        });
    })
}

const CHUNK_SIZE: usize = 8 * 1024 * 1024;
// Alineación válida para leer sin caché en sectores de 512 B y de 4 KiB.
const UNCACHED_ALIGNMENT: usize = 4096;

/// Calcula el MD5 de la copia escrita en el USB. Con `uncached`, la lectura
/// evita la caché del sistema (ver `open_uncached` en cada plataforma).
fn read_back_md5(
    path: &Path,
    uncached: bool,
    progress: &mut impl FnMut(u64),
) -> std::io::Result<(u64, md5::Digest)> {
    let mut file = if uncached {
        open_uncached(path)?
    } else {
        File::open(path)?
    };
    let length = file.metadata()?.len();
    let mut storage = vec![0u8; CHUNK_SIZE + UNCACHED_ALIGNMENT];
    let offset = storage
        .as_ptr()
        .align_offset(UNCACHED_ALIGNMENT)
        .min(UNCACHED_ALIGNMENT);
    let buffer = &mut storage[offset..offset + CHUNK_SIZE];
    let mut hash = md5::Context::new();
    let mut total = 0u64;
    // Se detiene al alcanzar el tamaño del archivo: sin caché, una lectura más
    // tras el último bloque parcial partiría de una posición no alineada.
    while total < length {
        let len = file.read(buffer)?;
        if len == 0 {
            break;
        }
        hash.consume(&buffer[..len]);
        total += len as u64;
        progress(total);
    }
    Ok((total, hash.compute()))
}

/// Copia `from` en `to` y lo verifica releyendo el destino. Con `expected_md5`,
/// el MD5 calculado al leer el origen también debe coincidir con el publicado.
fn copy_and_verify(
    from: &Path,
    to: &Path,
    total: u64,
    expected_md5: Option<&str>,
    mut progress: impl FnMut(u64, bool),
) -> Result<(), String> {
    let mut target = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(to)
        .map_err(|e| file_error("crear copia temporal USB", to, e))?;
    // Dos bloques reutilizables permiten leer la ISO mientras el USB escribe.
    let (free_tx, free_rx) = mpsc::sync_channel::<Vec<u8>>(2);
    let (filled_tx, filled_rx) = mpsc::sync_channel::<Result<(Vec<u8>, usize), String>>(2);
    for _ in 0..2 {
        free_tx
            .send(vec![0u8; CHUNK_SIZE])
            .map_err(|e| e.to_string())?;
    }
    let mut copied = 0u64;
    let mut last_update = Instant::now() - Duration::from_secs(2);
    let started = Instant::now();
    let source_hash = thread::scope(|scope| {
        let reader = scope.spawn(move || -> Result<(u64, md5::Digest), String> {
            let mut source = File::open(from).map_err(|e| file_error("abrir ISO", from, e))?;
            let mut hash = md5::Context::new();
            let mut read_bytes = 0u64;
            while let Ok(mut buffer) = free_rx.recv() {
                let len = match source.read(&mut buffer) {
                    Ok(len) => len,
                    Err(e) => {
                        let message = file_error("leer ISO", from, e);
                        let _ = filled_tx.send(Err(message.clone()));
                        return Err(message);
                    }
                };
                if len == 0 {
                    break;
                }
                hash.consume(&buffer[..len]);
                read_bytes += len as u64;
                if filled_tx.send(Ok((buffer, len))).is_err() {
                    return Err("Se interrumpió la escritura de la ISO".into());
                }
            }
            Ok((read_bytes, hash.compute()))
        });
        let mut write_result = Ok(());
        for chunk in filled_rx.iter() {
            let (buffer, len) = match chunk {
                Ok(chunk) => chunk,
                Err(e) => {
                    write_result = Err(e);
                    break;
                }
            };
            if let Err(e) = target.write_all(&buffer[..len]) {
                write_result = Err(file_error("escribir ISO en USB", to, e));
                break;
            }
            copied += len as u64;
            if last_update.elapsed() >= Duration::from_millis(250) {
                progress(copied, false);
                last_update = Instant::now();
            }
            // El lector puede haber alcanzado EOF y cerrado este canal mientras
            // el escritor terminaba el último bloque. Su resultado se comprueba abajo.
            let _ = free_tx.send(buffer);
        }
        drop(filled_rx);
        drop(free_tx);
        let source_result = reader
            .join()
            .map_err(|_| "Falló el proceso de lectura de la ISO".to_string())?;
        write_result?;
        source_result
    })?;
    target
        .sync_all()
        .map_err(|e| file_error("sincronizar copia USB", to, e))?;
    drop(target);
    if copied != total || source_hash.0 != total {
        return Err("La copia al USB quedó incompleta".into());
    }
    if let Some(expected) = expected_md5 {
        let actual = format!("{:x}", source_hash.1);
        if !actual.eq_ignore_ascii_case(expected) {
            log_event(format!(
                "ERROR etapa=copiar_iso md5_origen_esperado={expected} md5_origen_leido={actual}"
            ));
            let mut verified = VERIFIED_ISO.lock().unwrap_or_else(PoisonError::into_inner);
            if verified.as_ref().is_some_and(|(path, ..)| path == from) {
                *verified = None;
            }
            drop(verified);
            return Err(
                "La ISO de origen cambió o está dañada (MD5 distinto). Descárgala de nuevo.".into(),
            );
        }
    }
    log_event(format!(
        "INFO etapa=copiar_iso bytes={} segundos={}",
        copied,
        started.elapsed().as_secs()
    ));
    progress(0, true);
    let mut report = |verified: u64| {
        if last_update.elapsed() >= Duration::from_millis(250) {
            progress(verified, true);
            last_update = Instant::now();
        }
    };
    // Se lee del USB sin la caché del sistema: si no, casi toda la ISO recién
    // escrita saldría de la RAM y un pendrive defectuoso o de capacidad falsa
    // pasaría la verificación.
    let (verified, digest) = match read_back_md5(to, true, &mut report) {
        Ok(result) => result,
        // Windows exige alineación de sector al leer sin caché; si la unidad la
        // rechaza, se repite con lectura normal para no bloquear la preparación.
        Err(error) if error.kind() == std::io::ErrorKind::InvalidInput => {
            log_event(format!(
                "WARNING etapa=verificar_copia_iso lectura_sin_cache_no_disponible detalle={error}"
            ));
            read_back_md5(to, false, &mut report)
                .map_err(|e| file_error("verificar copia USB", to, e))?
        }
        Err(error) => return Err(file_error("verificar copia USB", to, error)),
    };
    if verified != total || digest != source_hash.1 {
        return Err(
            "La verificación de la ISO en el USB falló; vuelve a preparar la unidad".into(),
        );
    }
    log_event(format!(
        "INFO etapa=verificar_copia_iso bytes={} segundos={}",
        verified,
        started.elapsed().as_secs()
    ));
    progress(total, true);
    Ok(())
}

fn main() -> Result<(), slint::PlatformError> {
    // Se conserva el gestor por defecto para seguir viendo el pánico en la consola de depuración.
    let default_panic_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        log_event(format!("ERROR panic={info}"));
        default_panic_hook(info);
    }));
    log_event(format!(
        "INFO evento=inicio version={} sistema={} arquitectura={}",
        env!("CARGO_PKG_VERSION"),
        os_version(),
        std::env::consts::ARCH
    ));
    let window = MainWindow::new()?;
    size_initial_window(&window);
    window.set_restart_instructions(restart_instructions().into());
    window.set_ventoy_bundled(bundled_ventoy().label().into());
    // En Windows, softbuffer puede reutilizar su caché de daños aunque el área
    // cliente se haya vaciado al minimizar. Invalidar el fondo obliga a Slint
    // a pintar de nuevo toda la ventana al restaurarla o maximizarla.
    #[cfg(target_os = "windows")]
    {
        let weak = window.as_weak();
        let redraw_pending = Rc::new(Cell::new(false));
        window.window().on_winit_window_event(move |_, event| {
            let needs_full_redraw = match event {
                WindowEvent::Focused(true) | WindowEvent::Occluded(false) => true,
                WindowEvent::Resized(size) => size.width > 0 && size.height > 0,
                _ => false,
            };
            if needs_full_redraw && !redraw_pending.replace(true) {
                let weak = weak.clone();
                let redraw_pending = redraw_pending.clone();
                Timer::single_shot(Duration::ZERO, move || {
                    redraw_pending.set(false);
                    if let Some(window) = weak.upgrade() {
                        window.set_redraw_flip(!window.get_redraw_flip());
                        window.window().request_redraw();
                    }
                });
            }
            EventResult::Propagate
        });
    }
    let state = Arc::new(Mutex::new(State::default()));
    let download_state = Arc::new(AtomicU8::new(DOWNLOAD_IDLE));
    // Misma máquina de estados que la descarga, para cancelar «Verificar integridad».
    let verify_state = Arc::new(AtomicU8::new(DOWNLOAD_IDLE));

    {
        let weak = window.as_weak();
        thread::spawn(move || {
            let detected = firmware_security_status();
            log_event(format!(
                "INFO etapa=seguridad_firmware tpm={:?} secure_boot={:?}",
                detected.tpm, detected.secure_boot
            ));
            ui(weak, move |window| {
                window.set_tpm_status(detected.tpm.ui_value());
                window.set_secure_boot_status(detected.secure_boot.ui_value());
            });
        });
    }

    {
        let weak = window.as_weak();
        let download_state = download_state.clone();
        window.on_cancel_download(move || {
            if download_state
                .compare_exchange(
                    DOWNLOAD_RUNNING,
                    DOWNLOAD_CANCELLED,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                )
                .is_ok()
            {
                if let Some(window) = weak.upgrade() {
                    window.set_download_cancelling(true);
                    // El mensaje final indica si había un archivo parcial que eliminar.
                    show_status(&window, "Cancelando la descarga…".into());
                }
            }
        });
    }

    {
        let weak = window.as_weak();
        let verify_state = verify_state.clone();
        window.on_cancel_verification(move || {
            if verify_state
                .compare_exchange(
                    DOWNLOAD_RUNNING,
                    DOWNLOAD_CANCELLED,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                )
                .is_ok()
            {
                if let Some(window) = weak.upgrade() {
                    window.set_verification_cancelling(true);
                    show_status(&window, "Cancelando la verificación…".into());
                }
            }
        });
    }

    {
        let weak = window.as_weak();
        window.on_close_success(move || {
            if let Some(window) = weak.upgrade() {
                window.set_success_visible(false);
            }
        });
    }
    window.on_close_app(|| {
        let _ = slint::quit_event_loop();
    });
    // Cerrar durante una descarga o la preparación del USB la interrumpe a medias:
    // se pide confirmación en vez de cerrar directamente.
    {
        let weak = window.as_weak();
        window.window().on_close_requested(move || {
            let Some(window) = weak.upgrade() else {
                return slint::CloseRequestResponse::HideWindow;
            };
            if window.get_download_active() || window.get_preparing() {
                window.set_close_confirm_visible(true);
                slint::CloseRequestResponse::KeepWindowShown
            } else {
                slint::CloseRequestResponse::HideWindow
            }
        });
    }
    window.on_confirm_close(|| {
        log_event("WARNING evento=cierre_confirmado_con_operacion_en_curso".into());
        let _ = slint::quit_event_loop();
    });
    {
        let weak = window.as_weak();
        window.on_cancel_close(move || {
            if let Some(window) = weak.upgrade() {
                window.set_close_confirm_visible(false);
            }
        });
    }
    {
        let weak = window.as_weak();
        window.on_restart_to_usb(move || {
            if let Some(window) = weak.upgrade() {
                if window.get_restart_pending() {
                    return;
                }
                window.set_restart_pending(true);
                window.set_restart_message("Reiniciando hacia las opciones de inicio…".into());
            }
            let weak = weak.clone();
            thread::spawn(move || {
                let error = match restart_to_usb() {
                    Ok(()) => return,
                    Err(error) => error,
                };
                log_event(format!("ERROR etapa=reiniciar_usb detalle={error}"));
                ui(weak, move |window| {
                    window.set_restart_pending(false);
                    window.set_restart_message(error.into());
                });
            });
        });
    }
    // «Ir a la BIOS» de la guía para desactivar Secure Boot. Con una operación en curso
    // (descarga, verificación o preparación del USB) el botón está desactivado: el
    // reinicio la cortaría a medias.
    {
        let weak = window.as_weak();
        window.on_restart_to_firmware(move || {
            if let Some(window) = weak.upgrade() {
                if window.get_firmware_restart_pending() || window.get_busy() {
                    return;
                }
                window.set_firmware_restart_pending(true);
                window.set_firmware_restart_message("".into());
            }
            log_event("INFO etapa=reiniciar_bios solicitado".into());
            let weak = weak.clone();
            thread::spawn(move || {
                let error = match restart_to_firmware() {
                    Ok(()) => return,
                    Err(error) => error,
                };
                log_event(format!("ERROR etapa=reiniciar_bios detalle={error}"));
                ui(weak, move |window| {
                    window.set_firmware_restart_pending(false);
                    window.set_firmware_restart_message(error.into());
                });
            });
        });
    }

    let log_timer = Timer::default();
    {
        let weak = window.as_weak();
        // Tamaño y fecha del registro en la última lectura: si no cambian, no se relee.
        let mut last_seen = None;
        log_timer.start(TimerMode::Repeated, Duration::from_millis(700), move || {
            let Some(w) = weak.upgrade() else { return };
            if !w.get_logs_visible() {
                last_seen = None;
                return;
            }
            let current = log_path()
                .and_then(|path| fs::metadata(path).ok())
                .map(|metadata| (metadata.len(), metadata.modified().ok()));
            if current.is_some() && current == last_seen {
                return;
            }
            last_seen = current;
            let contents = read_log();
            if w.get_log_text().as_str() != contents {
                w.set_log_text(contents.into());
            }
        });
    }

    let server_timer = Timer::default();
    {
        let weak = window.as_weak();
        let running = Arc::new(AtomicBool::new(false));
        start_server_check(weak.clone(), running.clone());
        // Cada comprobación consulta las releases, Internet Archive, el RSS y un
        // espejo de SourceForge; con Internet Archive disponible bastan diez minutos
        // sin cargar a los servidores. Si falló o se está usando SourceForge como
        // respaldo, se repite cada dos minutos para que «Mirror 1» (Internet Archive)
        // pase a disponible en cuanto se pueda descargar de allí.
        let mut ticks = 0u32;
        server_timer.start(TimerMode::Repeated, SERVER_RECHECK_INTERVAL, move || {
            ticks = ticks.wrapping_add(1);
            let Some(window) = weak.upgrade() else { return };
            if window.get_busy()
                || (window.get_archive_availability() == 1 && ticks % SERVER_RECHECK_OK_TICKS != 0)
            {
                return;
            }
            start_server_check(weak.clone(), running.clone());
        });
    }

    {
        let weak = window.as_weak();
        window.on_show_logs(move || {
            if let Some(w) = weak.upgrade() {
                w.set_log_text(read_log().into());
                w.set_logs_visible(true);
            }
        });
    }
    {
        let weak = window.as_weak();
        window.on_close_logs(move || {
            if let Some(w) = weak.upgrade() {
                w.set_logs_visible(false);
            }
        });
    }
    window.on_copy_logs(move || {
        let result =
            arboard::Clipboard::new().and_then(|mut clipboard| clipboard.set_text(read_log()));
        match result {
            Ok(()) => log_event("INFO etapa=registro copiar_portapapeles=OK".into()),
            Err(e) => log_event(format!("ERROR etapa=registro copiar_portapapeles={e}")),
        }
    });
    window.on_open_log_folder(move || {
        if let Some(path) = log_path() {
            if let Some(dir) = path.parent() {
                if let Err(e) = open_folder(dir) {
                    log_event(format!("ERROR etapa=registro abrir_carpeta={e}"));
                }
            }
        }
    });
    {
        let weak = window.as_weak();
        window.on_open_downloads_folder(move || {
            let weak = weak.clone();
            // En Linux, `downloads_dir` ejecuta xdg-user-dir: fuera del hilo de la interfaz.
            thread::spawn(move || {
                // Se crea si aún no hay descargas, para que el explorador no abra otra carpeta.
                let result = downloads_dir().and_then(|dir| {
                    fs::create_dir_all(&dir)
                        .map_err(|e| file_error("crear carpeta de descargas", &dir, e))?;
                    open_folder(&dir)?;
                    Ok(dir)
                });
                match result {
                    Ok(dir) => log_event(format!(
                        "INFO etapa=carpeta_descargas abierta={}",
                        dir.display()
                    )),
                    Err(error) => {
                        log_event(format!("ERROR etapa=carpeta_descargas abrir={error}"));
                        status(
                            weak,
                            format!("No se pudo abrir la carpeta de descargas: {error}"),
                        );
                    }
                }
            });
        });
    }
    {
        let weak = window.as_weak();
        window.on_clear_logs(move || {
            match clear_log() {
                Ok(()) => log_event("INFO etapa=registro limpiado_por_usuario".into()),
                Err(e) => log_event(format!("ERROR etapa=registro limpiar={e}")),
            }
            if let Some(w) = weak.upgrade() {
                w.set_log_text(read_log().into());
            }
        });
    }
    {
        let weak = window.as_weak();
        window.on_export_logs(move || {
            let Some(target) = rfd::FileDialog::new()
                .set_title("Guardar copia del registro")
                .set_file_name("WinSlimUsbCreator-log.txt")
                .add_filter("Archivo de texto", &["txt"])
                .save_file()
            else {
                return;
            };
            let result = log_path()
                .ok_or_else(|| "No se encontró el directorio del registro".to_owned())
                .and_then(|source| export_log(&source, &target));
            if let Some(w) = weak.upgrade() {
                match result {
                    Ok(_) => {
                        show_status(
                            &w,
                            format!("Registro exportado: {}", target.display()).into(),
                        );
                        log_event(format!(
                            "INFO etapa=registro exportado={}",
                            target.display()
                        ));
                    }
                    Err(e) => {
                        show_status(&w, format!("No se pudo exportar el registro: {e}").into());
                        log_event(format!("ERROR etapa=registro exportar={e}"));
                    }
                }
            }
        });
    }

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_lookup_iso(move || {
            let Some(window) = weak.upgrade() else { return };
            if !begin(&state, &window) {
                return;
            }
            show_status(&window, "Buscando última versión disponible…".into());
            let weak = weak.clone();
            let state = state.clone();
            thread::spawn(move || {
                let _guard = PanicGuard::new(&weak, &state, None);
                // Primero se muestra la ISO del RSS de SourceForge (se lee enseguida) y
                // después se comprueban los dos servidores. Volver a buscar también
                // renueva los indicadores: si no, seguirían mostrando el fallo de una
                // comprobación anterior. La confirmación se ve en el paso 01; la barra
                // de estado sigue en «Buscando última versión disponible…» hasta el
                // resultado.
                let listed = fetch_latest();
                let downloaded = match &listed {
                    Ok(iso) => show_found_iso(&weak, &state, iso),
                    Err(error) => {
                        // Sin ISO en el RSS queda Internet Archive: los indicadores
                        // quedan en «Conectando…» hasta saberlo.
                        log_event(format!("WARNING etapa=consultar_iso detalle={error}"));
                        ui(weak.clone(), |w| Availability::CHECKING.show(&w));
                        false
                    }
                };
                let (check, availability) = check_servers(|| check_direct_download(&listed));
                ui(weak.clone(), move |w| availability.show(&w));
                let result = match check.found {
                    // Se muestra la ISO que se va a descargar: la de Internet Archive
                    // puede ser otra que la del RSS (o la única encontrada), y guardarla
                    // conserva su enlace comprobado para «Descarga directa de la ISO».
                    Ok(DirectIso { iso, source }) => {
                        Ok(if show_remote_iso(&weak, &state, &iso, false) {
                            format!("{ISO_ALREADY_DOWNLOADED_MESSAGE} {}", next_step(&state))
                        } else if source == DirectSource::SourceForge {
                            SOURCEFORGE_FALLBACK_MESSAGE.into()
                        } else {
                            "ISO más reciente encontrada".into()
                        })
                    }
                    // Ya descargada: el siguiente paso no depende de los servidores.
                    Err(_) if downloaded => Ok(format!(
                        "{ISO_ALREADY_DOWNLOADED_MESSAGE} {}",
                        next_step(&state)
                    )),
                    Err(_) if availability.alternative == 1 => {
                        Ok(DIRECT_UNAVAILABLE_MESSAGE.into())
                    }
                    Err(error) => Err(error),
                };
                finish(weak, result, state);
            });
        });
    }

    {
        let weak = window.as_weak();
        let state = state.clone();
        let download_state = download_state.clone();
        window.on_download_latest_iso(move || {
            let Some(window) = weak.upgrade() else { return };
            if !begin(&state, &window) {
                return;
            }
            download_state.store(DOWNLOAD_RUNNING, Ordering::Release);
            window.set_download_active(true);
            window.set_download_cancelling(false);
            show_status(&window, "Buscando última versión disponible…".into());
            let weak = weak.clone();
            let state = state.clone();
            let download_state = download_state.clone();
            thread::spawn(move || {
                let _guard = PanicGuard::new(&weak, &state, Some(&download_state));
                // Misma elección que «Buscar»: la ISO de Internet Archive o, si Internet
                // Archive no la ofrece, la de SourceForge.
                let listed = fetch_latest();
                let check = check_direct_download(&listed);
                let (sourceforge, archive) = check.ui_values();
                let located = match check.found {
                    Ok(found) => {
                        ui(weak.clone(), move |w| {
                            w.set_sourceforge_availability(sourceforge);
                            w.set_archive_availability(archive);
                        });
                        Ok(found.iso)
                    }
                    // La ISO del RSS aún puede llegar por la descarga alternativa, que
                    // la descarga por tramos usa como una fuente más.
                    Err(_) if listed.is_ok() => listed,
                    Err(error) => Err(error),
                };
                let result = match located {
                    Ok(iso) => check_download_cancellation(&download_state).and_then(|()| {
                        download_or_reuse(&iso, &weak, &download_state, || {
                            if download_state.load(Ordering::Acquire) == DOWNLOAD_RUNNING {
                                status(weak.clone(), "Descargando la última ISO de WinSlim…");
                            }
                        })
                        .map(|outcome| (iso, outcome))
                    }),
                    Err(_) if download_state.load(Ordering::Acquire) == DOWNLOAD_CANCELLED => {
                        Err(DOWNLOAD_CANCELLED_MESSAGE.into())
                    }
                    Err(error) if report_direct_unavailable(weak.clone()) => {
                        log_event(format!("WARNING etapa=consultar_iso detalle={error}"));
                        Err(DIRECT_UNAVAILABLE_MESSAGE.into())
                    }
                    Err(error) => Err(error),
                };
                let result = result
                    .map(|(iso, outcome)| show_download_outcome(&weak, &state, &iso, outcome));
                if result.is_err() {
                    ui(weak.clone(), |window| window.set_progress(0.0));
                }
                finish_download(weak, result, state, download_state);
            });
        });
    }

    {
        let weak = window.as_weak();
        let state = state.clone();
        let download_state = download_state.clone();
        window.on_download_iso(move || {
            let Some(window) = weak.upgrade() else { return };
            if !begin(&state, &window) {
                return;
            }
            download_state.store(DOWNLOAD_RUNNING, Ordering::Release);
            window.set_download_cancelling(false);
            let iso = lock_state(&state).iso.clone();
            let weak = weak.clone();
            let state = state.clone();
            let download_state = download_state.clone();
            thread::spawn(move || {
                let _guard = PanicGuard::new(&weak, &state, Some(&download_state));
                // «Cancelar descarga» aparece solo si de verdad hay que descargar: con la
                // ISO ya en la carpeta de descargas se pasa directamente al paso 02.
                let result = iso
                    .ok_or("Busca primero una ISO".to_owned())
                    .and_then(|iso| {
                        download_or_reuse(&iso, &weak, &download_state, || {
                            ui(weak.clone(), |w| w.set_download_active(true));
                        })
                        .map(|outcome| (iso, outcome))
                    });
                let result = result
                    .map(|(iso, outcome)| show_download_outcome(&weak, &state, &iso, outcome));
                finish_download(weak, result, state, download_state);
            });
        });
    }

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_download_alternative_iso(move || {
            let Some(window) = weak.upgrade() else { return };
            if !begin(&state, &window) {
                return;
            }
            // La indicación se muestra ya al pulsar: el navegador se abre encima de
            // la ventana y taparía un mensaje que solo apareciera después.
            show_status(&window, "Abriendo la descarga en el navegador. Cuando termine, pulsa «Cargar ISO local» y elige la ISO descargada.".into());
            let weak = weak.clone();
            let state = state.clone();
            thread::spawn(move || {
                let _guard = PanicGuard::new(&weak, &state, None);
                let result = fetch_available_alternative_link();
                let alternative = if result.is_ok() { 1 } else { -1 };
                ui(weak.clone(), move |window| {
                    window.set_alternative_availability(alternative)
                });
                let result = result.and_then(|link| {
                    open_url(link.as_str())
                        .map_err(|error| format!("No se pudo abrir el navegador: {error}"))?;
                    log_event(format!(
                        "INFO etapa=descarga_alternativa dominio={}",
                        link.host_str().unwrap_or("")
                    ));
                    Ok("La descarga se abrió en el navegador. Cuando termine, pulsa «Cargar ISO local» y elige la ISO descargada.".into())
                });
                finish(weak, result, state);
            });
        });
    }

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_load_local_iso(move || {
            let Some(window) = weak.upgrade() else { return };
            if lock_state(&state).busy {
                return;
            }
            let mut dialog = rfd::FileDialog::new()
                .set_title("Seleccionar una imagen ISO")
                .add_filter("Imagen ISO", &["iso"]);
            // Empieza en Descargas, donde el navegador guarda la descarga alternativa
            // (la descarga de la aplicación está en su subcarpeta WinSlim).
            if let Some(downloads) = downloads_dir()
                .ok()
                .and_then(|dir| dir.parent().map(Path::to_path_buf))
                .filter(|dir| dir.is_dir())
            {
                dialog = dialog.set_directory(downloads);
            }
            let Some(path) = dialog.pick_file() else {
                return;
            };
            if !path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("iso"))
            {
                show_status(&window, "Selecciona un archivo con extensión .iso".into());
                return;
            }
            let size = match fs::metadata(&path) {
                Ok(meta) if meta.is_file() && meta.len() >= 100_000_000 => meta.len(),
                Ok(_) => {
                    show_status(
                        &window,
                        "La ISO local no es un archivo válido o está incompleta".into(),
                    );
                    return;
                }
                Err(error) => {
                    show_status(
                        &window,
                        format!("No se pudo abrir la ISO local: {error}").into(),
                    );
                    return;
                }
            };
            let Some(name) = path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
            else {
                return;
            };
            let iso = Iso {
                name: name.clone(),
                url: String::new(),
                size,
                md5: None,
                published: 0,
                archive_url: None,
            };
            {
                let mut current = lock_state(&state);
                current.iso = Some(iso);
                current.local_iso = Some(path.clone());
                current.selected = None;
            }
            log_event(format!(
                "INFO etapa=iso_local seleccionada={} bytes={size}",
                path.display()
            ));
            window.set_iso_name(name.into());
            window.set_iso_size(human(size).into());
            window.set_local_file(path.to_string_lossy().into_owned().into());
            window.set_iso_stage(2);
            window.set_iso_verified(false);
            window.set_preparation_complete(false);
            window.set_selected_disk(-1);
            window.set_reuse_ventoy(false);
            show_status(
                &window,
                format!("ISO local cargada. {}", next_step(&state)).into(),
            );
            window.set_progress(0.0);
        });
    }

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_discard_local_iso(move || {
            let Some(window) = weak.upgrade() else { return };
            let remote = {
                let current = lock_state(&state);
                if current.busy {
                    return;
                }
                current.remote_iso.clone()
            };
            log_event("INFO etapa=iso_local descartada".into());
            let Some(iso) = remote else {
                // Aún no se había localizado ninguna ISO en línea: se vuelve al inicio
                // del paso 01 y se busca, como al pulsar «Buscar última ISO».
                {
                    let mut current = lock_state(&state);
                    current.iso = None;
                    current.local_iso = None;
                    current.selected = None;
                }
                window.set_iso_name("Ninguna ISO seleccionada".into());
                window.set_iso_size("".into());
                window.set_local_file("Sin descargar".into());
                window.set_iso_stage(0);
                window.set_iso_verified(false);
                window.set_preparation_complete(false);
                window.set_selected_disk(-1);
                window.set_reuse_ventoy(false);
                window.set_progress(0.0);
                window.invoke_lookup_iso();
                return;
            };
            if !begin(&state, &window) {
                return;
            }
            let weak = weak.clone();
            let state = state.clone();
            // Comprobar si la ISO en línea ya está descargada lee el disco (y en Linux
            // ejecuta xdg-user-dir): fuera del hilo de la interfaz.
            thread::spawn(move || {
                let _guard = PanicGuard::new(&weak, &state, None);
                let message = if show_remote_iso(&weak, &state, &iso, false) {
                    format!(
                        "ISO local descartada. Se usará la última ISO descargada. {}",
                        next_step(&state)
                    )
                } else {
                    "ISO local descartada. Puedes descargar la última ISO o cargar otra imagen local."
                        .into()
                };
                finish(weak, Ok(message), state);
            });
        });
    }

    {
        let weak = window.as_weak();
        let state = state.clone();
        let verify_state = verify_state.clone();
        window.on_verify_iso(move || {
            let Some(window) = weak.upgrade() else { return };
            if !begin(&state, &window) {
                return;
            }
            let (iso, path) = {
                let current = lock_state(&state);
                (current.iso.clone(), current.local_iso.clone())
            };
            verify_state.store(DOWNLOAD_RUNNING, Ordering::Release);
            window.set_verifying(true);
            window.set_verification_cancelling(false);
            show_status(&window, "Verificando la integridad de la ISO…".into());
            let weak = weak.clone();
            let state = state.clone();
            let verify_state = verify_state.clone();
            thread::spawn(move || {
                let _guard = PanicGuard::new(&weak, &state, Some(&verify_state));
                let result = match (iso, path) {
                    (Some(iso), Some(path)) => {
                        verify_downloaded_iso(&iso, &path, &weak, &state, &verify_state)
                    }
                    _ => Err("No hay ninguna ISO descargada que verificar".into()),
                };
                verify_state.store(DOWNLOAD_IDLE, Ordering::Release);
                ui(weak.clone(), |w| {
                    w.set_verifying(false);
                    w.set_verification_cancelling(false);
                });
                finish(weak, result, state);
            });
        });
    }

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_refresh_usb(move || {
            let Some(window) = weak.upgrade() else { return };
            if !begin(&state, &window) {
                return;
            }
            window.set_usb_detecting(true);
            show_status(&window, "Buscando unidades USB…".into());
            log_event("INFO etapa=detectar_usb inicio".into());
            let weak = weak.clone();
            let state = state.clone();
            thread::spawn(move || {
                let _guard = PanicGuard::new(&weak, &state, None);
                let result = disks();
                if let Ok(disks) = &result {
                    let rows = disk_rows(disks);
                    {
                        let mut current = lock_state(&state);
                        current.disks = disks.clone();
                        current.selected = None;
                    }
                    ui(weak.clone(), move |w| {
                        w.set_disks(ModelRc::new(VecModel::from(rows)));
                        w.set_selected_disk(-1);
                        w.set_reuse_ventoy(false);
                    });
                }
                ui(weak.clone(), |window| window.set_usb_detecting(false));
                finish(
                    weak,
                    result.map(|d| format!("{} unidad(es) USB detectada(s)", d.len())),
                    state,
                );
            });
        });
    }

    {
        let state = state.clone();
        let weak = window.as_weak();
        window.on_select_disk(move |number| {
            let (reuse, label) = {
                let mut state = lock_state(&state);
                state.selected = Some(number as u32);
                let disk = state.disks.iter().find(|disk| disk.number == number as u32);
                (
                    disk.and_then(|disk| ventoy_data_location(disk).ok())
                        .flatten()
                        .is_some(),
                    disk.map(disk_label).unwrap_or_default(),
                )
            };
            if let Some(w) = weak.upgrade() {
                w.set_selected_disk(number);
                w.set_reuse_ventoy(reuse);
                w.set_preparation_complete(false);
                w.set_selected_disk_label(label.into());
                w.set_ventoy_state(0);
                w.set_ventoy_status("Comprobando la versión de Ventoy del USB…".into());
            }
            if reuse {
                check_installed_ventoy(&weak, &state, number as u32);
            }
        });
    }
    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_request_prepare(move |mode| {
            let Some(window) = weak.upgrade() else { return };
            let mode = PrepareMode::from_ui(mode);
            let mut state = lock_state(&state);
            if mode.copies_iso() && (state.iso.is_none() || state.local_iso.is_none()) {
                show_status(
                    &window,
                    "Descarga o carga una ISO antes de preparar el USB".into(),
                );
                return;
            }
            let Some(number) = state.selected else { return };
            let Some(disk) = state.disks.iter().find(|d| d.number == number) else {
                return;
            };
            let reuse = match ventoy_data_location(disk) {
                Ok(letter) => letter.is_some(),
                Err(error) => {
                    show_status(&window, error.into());
                    return;
                }
            };
            if mode != PrepareMode::Default && !reuse {
                show_status(
                    &window,
                    "No se detecta Ventoy en esta unidad. Actualiza la lista antes de prepararla."
                        .into(),
                );
                return;
            }
            window.set_selected_disk(number as i32);
            window.set_reuse_ventoy(reuse);
            window.set_confirm_mode(mode.ui_value());
            window.set_confirm_disk(disk_label(disk).into());
            state.confirming = Some(number);
            window.set_confirm_visible(true);
        });
    }
    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_cancel_prepare(move || {
            lock_state(&state).confirming = None;
            if let Some(w) = weak.upgrade() {
                w.set_confirm_visible(false);
            }
        });
    }
    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_confirm_prepare(move || {
            let Some(window) = weak.upgrade() else { return };
            window.set_confirm_visible(false);
            let confirmed = lock_state(&state).confirming.take();
            if !begin(&state, &window) {
                return;
            }
            window.set_preparing(true);
            let gpt = window.get_gpt();
            let ntfs = window.get_ntfs();
            let reuse_expected = window.get_reuse_ventoy();
            let mode = PrepareMode::from_ui(window.get_confirm_mode());
            let snapshot = {
                let state = lock_state(&state);
                // Se prepara exactamente el disco que mostraba la confirmación.
                let disk = match confirmed {
                    Some(number) if state.selected == Some(number) => state
                        .disks
                        .iter()
                        .find(|d| d.number == number)
                        .cloned()
                        .ok_or("El USB confirmado ya no está en la lista. Actualízala y vuelve a elegirlo."),
                    _ => Err("La selección del USB cambió después de la confirmación. No se ha modificado ninguna unidad; vuelve a pulsar Preparar."),
                };
                let iso = match (state.iso.clone(), state.local_iso.clone()) {
                    (Some(iso), Some(path)) if mode.copies_iso() => Some((iso, path)),
                    _ => None,
                };
                (disk, iso)
            };
            let weak = weak.clone();
            let state = state.clone();
            thread::spawn(move || {
                let _guard = PanicGuard::new(&weak, &state, None);
                // ISO en línea descargada (solo esas tienen MD5) que se va a copiar.
                let downloaded = match &snapshot {
                    (_, Some((iso, path))) if iso.md5.is_some() => {
                        Some((iso.clone(), path.clone()))
                    }
                    _ => None,
                };
                let result = match snapshot {
                    (Err(error), _) => Err(error.to_owned()),
                    (Ok(_), None) if mode.copies_iso() => {
                        Err("Descarga o carga una ISO y selecciona un USB".into())
                    }
                    (Ok(disk), iso) => prepare(
                        disk,
                        iso,
                        gpt,
                        ntfs,
                        reuse_expected,
                        mode,
                        weak.clone(),
                    ),
                };
                // La preparación verifica la ISO antes de tocar el USB: el paso 01 refleja
                // ese resultado, y si estaba dañada (y se eliminó) vuelve a ofrecer la descarga.
                if let Some((iso, path)) = &downloaded {
                    if path.is_file() {
                        let verified = iso_recently_verified(path, iso);
                        ui(weak.clone(), move |w| w.set_iso_verified(verified));
                    } else {
                        forget_downloaded_iso(&weak, &state);
                    }
                }
                let success = result.as_ref().ok().cloned();
                if success.is_some() {
                    match disks() {
                        Ok(updated) => {
                            let rows = disk_rows(&updated);
                            let mut current = lock_state(&state);
                            current.disks = updated;
                            current.selected = None;
                            ui(weak.clone(), move |window| {
                                window.set_disks(ModelRc::new(VecModel::from(rows)));
                                window.set_selected_disk(-1);
                                window.set_reuse_ventoy(false);
                            });
                        }
                        Err(error) => {
                            log_event(format!(
                                "ERROR etapa=actualizar_usb_tras_copia detalle={error}"
                            ));
                            let mut current = lock_state(&state);
                            current.disks.clear();
                            current.selected = None;
                            ui(weak.clone(), move |window| {
                                window
                                    .set_disks(ModelRc::new(VecModel::from(Vec::<DiskRow>::new())));
                                window.set_selected_disk(-1);
                                window.set_reuse_ventoy(false);
                            });
                        }
                    }
                }
                finish(weak.clone(), result, state);
                if let Some(detail) = success {
                    ui(weak, move |window| {
                        window.set_progress(1.0);
                        window.set_logs_visible(false);
                        if let Some(backdrop) = blurred_backdrop(&window) {
                            window.set_success_backdrop(backdrop);
                        }
                        window.set_success_detail(detail.into());
                        window.set_success_update_only(!mode.copies_iso());
                        window.set_restart_message("".into());
                        window.set_restart_pending(false);
                        window.set_preparation_complete(true);
                        window.set_secure_boot_status(-2);
                        window.set_success_visible(true);
                        let weak = window.as_weak();
                        thread::spawn(move || {
                            let detected = firmware_security_status();
                            log_event(format!(
                                "INFO etapa=seguridad_firmware_tras_preparar tpm={:?} secure_boot={:?}",
                                detected.tpm, detected.secure_boot
                            ));
                            ui(weak, move |window| {
                                window.set_tpm_status(detected.tpm.ui_value());
                                window.set_secure_boot_status(detected.secure_boot.ui_value());
                            });
                        });
                    });
                }
            });
        });
    }

    {
        let weak = window.as_weak();
        Timer::single_shot(Duration::ZERO, move || {
            if let Some(window) = weak.upgrade() {
                window.invoke_refresh_usb();
            }
        });
    }
    let result = window.run();
    log_event(format!(
        "INFO evento=cierre resultado={:?}",
        result.as_ref().err()
    ));
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    /// `VERIFIED_ISO` guarda una sola ISO para todo el proceso: las pruebas que la
    /// registran o la consultan se ejecutan de una en una para no pisarse.
    static VERIFIED_ISO_TESTS: Mutex<()> = Mutex::new(());

    fn verified_iso_tests() -> MutexGuard<'static, ()> {
        VERIFIED_ISO_TESTS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn unique_temp_path(prefix: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "{prefix}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    #[test]
    fn alternative_link_is_read_from_release_notes() {
        let plain = "https://drive.google.com/file/d/example/view?usp=sharing";
        assert_eq!(release_link_from_notes(plain).unwrap().as_str(), plain);
        let markdown = "Descarga: [ISO](https://example.org/new.iso?x=1&y=2).";
        assert_eq!(
            release_link_from_notes(markdown).unwrap().as_str(),
            "https://example.org/new.iso?x=1&y=2"
        );
        assert!(release_link_from_notes("Solo http://example.org/file.iso").is_err());
        assert!(release_link_from_notes("Sin enlace").is_err());
        assert!(release_link_from_notes("https://example.org/a https://example.org/b").is_err());
    }

    /// Formato real del canal Atom de las releases (2026-12-18): las notas llegan como
    /// HTML escapado en XML, con el `&` de los enlaces doblemente escapado.
    #[test]
    fn release_links_are_read_from_the_atom_feed() {
        let feed = r#"<?xml version="1.0" encoding="UTF-8"?>
<feed xmlns="http://www.w3.org/2005/Atom" xml:lang="en-US">
  <link type="text/html" rel="alternate" href="https://github.com/Christianlg97/WinSlim_Mirroring/releases"/>
  <entry>
    <id>tag:github.com,2008:Repository/1388035323/Latest_Mirror_URL</id>
    <link rel="alternate" type="text/html" href="https://github.com/Christianlg97/WinSlim_Mirroring/releases/tag/Latest_Mirror_URL"/>
    <title>Latest_Mirror_URL</title>
    <content type="html">&lt;p&gt;Initial commit&lt;/p&gt;</content>
  </entry>
  <entry>
    <id>tag:github.com,2008:Repository/1388035323/IArchive</id>
    <link rel="alternate" type="text/html" href="https://github.com/Christianlg97/WinSlim_Mirroring/releases/tag/IArchive"/>
    <title>IArchive_Mirror_URL</title>
    <content type="html">&lt;p&gt;&lt;a href=&quot;https://archive.org/download/WinSlim_R89/WinSlim_R89.iso&quot; rel=&quot;nofollow&quot;&gt;https://archive.org/download/WinSlim_R89/WinSlim_R89.iso&lt;/a&gt;&lt;/p&gt;</content>
  </entry>
  <entry>
    <id>tag:github.com,2008:Repository/1388035323/Gdrive</id>
    <link rel="alternate" type="text/html" href="https://github.com/Christianlg97/WinSlim_Mirroring/releases/tag/Gdrive"/>
    <title>Gdrive_Mirror_URL</title>
    <content type="html">&lt;p&gt;&lt;a href=&quot;https://docs.google.com/uc?export=download&amp;amp;id=ABC-123&quot; rel=&quot;nofollow&quot;&gt;https://docs.google.com/uc?export=download&amp;amp;id=ABC-123&lt;/a&gt;&lt;/p&gt;</content>
  </entry>
</feed>"#;
        let releases = releases_from_feed(feed);
        let tags: Vec<_> = releases.iter().map(|r| r.tag_name.as_str()).collect();
        assert_eq!(tags, ["Latest_Mirror_URL", "IArchive", "Gdrive"]);
        let link = |tag: &str| {
            let release = releases.iter().find(|r| r.tag_name == tag).unwrap();
            release_link_from_notes(release.body.as_deref().unwrap())
        };
        assert_eq!(
            link("IArchive").unwrap().as_str(),
            "https://archive.org/download/WinSlim_R89/WinSlim_R89.iso"
        );
        assert_eq!(
            link("Gdrive").unwrap().as_str(),
            "https://docs.google.com/uc?export=download&id=ABC-123"
        );
        assert!(link("Latest_Mirror_URL").is_err());
        assert!(releases_from_feed("<feed></feed>").is_empty());
    }

    #[test]
    fn archive_links_must_point_to_a_file_of_an_item() {
        let link = |text: &str| url::Url::parse(text).unwrap();
        assert_eq!(
            archive_item_and_file(&link(
                "https://archive.org/download/WinSlim11_R1.6_Rev89/WinSlim11_R1.6_Rev89.iso"
            ))
            .unwrap(),
            (
                "WinSlim11_R1.6_Rev89".to_owned(),
                "WinSlim11_R1.6_Rev89.iso".to_owned()
            )
        );
        for invalid in [
            "https://archive.org/details/WinSlim11/WinSlim11.iso",
            "https://archive.org/download/WinSlim11",
            "https://archive.org/download/WinSlim11/sub/WinSlim11.iso",
            "https://archive.org/download/WinSlim11/Win%20Slim.iso",
            "https://archive.org/download/WinSlim11/..",
            "https://example.org/download/WinSlim11/WinSlim11.iso",
        ] {
            assert!(archive_item_and_file(&link(invalid)).is_err(), "{invalid}");
        }
    }

    #[test]
    fn archive_iso_takes_size_and_md5_from_the_item_metadata() {
        let link =
            url::Url::parse("https://archive.org/download/WinSlim11_Rev89/WinSlim11_Rev89.iso")
                .unwrap();
        let files = |json: &str| serde_json::from_str::<ArchiveFiles>(json).unwrap();
        // Formato real de archive.org/metadata/<item>/files (tamaños como texto).
        let metadata = r#"{"result":[
            {"name":"WinSlim11_Rev89.iso","source":"original","size":"9357099008",
             "md5":"102A30F5C325F18EBD93196A5798301B","mtime":"1797539077","format":"ISO Image"},
            {"name":"WinSlim11_Rev89_files.xml","source":"original","size":null,
             "md5":"7e121d7c230cbdf1c7a6e44c2c22c870","mtime":null}]}"#;
        let iso = archive_iso_from_files(&link, files(metadata)).unwrap();
        assert_eq!(iso.name, "WinSlim11_Rev89.iso");
        assert_eq!(iso.size, 9_357_099_008);
        assert_eq!(iso.md5.as_deref(), Some("102a30f5c325f18ebd93196a5798301b"));
        assert_eq!(iso.published, 1_797_539_077);
        assert!(iso.url.is_empty());
        assert_eq!(iso.archive_url.as_deref(), Some(link.as_str()));
        // Item inexistente, archivo sin MD5 válido o demasiado pequeño para ser la ISO.
        for invalid in [
            r#"{"error":"Couldn't locate item"}"#,
            r#"{"result":[{"name":"WinSlim11_Rev89.iso","size":"9357099008","md5":"x"}]}"#,
            r#"{"result":[{"name":"WinSlim11_Rev89.iso","size":"1024","md5":"102a30f5c325f18ebd93196a5798301b"}]}"#,
        ] {
            assert!(
                archive_iso_from_files(&link, files(invalid)).is_err(),
                "{invalid}"
            );
        }
        // Solo ISOs de WinSlim, como en el RSS de SourceForge.
        let other = url::Url::parse("https://archive.org/download/Otro/Otro.iso").unwrap();
        let other_files = r#"{"result":[{"name":"Otro.iso","size":"9357099008","md5":"102a30f5c325f18ebd93196a5798301b"}]}"#;
        assert!(archive_iso_from_files(&other, files(other_files)).is_err());
    }

    #[test]
    fn same_iso_requires_name_size_and_md5() {
        let iso = Iso {
            name: "WinSlim.iso".into(),
            url: "https://sourceforge.net/projects/winslim11-isos/files/WinSlim.iso/download"
                .into(),
            size: 9,
            md5: Some("A".repeat(32)),
            published: 1,
            archive_url: None,
        };
        let archived = Iso {
            url: String::new(),
            md5: Some("a".repeat(32)),
            published: 2,
            archive_url: Some("https://archive.org/download/WinSlim/WinSlim.iso".into()),
            ..iso.clone()
        };
        assert!(same_iso(&iso, &archived));
        assert!(!same_iso(
            &iso,
            &Iso {
                size: 10,
                ..archived.clone()
            }
        ));
        assert!(!same_iso(
            &iso,
            &Iso {
                md5: Some("b".repeat(32)),
                ..archived.clone()
            }
        ));
        assert!(!same_iso(
            &iso,
            &Iso {
                name: "WinSlim2.iso".into(),
                ..archived
            }
        ));
    }

    /// Cada servidor se indica por separado: Internet Archive («Mirror 1») es el
    /// principal y «Mirror 2» (SourceForge) solo está disponible si sirve la misma ISO
    /// que se ofrece.
    #[test]
    fn each_mirror_reports_whether_it_serves_the_offered_iso() {
        let listed = Iso {
            name: "WinSlim.iso".into(),
            url: "https://sourceforge.net/projects/winslim11-isos/files/WinSlim.iso/download"
                .into(),
            size: 9,
            md5: Some("a".repeat(32)),
            published: 1,
            archive_url: None,
        };
        let archive_link = "https://archive.org/download/WinSlim/WinSlim.iso";
        let archived = Iso {
            url: String::new(),
            published: 2,
            archive_url: Some(archive_link.into()),
            ..listed.clone()
        };
        let older = Iso {
            name: "WinSlimOld.iso".into(),
            ..archived.clone()
        };
        let failed = || Err::<Iso, String>("no disponible".into());

        // Los dos sirven la ISO del RSS: se ofrece la de Internet Archive con los datos
        // y el enlace del RSS, para que SourceForge quede en reserva.
        let both = direct_check_result(Some(&listed), Ok(listed.clone()), Ok(archived.clone()));
        assert_eq!(both.ui_values(), (1, 1));
        let found = both.found.unwrap();
        assert_eq!(found.source, DirectSource::InternetArchive);
        assert_eq!(
            found.iso,
            Iso {
                archive_url: Some(archive_link.into()),
                ..listed.clone()
            }
        );

        // SourceForge publica otra ISO: se ofrece la de Internet Archive y SourceForge no
        // sirve la que se ofrece.
        let other = direct_check_result(Some(&listed), Ok(listed.clone()), Ok(older.clone()));
        assert_eq!(other.ui_values(), (-1, 1));
        let found = other.found.unwrap();
        assert_eq!(found.source, DirectSource::InternetArchive);
        assert_eq!(found.iso, older);

        // SourceForge no la sirve (o la ISO no está en su RSS): Internet Archive basta.
        let archive_only = direct_check_result(Some(&listed), failed(), Ok(archived.clone()));
        assert_eq!(archive_only.ui_values(), (-1, 1));
        assert_eq!(archive_only.found.unwrap().iso.url, listed.url);
        let archive_unlisted = direct_check_result(None, failed(), Ok(older.clone()));
        assert_eq!(archive_unlisted.ui_values(), (-1, 1));
        assert_eq!(archive_unlisted.found.unwrap().iso, older);

        // Internet Archive no la sirve: respaldo de SourceForge con la ISO del RSS.
        let sourceforge_fallback = direct_check_result(Some(&listed), Ok(listed.clone()), failed());
        assert_eq!(sourceforge_fallback.ui_values(), (1, -1));
        let found = sourceforge_fallback.found.unwrap();
        assert_eq!(found.source, DirectSource::SourceForge);
        assert_eq!(found.iso, listed);

        let none = direct_check_result(Some(&listed), failed(), failed());
        assert_eq!(none.ui_values(), (-1, -1));
        assert_eq!(none.found.unwrap_err(), "no disponible");
    }

    /// Comprobación completa con los servidores reales: RSS de SourceForge, releases de
    /// GitHub y metadatos de Internet Archive.
    #[test]
    #[ignore = "requires network access to SourceForge, GitHub and Internet Archive"]
    fn direct_download_is_reported() {
        let listed = fetch_latest();
        println!("RSS: {:?}", listed.as_ref().map(|iso| &iso.name));
        let check = check_direct_download(&listed);
        println!("Descarga directa: {:?}", check.found);
        println!("SourceForge sirve esa ISO: {}", check.sourceforge);
        println!(
            "Descarga alternativa: {:?}",
            fetch_available_alternative_link()
        );
    }

    #[test]
    fn verified_iso_is_reused_only_while_the_file_is_unchanged() {
        let _serial = verified_iso_tests();
        let path = std::env::temp_dir().join(format!(
            "winslim-verified-{}-{}.iso",
            std::process::id(),
            SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::write(&path, b"contenido").unwrap();
        let iso = Iso {
            name: "WinSlim.iso".into(),
            url: String::new(),
            size: 9,
            md5: Some(format!("{:x}", md5::compute(b"contenido"))),
            published: 0,
            archive_url: None,
        };
        assert!(!iso_recently_verified(&path, &iso));
        remember_verified_iso(&path, &iso);
        assert!(iso_recently_verified(&path, &iso));
        let other = Iso {
            md5: Some("0".repeat(32)),
            ..iso.clone()
        };
        assert!(!iso_recently_verified(&path, &other));
        fs::write(&path, b"contenido extra").unwrap();
        assert!(!iso_recently_verified(&path, &iso));
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn downloaded_iso_is_detected_only_with_the_published_size() {
        let dir = unique_temp_path("winslim-downloaded");
        fs::create_dir_all(&dir).unwrap();
        let iso = Iso {
            name: "WinSlim.iso".into(),
            url: String::new(),
            size: 9,
            md5: Some(format!("{:x}", md5::compute(b"contenido"))),
            published: 0,
            archive_url: None,
        };
        assert_eq!(downloaded_copy_in(&dir, &iso), None);
        // Una descarga a medias no cuenta como ISO descargada.
        fs::write(dir.join("WinSlim.iso.part"), b"contenido").unwrap();
        assert_eq!(downloaded_copy_in(&dir, &iso), None);
        fs::write(dir.join("WinSlim.iso"), b"contenid").unwrap();
        assert_eq!(downloaded_copy_in(&dir, &iso), None);
        fs::write(dir.join("WinSlim.iso"), b"contenido").unwrap();
        assert_eq!(
            downloaded_copy_in(&dir, &iso),
            Some(dir.join("WinSlim.iso"))
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn corrupt_iso_is_deleted_only_from_the_downloads_folder() {
        let root = unique_temp_path("winslim-corrupt");
        let downloads = root.join("WinSlim");
        fs::create_dir_all(&downloads).unwrap();
        let outside = root.join("WinSlim.iso");
        let inside = downloads.join("WinSlim.iso");
        fs::write(&outside, b"iso").unwrap();
        fs::write(&inside, b"iso").unwrap();
        let message = discard_corrupt_download_in(&outside, Some(&downloads));
        assert!(outside.exists());
        assert!(!message.contains("se ha eliminado"));
        let message = discard_corrupt_download_in(&inside, Some(&downloads));
        assert!(!inside.exists());
        assert!(message.contains("se ha eliminado"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn verifying_the_download_reports_success_cancellation_and_damage() {
        let _serial = verified_iso_tests();
        let path = unique_temp_path("winslim-verify").with_extension("iso");
        fs::write(&path, b"contenido").unwrap();
        let iso = Iso {
            name: "WinSlim.iso".into(),
            url: String::new(),
            size: 9,
            md5: Some(format!("{:x}", md5::compute(b"contenido"))),
            published: 0,
            archive_url: None,
        };
        let state = Arc::new(Mutex::new(State {
            iso: Some(iso.clone()),
            local_iso: Some(path.clone()),
            ..State::default()
        }));
        let weak = slint::Weak::default();
        let cancel = AtomicU8::new(DOWNLOAD_RUNNING);

        let message = verify_downloaded_iso(&iso, &path, &weak, &state, &cancel).unwrap();
        assert_eq!(
            message,
            format!("{ISO_VERIFIED_MESSAGE} Selecciona una unidad USB para continuar.")
        );
        assert!(iso_recently_verified(&path, &iso));

        // Con un USB ya elegido, el siguiente paso es el 03.
        lock_state(&state).selected = Some(1);
        let message = verify_downloaded_iso(&iso, &path, &weak, &state, &cancel).unwrap();
        assert_eq!(
            message,
            format!("{ISO_VERIFIED_MESSAGE} Continúa en el paso 03.")
        );

        cancel.store(DOWNLOAD_CANCELLED, Ordering::Release);
        let message = verify_downloaded_iso(&iso, &path, &weak, &state, &cancel).unwrap();
        assert_eq!(message, VERIFICATION_CANCELLED_MESSAGE);
        assert!(path.exists());

        // Mismo tamaño y otro contenido: la ISO deja de estar lista para el paso 02.
        // Fuera de la carpeta de descargas de la aplicación no se elimina.
        cancel.store(DOWNLOAD_RUNNING, Ordering::Release);
        fs::write(&path, b"CONTENIDO").unwrap();
        let error = verify_downloaded_iso(&iso, &path, &weak, &state, &cancel).unwrap_err();
        assert!(error.contains("dañada"));
        assert!(lock_state(&state).local_iso.is_none());
        assert!(lock_state(&state).selected.is_none());
        assert!(path.exists());
        fs::remove_file(&path).unwrap();

        // Si la ISO ya no está, se informa y también deja de estar lista.
        lock_state(&state).local_iso = Some(path.clone());
        let error = verify_downloaded_iso(&iso, &path, &weak, &state, &cancel).unwrap_err();
        assert!(error.contains("ya no está"));
        assert!(lock_state(&state).local_iso.is_none());
    }

    #[test]
    fn iso_size_uses_binary_gib_like_windows_properties() {
        assert_eq!(human(9_311_354_880), "8,67 GiB");
        assert_eq!(human(1_048_576), "1,0 MiB");
    }

    #[test]
    fn mirror_choices_only_include_available_named_servers() {
        let html = r#"<li id="outside"></li><ul id="mirrorList">
            <li id="autoselect"></li><li id="netix"></li>
            <li id="master"></li><li id="netix"></li>
            <li id="invalid.example"></li></ul>"#;
        assert_eq!(
            parse_mirror_choices(html),
            vec!["netix".to_owned(), "master".to_owned()]
        );
    }

    #[test]
    fn availability_accepts_downloadable_responses_without_strict_size_headers() {
        for response in [
            "HTTP/1.1 206 Partial Content\r\nContent-Length: 1\r\nConnection: close\r\n\r\nX",
            "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\nX",
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let address = listener.local_addr().unwrap();
            let server = thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = [0u8; 2048];
                let length = stream.read(&mut request).unwrap();
                assert!(String::from_utf8_lossy(&request[..length]).contains("Range: bytes=0-0"));
                stream.write_all(response.as_bytes()).unwrap();
            });
            let iso = Iso {
                name: "test.iso".into(),
                url: format!("http://{address}/test.iso"),
                size: 9_370_009_600,
                md5: None,
                published: 0,
                archive_url: None,
            };
            check_download_available(&iso).unwrap();
            server.join().unwrap();
        }
    }

    #[test]
    fn availability_rejects_an_explicit_wrong_size() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0u8; 2048];
            let _ = stream.read(&mut request).unwrap();
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nXX")
                .unwrap();
        });
        let iso = Iso {
            name: "test.iso".into(),
            url: format!("http://{address}/test.iso"),
            size: 3,
            md5: None,
            published: 0,
            archive_url: None,
        };
        assert!(check_download_available(&iso).is_err());
        server.join().unwrap();
    }

    #[test]
    fn availability_retries_a_transient_not_found() {
        // SourceForge responde 404 mientras replica una ISO recién subida.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            for response in [
                "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-0/3\r\nContent-Length: 1\r\nConnection: close\r\n\r\nX",
            ] {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = [0u8; 2048];
                let _ = stream.read(&mut request).unwrap();
                stream.write_all(response.as_bytes()).unwrap();
            }
        });
        let iso = Iso {
            name: "test.iso".into(),
            url: format!("http://{address}/test.iso"),
            size: 3,
            md5: None,
            published: 0,
            archive_url: None,
        };
        // Solo termina si hubo un segundo intento tras el 404.
        confirm_download_available(&iso).unwrap();
        server.join().unwrap();
    }

    #[test]
    fn usb_action_requires_explicit_reinstall_and_matching_ventoy_state() {
        use PrepareMode::*;
        assert_eq!(
            usb_action(true, true, Default).unwrap(),
            UsbAction::CopyExisting
        );
        assert_eq!(
            usb_action(true, true, Reinstall).unwrap(),
            UsbAction::Reinstall
        );
        assert_eq!(
            usb_action(false, false, Default).unwrap(),
            UsbAction::InstallFresh
        );
        assert_eq!(
            usb_action(true, true, UpdateOnly).unwrap(),
            UsbAction::UpdateOnly
        );
        assert!(usb_action(true, false, Default).is_err());
        assert!(usb_action(false, true, Default).is_err());
        for mode in [Reinstall, UpdateOnly] {
            assert!(usb_action(false, false, mode).is_err());
        }
        assert!(UsbAction::CopyExisting.keeps_data() && UsbAction::UpdateOnly.keeps_data());
        assert!(!UsbAction::Reinstall.keeps_data() && !UsbAction::InstallFresh.keeps_data());
        for mode in [Default, Reinstall, UpdateOnly] {
            assert_eq!(PrepareMode::from_ui(mode.ui_value()), mode);
        }
        assert!(!UpdateOnly.copies_iso() && Default.copies_iso() && Reinstall.copies_iso());
    }

    #[test]
    fn installed_ventoy_version_decides_the_update_offer() {
        let official = "set VENTOY_VERSION=\"1.1.17\"\nexport VENTOY_VERSION\n";
        let found = parse_installed_ventoy(official).unwrap();
        assert_eq!(found.version, "1.1.17");
        assert_eq!(found.winslim_revision, None);
        assert_eq!(ventoy_update(Some(&found)), VentoyUpdate::Available);

        let same_official = format!("set VENTOY_VERSION=\"{BUNDLED_VENTOY_VERSION}\"\n");
        let found = parse_installed_ventoy(&same_official).unwrap();
        assert_eq!(ventoy_update(Some(&found)), VentoyUpdate::Available);

        let current = format!(
            "set VENTOY_VERSION=\"{BUNDLED_VENTOY_VERSION}\"\n#WinSlim-Revision: {WINSLIM_VENTOY_REVISION}\n"
        );
        let found = parse_installed_ventoy(&current).unwrap();
        assert_eq!(found.winslim_revision, Some(WINSLIM_VENTOY_REVISION));
        assert_eq!(ventoy_update(Some(&found)), VentoyUpdate::UpToDate);
        assert!(ventoy_status_text(Some(&found)).contains("WinSlim"));
        assert_eq!(found, bundled_ventoy());
        assert_eq!(
            found.label(),
            format!("{BUNDLED_VENTOY_VERSION} WinSlim (rev. {WINSLIM_VENTOY_REVISION})")
        );

        let older_revision = format!(
            "set VENTOY_VERSION=\"{BUNDLED_VENTOY_VERSION}\"\r\n#WinSlim-Revision: {}\r\n",
            WINSLIM_VENTOY_REVISION - 1
        );
        let found = parse_installed_ventoy(&older_revision).unwrap();
        assert_eq!(ventoy_update(Some(&found)), VentoyUpdate::Available);
        // Con la misma versión, la revisión distingue el instalado del disponible.
        assert_ne!(found.label(), bundled_ventoy().label());

        let newer = parse_installed_ventoy("set VENTOY_VERSION=\"9.0\"\n").unwrap();
        assert_eq!(ventoy_update(Some(&newer)), VentoyUpdate::Newer);
        assert_eq!(ventoy_update(None), VentoyUpdate::Unknown);
        assert!(parse_installed_ventoy("set VENTOY_VERSION=\"\"\n").is_none());
        assert!(parse_installed_ventoy("menuentry x {}\n").is_none());
        assert_eq!(
            compare_versions("1.1.9", "1.1.19"),
            std::cmp::Ordering::Less
        );
        assert_eq!(compare_versions("1.1", "1.1.0"), std::cmp::Ordering::Equal);
    }

    /// La revisión que la aplicación espera debe ser la que el parche escribe
    /// en grub.cfg; si no, los USB actualizados seguirían viéndose antiguos.
    #[test]
    fn grub_cfg_patch_writes_the_expected_winslim_revision() {
        let patch = include_str!("../ventoy-winslim/patches/grub-cfg.patch");
        let lines: Vec<&str> = patch
            .lines()
            .filter(|line| line.starts_with("+#WinSlim-Revision:"))
            .collect();
        assert_eq!(
            lines,
            [format!("+#WinSlim-Revision: {WINSLIM_VENTOY_REVISION}")]
        );
    }

    /// Bloque `theme` incluido (theme.json), tal como debe quedar en ventoy.json.
    fn bundled_theme() -> serde_json::Value {
        serde_json::from_str(WINSLIM_THEME_JSON).unwrap()
    }

    #[test]
    fn new_ventoy_config_uses_winslim_graphical_theme() {
        let bytes = winslim_ventoy_config(None).unwrap().unwrap();
        let config: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(config["theme"], bundled_theme());
        assert_eq!(config["theme"]["display_mode"], "GUI");
        let files = config["theme"]["file"].as_array().unwrap();
        assert!(!files.is_empty());
        for file in files {
            let name = file
                .as_str()
                .unwrap()
                .strip_prefix(&format!("{WINSLIM_THEME_DIR}/"))
                .unwrap();
            assert!(WINSLIM_THEME_FILES.iter().any(|(path, _)| *path == name));
        }
        assert_eq!(config["menu_class"][0]["key"], WINSLIM_MENU_CLASS_KEY);
        assert_eq!(config["menu_class"][0]["class"], WINSLIM_MENU_CLASS);
        assert_eq!(config["control"][0]["VTOY_DEFAULT_MENU_MODE"], "0");
        assert!(config["control"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["VTOY_MENU_LANGUAGE"] == "es_ES"));
    }

    #[test]
    fn ventoy_config_preserves_other_settings_and_existing_custom_theme() {
        let managed = br#"{"control":[{"VTOY_DEFAULT_MENU_MODE":"1"}],"menu_alias":[{"image":"/example.iso","alias":"Example"}],"menu_class":[{"key":"Ubuntu","class":"ubuntu"}],"theme":{"display_mode":"CLI"}}"#;
        let bytes = winslim_ventoy_config(Some(managed)).unwrap().unwrap();
        let config: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(config["control"][0]["VTOY_DEFAULT_MENU_MODE"], "1");
        assert!(config["control"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["VTOY_MENU_LANGUAGE"] == "es_ES"));
        assert_eq!(config["menu_alias"][0]["alias"], "Example");
        assert_eq!(config["theme"], bundled_theme());
        assert_eq!(config["menu_class"][0]["key"], "Ubuntu");
        assert_eq!(config["menu_class"][1]["key"], WINSLIM_MENU_CLASS_KEY);

        // Repetirlo no duplica la clase ni cambia nada.
        let again = winslim_ventoy_config(Some(&bytes)).unwrap().unwrap();
        assert_eq!(again, bytes);

        // El tema de versiones anteriores (un solo theme.txt) se sustituye.
        let legacy = br#"{"theme":{"file":"/ventoy/winslim-theme/theme.txt","ventoy_left":"40%"}}"#;
        let bytes = winslim_ventoy_config(Some(legacy)).unwrap().unwrap();
        let config: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(config["theme"], bundled_theme());

        let explicit_language = br#"{"control":[{"VTOY_MENU_LANGUAGE":"en_US"}]}"#;
        let bytes = winslim_ventoy_config(Some(explicit_language))
            .unwrap()
            .unwrap();
        let config: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(config["control"][0]["VTOY_MENU_LANGUAGE"], "en_US");
        assert_eq!(config["control"].as_array().unwrap().len(), 1);

        let custom = br#"{"theme":{"file":"/ventoy/my-theme/theme.txt","display_mode":"GUI"}}"#;
        assert!(winslim_ventoy_config(Some(custom)).unwrap().is_none());
        let mixed = br#"{"theme":{"file":["/ventoy/winslim-theme/l/a.txt","/ventoy/mine/b.txt"]}}"#;
        assert!(winslim_ventoy_config(Some(mixed)).unwrap().is_none());
    }

    #[test]
    fn ventoy_theme_installs_every_file_and_removes_old_ones() {
        let root = std::env::temp_dir().join(format!(
            "winslim-ventoy-theme-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let theme = root.join("ventoy").join("winslim-theme");
        // Tema de una versión anterior.
        fs::create_dir_all(&theme).unwrap();
        fs::write(theme.join("theme.txt"), b"antiguo").unwrap();
        fs::write(theme.join("select_c.png"), b"antiguo").unwrap();
        fs::write(
            root.join("ventoy").join("ventoy.json"),
            br#"{"theme":{"file":"/ventoy/winslim-theme/theme.txt"}}"#,
        )
        .unwrap();

        assert!(install_winslim_ventoy_theme(&root).unwrap());
        for (name, contents) in WINSLIM_THEME_FILES {
            let path = name
                .split('/')
                .fold(theme.clone(), |path, part| path.join(part));
            assert_eq!(&fs::read(&path).unwrap(), contents, "{name}");
        }
        assert!(!theme.join("theme.txt").exists());
        assert!(!theme.join("select_c.png").exists());
        assert!(WINSLIM_THEME_FILES
            .iter()
            .any(|(name, _)| *name == format!("l/icons/{WINSLIM_MENU_CLASS}.png")));
        let config: serde_json::Value =
            serde_json::from_slice(&fs::read(root.join("ventoy").join("ventoy.json")).unwrap())
                .unwrap();
        assert_eq!(config["theme"], bundled_theme());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn interrupted_download_resumes_and_checks_hash() {
        let _serial = verified_iso_tests();
        let data: Vec<u8> = (0..(256 * 1024))
            .map(|index| ((index * 37 + 11) % 251) as u8)
            .collect();
        let halfway = data.len() / 2;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let server_data = data.clone();
        let server = thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(15);
            for request_number in 0..4 {
                let (mut stream, _) = loop {
                    match listener.accept() {
                        Ok(connection) => break connection,
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            assert!(
                                Instant::now() < deadline,
                                "faltó una petición HTTP de prueba"
                            );
                            thread::sleep(Duration::from_millis(10));
                        }
                        Err(error) => panic!("servidor de prueba: {error}"),
                    }
                };
                stream.set_nonblocking(false).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut request = Vec::new();
                let mut buffer = [0u8; 1024];
                while !request.windows(4).any(|bytes| bytes == b"\r\n\r\n") {
                    let count = stream.read(&mut buffer).unwrap();
                    assert!(count > 0);
                    request.extend_from_slice(&buffer[..count]);
                }
                let request = String::from_utf8(request).unwrap();
                if request_number == 3 {
                    assert!(request.contains(&format!("Range: bytes={halfway}-")));
                    write!(
                        stream,
                        "HTTP/1.1 206 Partial Content\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nContent-Range: bytes {}-{}/{}\r\nConnection: close\r\n\r\n",
                        server_data.len() - halfway,
                        halfway,
                        server_data.len() - 1,
                        server_data.len()
                    )
                    .unwrap();
                    stream.write_all(&server_data[halfway..]).unwrap();
                } else {
                    write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        server_data.len()
                    )
                    .unwrap();
                    if request_number == 1 {
                        stream.write_all(&server_data[..halfway]).unwrap();
                    }
                }
            }
        });
        let dir = std::env::temp_dir().join(format!(
            "winslim-download-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        let iso = Iso {
            name: "test.iso".into(),
            url: format!("http://{address}/test.iso"),
            size: data.len() as u64,
            md5: Some(format!("{:x}", md5::compute(&data))),
            published: 0,
            archive_url: None,
        };
        let download_state = AtomicU8::new(DOWNLOAD_RUNNING);
        let result = download_iso_to(&iso, slint::Weak::default(), &dir, &download_state).unwrap();
        server.join().unwrap();
        assert_eq!(fs::read(&result.path).unwrap(), data);
        assert!(!result.reused);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn cancelling_download_removes_partial_file() {
        let data = vec![42u8; 256 * 1024];
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let (started_tx, started_rx) = mpsc::channel();
        let server = thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(10);
            for request_number in 0..2 {
                let (mut stream, _) = loop {
                    match listener.accept() {
                        Ok(connection) => break connection,
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            assert!(
                                Instant::now() < deadline,
                                "faltó una petición HTTP de prueba"
                            );
                            thread::sleep(Duration::from_millis(10));
                        }
                        Err(error) => panic!("servidor de prueba: {error}"),
                    }
                };
                stream.set_nonblocking(false).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut request = Vec::new();
                let mut buffer = [0u8; 1024];
                while !request.windows(4).any(|bytes| bytes == b"\r\n\r\n") {
                    let count = stream.read(&mut buffer).unwrap();
                    assert!(count > 0);
                    request.extend_from_slice(&buffer[..count]);
                }
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    data.len()
                )
                .unwrap();
                if request_number == 1 {
                    stream.write_all(&data[..64 * 1024]).unwrap();
                    started_tx.send(()).unwrap();
                    thread::sleep(Duration::from_millis(300));
                }
            }
        });
        let dir = std::env::temp_dir().join(format!(
            "winslim-cancel-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let iso = Iso {
            name: "cancel.iso".into(),
            url: format!("http://{address}/cancel.iso"),
            size: 256 * 1024,
            md5: Some(format!("{:x}", md5::compute(vec![42u8; 256 * 1024]))),
            published: 0,
            archive_url: None,
        };
        let download_state = Arc::new(AtomicU8::new(DOWNLOAD_RUNNING));
        let worker_state = download_state.clone();
        let worker_dir = dir.clone();
        let worker = thread::spawn(move || {
            download_iso_to(&iso, slint::Weak::default(), &worker_dir, &worker_state)
        });
        started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        download_state
            .compare_exchange(
                DOWNLOAD_RUNNING,
                DOWNLOAD_CANCELLED,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .unwrap();
        assert!(is_cancellation(&worker.join().unwrap().unwrap_err()));
        server.join().unwrap();
        assert!(!dir.join("cancel.iso.part").exists());
        assert!(!dir.join("cancel.iso").exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn streamed_copy_crosses_buffer_boundary_and_verifies_destination() {
        let dir = std::env::temp_dir().join(format!(
            "winslim-copy-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&dir).unwrap();
        let source = dir.join("source.iso");
        let destination = dir.join("destination.iso");
        let data: Vec<u8> = (0usize..(16 * 1024 * 1024 + 123))
            .map(|index| (index.wrapping_mul(37) % 251) as u8)
            .collect();
        fs::write(&source, &data).unwrap();
        let mut finished = false;
        let expected = format!("{:x}", md5::compute(&data));
        copy_and_verify(
            &source,
            &destination,
            data.len() as u64,
            Some(&expected),
            |copied, verifying| {
                if verifying && copied == data.len() as u64 {
                    finished = true;
                }
            },
        )
        .unwrap();
        assert!(finished);
        assert_eq!(fs::read(&destination).unwrap(), data);
        assert!(
            copy_and_verify(&source, &destination, data.len() as u64, None, |_, _| {}).is_err()
        );
        assert_eq!(fs::read(&destination).unwrap(), data);
        let wrong_hash = dir.join("wrong-hash.iso");
        assert!(copy_and_verify(
            &source,
            &wrong_hash,
            data.len() as u64,
            Some("00000000000000000000000000000000"),
            |_, _| {}
        )
        .is_err());
        let existing = dir.join("existing.iso");
        fs::write(&existing, b"original").unwrap();
        assert!(publish_iso(&destination, &existing).is_err());
        assert_eq!(fs::read(&existing).unwrap(), b"original");
        let published = dir.join("published.iso");
        publish_iso(&destination, &published).unwrap();
        assert_eq!(fs::read(&published).unwrap(), data);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn reader_finishing_before_writer_returns_buffer_is_not_an_error() {
        let dir = std::env::temp_dir().join(format!(
            "winslim-eof-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&dir).unwrap();
        let source = dir.join("source.iso");
        let destination = dir.join("destination.iso");
        let data = vec![0x5a; 1024];
        fs::write(&source, &data).unwrap();
        copy_and_verify(
            &source,
            &destination,
            data.len() as u64,
            None,
            |_, verifying| {
                if !verifying {
                    thread::sleep(Duration::from_millis(50));
                }
            },
        )
        .unwrap();
        assert_eq!(fs::read(&destination).unwrap(), data);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    #[cfg(target_os = "windows")]
    fn ventoy_is_reused_only_with_verified_data_and_boot_partitions() {
        let mut disk = Disk {
            number: 9,
            device_path: None,
            friendly_name: "USB".into(),
            serial_number: Some("ABC".into()),
            size: 32_000_000_000,
            bus_type: "USB".into(),
            is_boot: false,
            is_system: false,
            is_read_only: false,
            volumes: vec![
                Volume {
                    letter: Some("M".into()),
                    mount_path: None,
                    device_path: None,
                    label: Some("Ventoy".into()),
                    file_system: Some("exFAT".into()),
                    size: 31_000_000_000,
                    partition_number: 1,
                },
                Volume {
                    letter: None,
                    mount_path: None,
                    device_path: None,
                    label: Some("VTOYEFI".into()),
                    file_system: Some("FAT".into()),
                    size: 32 * 1024 * 1024,
                    partition_number: 2,
                },
            ],
        };
        assert_eq!(ventoy_data_location(&disk).unwrap().as_deref(), Some("M"));
        disk.volumes[0].label = Some("WinSlim USB".into());
        assert_eq!(ventoy_data_location(&disk).unwrap().as_deref(), Some("M"));
        disk.volumes[0].file_system = Some("FAT32".into());
        disk.volumes[1].letter = Some("\0".into());
        assert_eq!(ventoy_data_location(&disk).unwrap().as_deref(), Some("M"));
        assert_eq!(disk_label(&disk).matches("M:").count(), 1);
        disk.volumes[1].label = None;
        assert!(ventoy_data_location(&disk).is_err());
        disk.volumes.clear();
        assert!(ventoy_data_location(&disk).unwrap().is_none());
    }

    #[test]
    fn latest_iso_uses_publication_date_and_ignores_other_files() {
        let xml = r#"<rss xmlns:media="http://video.search.yahoo.com/mrss/"><channel>
          <item><title>/WinSlim11_old.iso</title><link>https://sourceforge.net/projects/winslim11-isos/files/WinSlim11_old.iso/download</link><pubDate>Wed, 23 Sep 2026 00:09:08 GMT</pubDate><media:content filesize="9311354880"/></item>
          <item><title>/WinSlim11_new.iso</title><link>https://sourceforge.net/projects/winslim11-isos/files/WinSlim11_new.iso/download</link><pubDate>Thu, 24 Sep 2026 00:09:08 GMT</pubDate><media:content filesize="9311354880"/></item>
          <item><title>/other.txt</title><link>https://sourceforge.net/projects/winslim11-isos/files/other.txt/download</link><pubDate>Fri, 25 Sep 2026 00:09:08 GMT</pubDate><media:content filesize="9311354880"/></item>
        </channel></rss>"#;
        assert_eq!(parse_latest(xml).unwrap().name, "WinSlim11_new.iso");
    }

    #[test]
    fn latest_iso_ignores_subfolders_and_requires_md5_algorithm() {
        let xml = r#"<rss xmlns:media="http://video.search.yahoo.com/mrss/"><channel>
          <item><title>/WinSlim11_root.iso</title><link>https://sourceforge.net/projects/winslim11-isos/files/WinSlim11_root.iso/download</link><pubDate>Wed, 23 Sep 2026 00:09:08 UT</pubDate><media:content filesize="9311354880"><media:hash algo="sha1">0123456789abcdef0123456789abcdef01234567</media:hash><media:hash algo="md5">4B7EE2A61AEC7E5BB0C1ACC19FC3A80D</media:hash></media:content></item>
          <item><title>/.rsync-partial/WinSlim11_partial.iso</title><link>https://sourceforge.net/projects/winslim11-isos/files/.rsync-partial/WinSlim11_partial.iso/download</link><pubDate>Thu, 24 Sep 2026 00:09:08 UT</pubDate><media:content filesize="9311354880"/></item>
        </channel></rss>"#;
        let iso = parse_latest(xml).unwrap();
        assert_eq!(iso.name, "WinSlim11_root.iso");
        assert_eq!(iso.md5.as_deref(), Some("4B7EE2A61AEC7E5BB0C1ACC19FC3A80D"));
        let sha1_only = xml.replace(
            r#"<media:hash algo="md5">4B7EE2A61AEC7E5BB0C1ACC19FC3A80D</media:hash>"#,
            "",
        );
        assert_eq!(parse_latest(&sha1_only).unwrap().md5, None);
    }

    #[test]
    fn uncached_read_back_hashes_whole_file() {
        let dir = std::env::temp_dir().join(format!(
            "winslim-uncached-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("copy.iso");
        // Tamaño no múltiplo del sector para comprobar el último bloque parcial.
        let data: Vec<u8> = (0usize..(CHUNK_SIZE * 2 + 4097))
            .map(|index| (index.wrapping_mul(31) % 253) as u8)
            .collect();
        fs::write(&path, &data).unwrap();
        let mut last = 0;
        let mut report = |read: u64| last = read;
        let (length, digest) = read_back_md5(&path, true, &mut report).unwrap();
        assert_eq!(length, data.len() as u64);
        assert_eq!(last, data.len() as u64);
        assert_eq!(digest, md5::compute(&data));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn stale_usb_copies_are_removed_without_touching_other_files() {
        let dir = std::env::temp_dir().join(format!(
            "winslim-stale-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&dir).unwrap();
        let stale = usb_copy_temp_path(&dir).unwrap();
        fs::write(&stale, b"copia interrumpida").unwrap();
        let kept = [
            dir.join("WinSlim11.iso"),
            dir.join(".winslim-copy-notas.txt"),
            dir.join("otra.part"),
        ];
        for path in &kept {
            fs::write(path, b"conservar").unwrap();
        }
        remove_stale_usb_copies(&dir);
        assert!(!stale.exists());
        assert!(kept.iter().all(|path| path.exists()));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn md5_mismatch_discards_the_downloaded_file() {
        let data = vec![7u8; 128 * 1024];
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let server_data = data.clone();
        let server = thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(15);
            // Petición 0: resolver el enlace; petición 1: la descarga completa.
            for request_number in 0..2 {
                let (mut stream, _) = loop {
                    match listener.accept() {
                        Ok(connection) => break connection,
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            assert!(
                                Instant::now() < deadline,
                                "faltó una petición HTTP de prueba"
                            );
                            thread::sleep(Duration::from_millis(10));
                        }
                        Err(error) => panic!("servidor de prueba: {error}"),
                    }
                };
                stream.set_nonblocking(false).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut request = Vec::new();
                let mut buffer = [0u8; 1024];
                while !request.windows(4).any(|bytes| bytes == b"\r\n\r\n") {
                    let count = stream.read(&mut buffer).unwrap();
                    assert!(count > 0);
                    request.extend_from_slice(&buffer[..count]);
                }
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    server_data.len()
                )
                .unwrap();
                if request_number == 1 {
                    stream.write_all(&server_data).unwrap();
                }
            }
        });
        let dir = std::env::temp_dir().join(format!(
            "winslim-md5-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let iso = Iso {
            name: "mismatch.iso".into(),
            url: format!("http://{address}/mismatch.iso"),
            size: data.len() as u64,
            md5: Some("0".repeat(32)),
            published: 0,
            archive_url: None,
        };
        let download_state = AtomicU8::new(DOWNLOAD_RUNNING);
        let error =
            download_iso_to(&iso, slint::Weak::default(), &dir, &download_state).unwrap_err();
        server.join().unwrap();
        assert!(error.contains("MD5"), "{error}");
        assert!(!dir.join("mismatch.iso.part").exists());
        assert!(!dir.join("mismatch.iso").exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    #[cfg(target_os = "windows")]
    fn changed_usb_identity_is_rejected() {
        let disk = Disk {
            number: 2,
            device_path: None,
            friendly_name: "USB".into(),
            serial_number: Some("A".into()),
            size: 16_000_000_000,
            bus_type: "USB".into(),
            is_boot: false,
            is_system: false,
            is_read_only: false,
            volumes: vec![],
        };
        let mut other = disk.clone();
        assert!(same_disk(&disk, &other));
        other.serial_number = Some("B".into());
        assert!(!same_disk(&disk, &other));
    }

    #[test]
    #[cfg(target_os = "windows")]
    fn free_space_check_uses_windows_api() {
        assert!(fs_free_bytes(&std::env::temp_dir()).unwrap() > 0);
    }

    #[test]
    #[cfg(target_os = "windows")]
    fn local_iso_on_target_usb_is_rejected() {
        let disk = Disk {
            number: 999,
            device_path: None,
            friendly_name: "USB".into(),
            serial_number: None,
            size: 32_000_000_000,
            bus_type: "USB".into(),
            is_boot: false,
            is_system: false,
            is_read_only: false,
            volumes: vec![Volume {
                letter: Some("E".into()),
                mount_path: None,
                device_path: None,
                label: None,
                file_system: Some("exFAT".into()),
                size: 32_000_000_000,
                partition_number: 1,
            }],
        };
        assert!(iso_on_selected_disk(Path::new("e:\\WinSlim.iso"), &disk));
        assert!(!iso_on_selected_disk(Path::new("C:\\WinSlim.iso"), &disk));
    }

    #[test]
    #[ignore = "requires SourceForge network access"]
    fn sourceforge_rss_is_readable() {
        let iso = fetch_latest().unwrap();
        assert!(iso.name.starts_with("WinSlim"));
        assert!(iso.size > 1_000_000_000);
        let url = resolve_download(&iso).unwrap();
        let response = ureq::head(&url).call().unwrap();
        assert_eq!(
            response
                .header("Content-Length")
                .unwrap()
                .parse::<u64>()
                .unwrap(),
            iso.size
        );
    }

    #[test]
    #[ignore = "requires SourceForge network access"]
    fn sourceforge_supports_resume() {
        let iso = fetch_latest().unwrap();
        let url = resolve_download(&iso).unwrap();
        let response = ureq::get(&url)
            .set("Range", "bytes=1024-2047")
            .set("User-Agent", "WinSlimUsbCreator/0.1")
            .call()
            .unwrap();
        assert_eq!(response.status(), 206);
        assert!(response
            .header("Content-Range")
            .unwrap()
            .starts_with("bytes 1024-2047/"));
    }

    #[test]
    #[ignore = "requires network access to the alternative download"]
    fn alternative_availability_is_reported() {
        println!("{:?}", fetch_available_alternative_link());
    }

    /// Descarga real integrada (fuentes + tramos) que se cancela a los 25 s:
    /// no deben quedar ni el `.part` ni su tabla de tramos.
    #[test]
    #[ignore = "downloads from the real servers"]
    fn real_download_cancels_cleanly() {
        let iso = fetch_latest().unwrap();
        let dir = std::env::temp_dir().join(format!(
            "winslim-real-cancel-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let state = Arc::new(AtomicU8::new(DOWNLOAD_RUNNING));
        let canceller = {
            let state = state.clone();
            thread::spawn(move || {
                thread::sleep(Duration::from_secs(25));
                state.store(DOWNLOAD_CANCELLED, Ordering::Release);
            })
        };
        let result = download_iso_to(&iso, slint::Weak::default(), &dir, &state);
        canceller.join().unwrap();
        assert!(is_cancellation(&result.err().unwrap()));
        let part = dir.join(format!("{}.part", iso.name));
        assert!(!part.exists());
        assert!(!segmented::state_path(&part).exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    #[cfg(target_os = "windows")]
    fn bundled_ventoy_archive_is_valid() {
        let exe = ventoy_exe().unwrap();
        assert!(exe.exists());
        assert!(exe.parent().unwrap().join("ventoy").exists());
    }

    #[test]
    #[ignore = "depends on Windows disk inventory"]
    fn usb_enumeration_is_readable() {
        let found = disks().unwrap();
        for disk in &found {
            println!("{}", disk_label(disk));
            for volume in &disk.volumes {
                println!(
                    "    particion={} letra={:?} etiqueta={:?} fs={:?} bytes={}",
                    volume.partition_number,
                    volume.letter,
                    volume.label,
                    volume.file_system,
                    volume.size
                );
            }
            println!(
                "    serie={:?} solo_lectura={} ventoy={:?}",
                disk.serial_number,
                disk.is_read_only,
                ventoy_data_location(disk)
            );
        }
        assert!(found
            .iter()
            .all(|disk| disk.bus_type == "USB" && !disk.is_boot && !disk.is_system));
        let again = disks().unwrap();
        assert_eq!(found.len(), again.len());
        assert!(found
            .iter()
            .zip(&again)
            .all(|(first, second)| same_disk(first, second)));
    }
}
