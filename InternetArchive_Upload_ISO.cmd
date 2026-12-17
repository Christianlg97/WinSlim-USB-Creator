@echo off
setlocal EnableExtensions DisableDelayedExpansion
chcp 65001 >nul
title WinSlim - Internet Archive ISO Upload

rem ============================================================
rem RUTA DEL SCRIPT
rem ============================================================

cd /d "%~dp0"

echo.
echo [BOOT] Iniciando WinSlim Internet Archive ISO Upload...
echo.

rem ============================================================
rem CONFIGURACION INTERNET ARCHIVE
rem
rem Mirror gratuito de SourceForge. La subida usa la API S3 de
rem Internet Archive por HTTPS, asi que no depende del servicio
rem SSH de SourceForge.
rem
rem Cada ISO va a su propio item, con el nombre de la ISO sin
rem extension como identificador:
rem
rem   https://archive.org/details/<identificador>
rem   https://archive.org/download/<identificador>/<ISO>
rem
rem El segundo enlace es el que se publica en la release
rem IArchive del repositorio WinSlim_Mirroring: WinSlim USB
rem Creator lo usa como respaldo de SourceForge en la descarga
rem directa.
rem ============================================================

set "IA_S3=https://s3.us.archive.org"
set "IA_MEDIATYPE=software"
set "IA_COLLECTION=open_source_software"
set "IA_DESCRIPTION=Mirror de https://sourceforge.net/projects/winslim11-isos/"
set "IA_KEYS_URL=https://archive.org/account/s3.php"

rem Claves S3 guardadas cifradas con DPAPI: solo las puede leer
rem este mismo usuario de Windows en este mismo equipo.
set "IA_KEYS_DIR=%LOCALAPPDATA%\WinSlim"
set "IA_KEYS_FILE=%IA_KEYS_DIR%\InternetArchive_S3.key"
set "IA_KEYS_TMP="

rem Subida multiparte: Internet Archive limita la velocidad de cada
rem conexion, asi que la ISO se envia en partes por varias
rem conexiones a la vez (maximo 16). Si Internet Archive pide menos
rem (503 SlowDown), el motor baja solo el numero de conexiones.
set "IA_PARALLEL=16"
set "IA_PART_MB=64"

rem Diario de partes enviadas, para reanudar una subida cortada.
set "IA_JOURNAL_DIR=%LOCALAPPDATA%\WinSlim\IA_Uploads"

set "CURL=%SystemRoot%\System32\curl.exe"
set "IA_UPLOADER=%~dp0InternetArchive_Upload_ISO.ps1"

rem ============================================================
rem CABECERA
rem ============================================================

echo ============================================================
echo            WinSlim - Internet Archive ISO Upload
echo ============================================================
echo.
echo Servidor   : %IA_S3%
echo Coleccion  : %IA_COLLECTION%
echo Conexiones : %IA_PARALLEL% (partes de %IA_PART_MB% MiB)
echo.
echo ============================================================
echo.

rem ============================================================
rem COMPROBAR DEPENDENCIAS
rem
rem curl.exe y PowerShell vienen incluidos en Windows 10/11.
rem ============================================================

echo [INFO] Comprobando dependencias...
echo.

if not exist "%CURL%" (
    echo ============================================================
    echo [ERROR] No se encontro curl.exe
    echo ============================================================
    echo.
    echo Ruta esperada:
    echo   %CURL%
    echo.
    echo curl.exe viene incluido en Windows 10 1803 y posteriores.
    echo.
    goto END
)

where powershell.exe >nul 2>&1

if errorlevel 1 (
    echo ============================================================
    echo [ERROR] No se encontro PowerShell.
    echo ============================================================
    echo.
    goto END
)

if not exist "%IA_UPLOADER%" (
    echo ============================================================
    echo [ERROR] Falta el motor de subida.
    echo ============================================================
    echo.
    echo Debe estar junto a este CMD:
    echo   %IA_UPLOADER%
    echo.
    goto END
)

echo [OK] curl encontrado.
echo [OK] PowerShell encontrado.
echo [OK] Motor de subida encontrado.
echo.

rem ============================================================
rem BUSCAR ISOS JUNTO AL SCRIPT
rem ============================================================

dir /b /a-d "%~dp0*.iso" >nul 2>&1

if errorlevel 1 (
    echo ============================================================
    echo [ERROR] No se encontro ninguna ISO.
    echo ============================================================
    echo.
    echo Coloca una ISO en la misma carpeta que este CMD:
    echo.
    echo   %~dp0
    echo.
    goto END
)

echo ============================================================
echo ISO encontradas
echo ============================================================
echo.

for %%F in ("%~dp0*.iso") do (
    if exist "%%~fF" (
        echo   %%~nxF
    )
)

echo.

rem ============================================================
rem CLAVES S3
rem
rem Se intentan, por orden, las claves guardadas y las escritas
rem por el usuario. Nunca se guardan en el repositorio.
rem ============================================================

if not exist "%IA_KEYS_FILE%" goto ASK_KEYS

set "IA_KEYS_READ=%IA_KEYS_FILE%"
call :READ_KEYS

if not defined IA_AUTH (
    echo [AVISO] No se pudieron leer las claves guardadas.
    echo         Se pediran de nuevo.
    echo.
    del /f /q "%IA_KEYS_FILE%" >nul 2>&1
    goto ASK_KEYS
)

set "IA_KEYS_SOURCE=saved"

echo [OK] Claves S3 cargadas desde:
echo   %IA_KEYS_FILE%
echo.

goto CHECK_KEYS


:ASK_KEYS

echo ============================================================
echo Claves S3 de Internet Archive
echo ============================================================
echo.
echo Con la sesion iniciada en archive.org, consiguelas en:
echo.
echo   %IA_KEYS_URL%
echo.
echo La clave secreta no se muestra mientras se escribe.
echo.

set "IA_KEYS_SOURCE=typed"
set "IA_KEYS_TMP=%TEMP%\WinSlim_IA_%RANDOM%_%RANDOM%.key"

powershell.exe -NoProfile -ExecutionPolicy Bypass -Command ^
    "try {" ^
    "  $a = ([string](Read-Host 'Access key')).Trim();" ^
    "  $s = Read-Host 'Secret key' -AsSecureString;" ^
    "  $b = [Runtime.InteropServices.Marshal]::SecureStringToBSTR($s);" ^
    "  $p = ([string][Runtime.InteropServices.Marshal]::PtrToStringBSTR($b)).Trim();" ^
    "  [Runtime.InteropServices.Marshal]::ZeroFreeBSTR($b)" ^
    "} catch { exit 1 };" ^
    "if ($a -notmatch '^[A-Za-z0-9]+$' -or $p -notmatch '^[A-Za-z0-9]+$') { exit 1 };" ^
    "ConvertTo-SecureString -String ($a + ':' + $p) -AsPlainText -Force | ConvertFrom-SecureString | Set-Content -LiteralPath $env:IA_KEYS_TMP -Encoding Ascii"

if errorlevel 1 (
    echo.
    echo [ERROR] Las claves deben contener solo letras y numeros.
    echo.
    del /f /q "%IA_KEYS_TMP%" >nul 2>&1
    goto KEYS_RETRY
)

set "IA_KEYS_READ=%IA_KEYS_TMP%"
call :READ_KEYS

if not defined IA_AUTH (
    echo.
    echo [ERROR] No se pudieron procesar las claves.
    echo.
    del /f /q "%IA_KEYS_TMP%" >nul 2>&1
    goto KEYS_RETRY
)

echo.


rem ============================================================
rem VALIDAR CLAVES
rem
rem GET / de la API S3 responde 403 si las claves no existen.
rem ============================================================

:CHECK_KEYS

echo [INFO] Comprobando las claves con Internet Archive...
echo.

set "IA_HTTP="

for /f "usebackq delims=" %%C in (`%CURL% -s -o nul -w "%%{http_code}" --connect-timeout 30 --max-time 60 -H "authorization: LOW %IA_AUTH%" "%IA_S3%/"`) do set "IA_HTTP=%%C"

if not defined IA_HTTP set "IA_HTTP=000"

if "%IA_HTTP%"=="200" goto KEYS_VALID

if not "%IA_HTTP%"=="403" goto KEYS_NETWORK_ERROR

echo ============================================================
echo [ERROR] Internet Archive ha rechazado las claves S3.
echo ============================================================
echo.

if "%IA_KEYS_SOURCE%"=="saved" (
    echo Se borran las claves guardadas.
    echo.
    del /f /q "%IA_KEYS_FILE%" >nul 2>&1
    goto ASK_KEYS
)

del /f /q "%IA_KEYS_TMP%" >nul 2>&1

goto KEYS_RETRY


:KEYS_NETWORK_ERROR

echo ============================================================
echo [ERROR] No se pudo contactar con Internet Archive.
echo ============================================================
echo.
echo Respuesta HTTP: %IA_HTTP%
echo.

choice /C RS /N /M "Pulsa R para reintentar o S para salir: "

if errorlevel 2 goto END

echo.
goto CHECK_KEYS


:KEYS_RETRY

choice /C RS /N /M "Pulsa R para volver a escribirlas o S para salir: "

if errorlevel 2 goto END

echo.
goto ASK_KEYS


:KEYS_VALID

echo [OK] Claves S3 aceptadas.
echo.

if not "%IA_KEYS_SOURCE%"=="typed" goto KEYS_READY

choice /C SN /N /M "Guardar las claves cifradas en este equipo para la proxima vez? [S/N]: "

if errorlevel 2 goto KEYS_DISCARD

if not exist "%IA_KEYS_DIR%" (
    mkdir "%IA_KEYS_DIR%"
)

move /y "%IA_KEYS_TMP%" "%IA_KEYS_FILE%" >nul 2>&1

if errorlevel 1 (
    echo.
    echo [AVISO] No se pudieron guardar las claves.
    echo.
    goto KEYS_DISCARD
)

set "IA_KEYS_TMP="

echo.
echo [OK] Claves guardadas cifradas en:
echo   %IA_KEYS_FILE%
echo.
echo Para olvidarlas, borra ese archivo.
echo.

goto KEYS_READY


:KEYS_DISCARD

del /f /q "%IA_KEYS_TMP%" >nul 2>&1
set "IA_KEYS_TMP="

echo.


:KEYS_READY

rem ============================================================
rem SUBIR TODAS LAS ISOS
rem ============================================================

for %%F in ("%~dp0*.iso") do (
    if exist "%%~fF" (
        call :UPLOAD_ISO "%%~fF"

        if errorlevel 1 (
            echo.
            echo ============================================================
            echo [ERROR] La transferencia se ha detenido.
            echo ============================================================
            echo.
            echo Archivo:
            echo   %%~nxF
            echo.
            echo Puedes volver a ejecutar este script: continuara la
            echo subida sin repetir las partes ya enviadas.
            echo.
            goto END
        )
    )
)

echo.
echo ============================================================
echo                 SUBIDA FINALIZADA
echo ============================================================
echo.

goto END


rem ============================================================
rem SUBRUTINA: LEER CLAVES CIFRADAS
rem
rem Entrada : IA_KEYS_READ  (archivo cifrado con DPAPI)
rem Salida  : IA_AUTH       (access:secret, vacio si no es valido)
rem ============================================================

:READ_KEYS

set "IA_AUTH="

for /f "usebackq delims=" %%K in (`powershell.exe -NoProfile -ExecutionPolicy Bypass -Command "try { $s = Get-Content -LiteralPath $env:IA_KEYS_READ -ErrorAction Stop | ConvertTo-SecureString -ErrorAction Stop; $b = [Runtime.InteropServices.Marshal]::SecureStringToBSTR($s); $v = [Runtime.InteropServices.Marshal]::PtrToStringBSTR($b); [Runtime.InteropServices.Marshal]::ZeroFreeBSTR($b); if ($v -match '^[A-Za-z0-9]+:[A-Za-z0-9]+$') { $v } } catch { }"`) do set "IA_AUTH=%%K"

exit /b 0


rem ============================================================
rem SUBRUTINA DE SUBIDA
rem ============================================================

:UPLOAD_ISO

set "LOCAL_ISO=%~f1"
set "ISO_NAME=%~nx1"
set "ISO_SIZE=%~z1"
set "IA_ID=%~n1"

echo.
echo ============================================================
echo Preparando ISO
echo ============================================================
echo.
echo Archivo:
echo   %ISO_NAME%
echo.
echo Tamano:
echo   %ISO_SIZE% bytes
echo.
echo Identificador en Internet Archive:
echo   %IA_ID%
echo.

rem ============================================================
rem VALIDAR NOMBRE
rem
rem El identificador de Internet Archive solo admite letras,
rem numeros, punto, guion y guion bajo (maximo 100 caracteres).
rem ============================================================

powershell.exe -NoProfile -ExecutionPolicy Bypass -Command ^
    "if ($env:IA_ID -match '^[A-Za-z0-9][A-Za-z0-9._-]{0,99}$') { exit 0 } else { exit 1 }"

if errorlevel 1 (
    echo ============================================================
    echo [ERROR] Nombre de ISO no valido para Internet Archive.
    echo ============================================================
    echo.
    echo Usa solo letras, numeros, punto, guion y guion bajo,
    echo con un maximo de 100 caracteres sin la extension.
    echo.
    exit /b 1
)

rem ============================================================
rem COMPROBAR SI EL ITEM YA EXISTE
rem
rem NEW    : el item no existe
rem DONE   : el item ya contiene esta ISO con el mismo tamano
rem EXISTS : el item existe pero aun no muestra la ISO
rem ERROR  : no se pudo consultar
rem ============================================================

echo [INFO] Consultando el item en Internet Archive...
echo.

set "IA_STATE="

for /f "usebackq delims=" %%S in (`powershell.exe -NoProfile -ExecutionPolicy Bypass -Command "try { [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12; $m = Invoke-RestMethod -Uri ('https://archive.org/metadata/' + $env:IA_ID) -TimeoutSec 60; if (-not $m.metadata) { 'NEW' } elseif (@($m.files | Where-Object { $_.name -eq $env:ISO_NAME -and [int64]$_.size -eq [int64]$env:ISO_SIZE }).Count -gt 0) { 'DONE' } else { 'EXISTS' } } catch { 'ERROR' }"`) do set "IA_STATE=%%S"

if "%IA_STATE%"=="DONE" goto STATE_DONE
if exist "%IA_JOURNAL_DIR%\%IA_ID%.json" goto STATE_RESUME
if "%IA_STATE%"=="NEW" goto STATE_NEW
if "%IA_STATE%"=="EXISTS" goto STATE_EXISTS

echo [AVISO] No se pudo consultar el item.
echo         Se intentara subir igualmente.
echo.

goto STATE_READY


:STATE_DONE

echo [OK] Esta ISO ya esta subida en Internet Archive.
echo.

goto UPLOAD_LINKS


:STATE_RESUME

echo [INFO] Hay una subida anterior sin terminar: se continuara.
echo.

goto STATE_READY


:STATE_NEW

echo [OK] El item no existe: se creara al subir la ISO.
echo.

goto STATE_READY


:STATE_EXISTS

echo [AVISO] El item ya existe pero todavia no muestra esta ISO.
echo.
echo Si la subiste hace poco, puede que Internet Archive aun
echo la este procesando. Revisa su estado en:
echo.
echo   https://archive.org/history/%IA_ID%
echo.

choice /C SN /N /M "Subirla de nuevo? [S/N]: "

if errorlevel 2 (
    echo.
    echo [INFO] Se omite esta ISO.
    echo.
    exit /b 0
)

echo.


:STATE_READY

rem ============================================================
rem MD5
rem
rem Al terminar, el motor de subida lo compara con el MD5 que
rem calcula Internet Archive del archivo publicado.
rem ============================================================

echo [INFO] Calculando MD5 de la ISO. Puede tardar un minuto...
echo.

set "ISO_MD5="

for /f "usebackq delims=" %%H in (`powershell.exe -NoProfile -ExecutionPolicy Bypass -Command "$f = [IO.FileStream]::new($env:LOCAL_ISO, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::Read, 4MB); try { $h = [Security.Cryptography.MD5]::Create().ComputeHash($f) } finally { $f.Dispose() }; ([BitConverter]::ToString($h) -replace '-', '').ToLower()"`) do set "ISO_MD5=%%H"

if not defined ISO_MD5 (
    echo ============================================================
    echo [ERROR] No se pudo calcular el MD5 de la ISO.
    echo ============================================================
    echo.
    exit /b 1
)

echo [OK] MD5:
echo   %ISO_MD5%
echo.

rem ============================================================
rem SUBIDA
rem
rem InternetArchive_Upload_ISO.ps1 envia la ISO como subida
rem multiparte S3 por IA_PARALLEL conexiones a la vez y apunta
rem cada parte confirmada en IA_JOURNAL_DIR para poder reanudar.
rem
rem Al crear el item envia:
rem
rem x-archive-auto-make-bucket
rem   Crea el item si no existe.
rem
rem x-archive-size-hint
rem   Tamano previsto, para que el item se cree en un servidor
rem   con espacio suficiente.
rem
rem x-archive-queue-derive:0
rem   No genera derivados: una ISO no los necesita.
rem ============================================================

echo ============================================================
echo Subiendo ISO a Internet Archive
echo ============================================================
echo.
echo Archivo:
echo   %ISO_NAME%
echo.
echo Destino:
echo   %IA_S3%/%IA_ID%/%ISO_NAME%
echo.
echo ============================================================
echo.

powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%IA_UPLOADER%"

set "UPLOAD_RESULT=%ERRORLEVEL%"

echo.

if not "%UPLOAD_RESULT%"=="0" (
    echo ============================================================
    echo [ERROR] La subida termino con errores.
    echo ============================================================
    echo.
    echo Archivo:
    echo   %ISO_NAME%
    echo.
    exit /b 1
)

echo ============================================================
echo [OK] ISO subida correctamente
echo ============================================================
echo.
echo Si el enlace de descarga responde 404, Internet Archive aun
echo la esta procesando. Estado del procesado:
echo.
echo   https://archive.org/history/%IA_ID%
echo.


:UPLOAD_LINKS

echo Pagina del item:
echo   https://archive.org/details/%IA_ID%
echo.
echo Descarga directa:
echo   https://archive.org/download/%IA_ID%/%ISO_NAME%
echo.
echo Para que WinSlim USB Creator la use como respaldo de
echo SourceForge en la descarga directa, pon el enlace de
echo descarga directa como UNICO enlace https:// en la release
echo IArchive del repositorio WinSlim_Mirroring. La app la
echo ofrece cuando SourceForge no lista ni sirve la ISO; si es
echo la misma ISO que lista SourceForge, tambien la usa si
echo SourceForge deja de responder durante la descarga.
echo.

exit /b 0


rem ============================================================
rem FINAL
rem ============================================================

:END

if defined IA_KEYS_TMP (
    if exist "%IA_KEYS_TMP%" (
        del /f /q "%IA_KEYS_TMP%" >nul 2>&1
    )
)

echo.
echo ============================================================
echo Fin del proceso.
echo ============================================================
echo.

pause

endlocal
