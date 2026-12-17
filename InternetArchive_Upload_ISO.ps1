# ============================================================
# WinSlim - Subida multiparte en paralelo a Internet Archive
#
# Lo invoca InternetArchive_Upload_ISO.cmd, que valida las claves,
# calcula el MD5 y le pasa los datos por variables de entorno:
#
#   IA_AUTH         access:secret
#   LOCAL_ISO       ruta completa de la ISO
#   ISO_NAME        nombre del archivo
#   ISO_SIZE        tamano en bytes
#   ISO_MD5         MD5 en hexadecimal
#   IA_ID           identificador del item
#   IA_MEDIATYPE    IA_COLLECTION    IA_DESCRIPTION
#   IA_PARALLEL     conexiones simultaneas (1-16)
#   IA_PART_MB      tamano de cada parte en MiB (minimo 5)
#   IA_S3           endpoint S3 (por defecto https://s3.us.archive.org)
#   IA_VERIFY_MINUTES  espera maxima para comprobar el MD5 publicado
#                      (por defecto 20; 0 = no comprobar)
#
# Internet Archive limita la velocidad de cada conexion, asi que
# una sola subida (PUT) es muy lenta. Aqui la ISO se envia como
# subida multiparte S3: partes independientes en paralelo.
#
# Cada parte confirmada se apunta en un diario. Si la subida se
# corta, al volver a ejecutar el script continua donde se quedo.
#
# Codigos de salida: 0 = subida completada, 1 = error.
# ============================================================

$ErrorActionPreference = 'Stop'

$source = @'
using System;
using System.IO;
using System.Net;
using System.Security.Cryptography;
using System.Text;
using System.Threading;
using System.Threading.Tasks;

namespace WinSlimIA
{
    public sealed class HttpResult
    {
        public int Status;
        public string Body;
        public string Error;
    }

    public static class Http
    {
        public static HttpResult Send(string method, string url, string auth, string[] headers, string body, int timeoutSeconds)
        {
            HttpResult result = new HttpResult();
            try
            {
                HttpWebRequest request = Create(method, url, auth, headers, timeoutSeconds);
                byte[] data = body == null ? new byte[0] : Encoding.UTF8.GetBytes(body);
                if (method != "GET")
                {
                    request.ContentLength = data.Length;
                    using (Stream output = request.GetRequestStream())
                    {
                        output.Write(data, 0, data.Length);
                    }
                }
                using (HttpWebResponse response = (HttpWebResponse)request.GetResponse())
                {
                    Fill(result, response);
                }
            }
            catch (WebException e)
            {
                if (e.Response != null)
                {
                    using (HttpWebResponse response = (HttpWebResponse)e.Response)
                    {
                        Fill(result, response);
                    }
                }
                else
                {
                    result.Error = e.Message;
                }
            }
            catch (Exception e)
            {
                result.Error = e.Message;
            }
            return result;
        }

        internal static HttpWebRequest Create(string method, string url, string auth, string[] headers, int timeoutSeconds)
        {
            HttpWebRequest request = (HttpWebRequest)WebRequest.Create(url);
            request.Method = method;
            request.AllowAutoRedirect = false;
            request.AllowWriteStreamBuffering = false;
            request.KeepAlive = true;
            request.Timeout = timeoutSeconds * 1000;
            request.ReadWriteTimeout = 300000;
            request.UserAgent = "WinSlim-IA-Uploader/1.0";
            if (auth != null)
            {
                request.Headers["Authorization"] = auth;
            }
            if (headers != null)
            {
                foreach (string header in headers)
                {
                    int colon = header.IndexOf(':');
                    string name = header.Substring(0, colon).Trim();
                    string value = header.Substring(colon + 1).Trim();
                    if (string.Equals(name, "Content-Type", StringComparison.OrdinalIgnoreCase))
                    {
                        request.ContentType = value;
                    }
                    else
                    {
                        request.Headers[name] = value;
                    }
                }
            }
            return request;
        }

        internal static void Fill(HttpResult result, HttpWebResponse response)
        {
            result.Status = (int)response.StatusCode;
            using (StreamReader reader = new StreamReader(response.GetResponseStream(), Encoding.UTF8))
            {
                result.Body = reader.ReadToEnd();
            }
        }

        public static string Shorten(string text)
        {
            if (string.IsNullOrEmpty(text))
            {
                return "";
            }
            text = text.Replace("\r", " ").Replace("\n", " ").Trim();
            return text.Length > 300 ? text.Substring(0, 300) + "..." : text;
        }
    }

    // Una parte de la subida multiparte. Lee su tramo de la ISO, lo
    // envia en un hilo propio y calcula su MD5 mientras lo envia.
    public sealed class PartUpload
    {
        public int Number;
        public long Offset;
        public long Length;
        public long Sent;
        public int Status;
        public string Md5;
        public string Error;
        public volatile bool Done;

        private volatile HttpWebRequest request;
        private volatile bool cancelled;

        public void Start(string url, string auth, string path)
        {
            Task.Factory.StartNew(() => Run(url, auth, path), TaskCreationOptions.LongRunning);
        }

        public void Cancel()
        {
            cancelled = true;
            HttpWebRequest current = request;
            if (current != null)
            {
                current.Abort();
            }
        }

        private void Run(string url, string auth, string path)
        {
            try
            {
                // 3 h para recibir la respuesta; ReadWriteTimeout corta
                // la parte si el envio se detiene 5 minutos.
                request = Http.Create("PUT", url, auth, null, 10800);
                request.ContentLength = Length;
                byte[] buffer = new byte[1 << 20];
                using (MD5 md5 = MD5.Create())
                using (FileStream file = new FileStream(path, FileMode.Open, FileAccess.Read, FileShare.Read, 1 << 20, FileOptions.SequentialScan))
                {
                    file.Seek(Offset, SeekOrigin.Begin);
                    using (Stream output = request.GetRequestStream())
                    {
                        long remaining = Length;
                        while (remaining > 0)
                        {
                            if (cancelled)
                            {
                                throw new OperationCanceledException();
                            }
                            int read = file.Read(buffer, 0, (int)Math.Min(buffer.Length, remaining));
                            if (read <= 0)
                            {
                                throw new IOException("Fin de archivo inesperado");
                            }
                            md5.TransformBlock(buffer, 0, read, null, 0);
                            output.Write(buffer, 0, read);
                            remaining -= read;
                            Interlocked.Add(ref Sent, read);
                        }
                    }
                    md5.TransformFinalBlock(new byte[0], 0, 0);
                    string hex = BitConverter.ToString(md5.Hash).Replace("-", "").ToLowerInvariant();
                    HttpResult result = new HttpResult();
                    using (HttpWebResponse response = (HttpWebResponse)request.GetResponse())
                    {
                        Http.Fill(result, response);
                    }
                    Status = result.Status;
                    if (Status >= 200 && Status < 300)
                    {
                        Md5 = hex;
                    }
                    else
                    {
                        Error = "HTTP " + Status + ": " + Http.Shorten(result.Body);
                    }
                }
            }
            catch (WebException e)
            {
                if (e.Response != null)
                {
                    HttpResult result = new HttpResult();
                    try
                    {
                        using (HttpWebResponse response = (HttpWebResponse)e.Response)
                        {
                            Http.Fill(result, response);
                        }
                    }
                    catch (Exception)
                    {
                    }
                    Status = result.Status;
                    Error = "HTTP " + result.Status + ": " + Http.Shorten(result.Body);
                }
                else
                {
                    Error = cancelled ? "cancelada" : e.Message;
                }
            }
            catch (Exception e)
            {
                Error = cancelled ? "cancelada" : e.Message;
            }
            finally
            {
                Done = true;
            }
        }
    }
}
'@

function Write-Line([string]$text) {
    [Console]::WriteLine($text)
}

function Format-Duration([double]$seconds) {
    if ($seconds -lt 0 -or [double]::IsInfinity($seconds) -or [double]::IsNaN($seconds)) {
        return '--:--'
    }
    $span = [TimeSpan]::FromSeconds([Math]::Round($seconds))
    if ($span.TotalHours -ge 1) {
        return '{0}h {1:00}m' -f [Math]::Floor($span.TotalHours), $span.Minutes
    }
    return '{0:00}m {1:00}s' -f $span.Minutes, $span.Seconds
}

function Save-Journal {
    $parts = @(
        $script:done.Keys | Sort-Object | ForEach-Object {
            [pscustomobject]@{ N = $_; Md5 = $script:done[$_] }
        }
    )
    $data = [pscustomobject]@{
        Identifier = $id
        Name       = $name
        Size       = $size
        Stamp      = $stamp
        PartSize   = $partSize
        UploadId   = $script:uploadId
        Parts      = $parts
    }
    $temporary = $journal + '.tmp'
    $data | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath $temporary -Encoding Ascii
    Move-Item -LiteralPath $temporary -Destination $journal -Force
}

function Remove-Journal {
    if (Test-Path -LiteralPath $journal) {
        Remove-Item -LiteralPath $journal -Force
    }
}

# Repite una peticion ante errores temporales (red, 5xx, 429).
function Invoke-WithRetry([string]$method, [string]$requestUrl, [string[]]$headers, [string]$body, [int]$timeout, [string]$what) {
    for ($attempt = 1; $attempt -le 6; $attempt++) {
        $result = [WinSlimIA.Http]::Send($method, $requestUrl, $auth, $headers, $body, $timeout)
        $temporary = (-not $result.Status) -or $result.Status -ge 500 -or $result.Status -eq 429
        if (-not $temporary) {
            return $result
        }
        $wait = [Math]::Min(300, 15 * [Math]::Pow(2, $attempt - 1))
        $reason = if ($result.Status) { 'HTTP ' + $result.Status } else { $result.Error }
        Write-Line ('[AVISO] {0}: {1}. Reintento {2} de 5 en {3} s...' -f $what, $reason, $attempt, $wait)
        if ($attempt -lt 6) {
            Start-Sleep -Seconds $wait
        }
    }
    return $result
}

# ------------------------------------------------------------
# Datos de entrada
# ------------------------------------------------------------

$auth = 'LOW ' + $env:IA_AUTH
$path = $env:LOCAL_ISO
$name = $env:ISO_NAME
$id = $env:IA_ID
$size = [int64]$env:ISO_SIZE
$expectedMd5 = "$env:ISO_MD5".ToLowerInvariant()

$parallel = 8
if ($env:IA_PARALLEL -match '^\d+$') {
    $parallel = [Math]::Max(1, [Math]::Min(16, [int]$env:IA_PARALLEL))
}

$partMiB = 64
if ($env:IA_PART_MB -match '^\d+$') {
    $partMiB = [Math]::Max(5, [Math]::Min(1024, [int]$env:IA_PART_MB))
}

$verifyMinutes = 20
if ($env:IA_VERIFY_MINUTES -match '^\d+$') {
    $verifyMinutes = [int]$env:IA_VERIFY_MINUTES
}

$endpoint = 'https://s3.us.archive.org'
if ($env:IA_S3) {
    $endpoint = $env:IA_S3.TrimEnd('/')
}

$partSize = [int64]$partMiB * 1MB
$partCount = [int][Math]::Ceiling($size / $partSize)
$stamp = (Get-Item -LiteralPath $path).LastWriteTimeUtc.Ticks
$url = $endpoint + '/' + $id + '/' + $name

$journalDir = Join-Path $env:LOCALAPPDATA 'WinSlim\IA_Uploads'
$journal = Join-Path $journalDir ($id + '.json')

if (-not (Test-Path -LiteralPath $journalDir)) {
    New-Item -ItemType Directory -Path $journalDir -Force | Out-Null
}

Add-Type -TypeDefinition $source -Language CSharp

[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
[Net.ServicePointManager]::DefaultConnectionLimit = 64
[Net.ServicePointManager]::Expect100Continue = $true

# ------------------------------------------------------------
# Reanudar o iniciar la subida multiparte
# ------------------------------------------------------------

$script:done = @{}
$script:uploadId = $null

if (Test-Path -LiteralPath $journal) {
    try {
        $saved = Get-Content -LiteralPath $journal -Raw | ConvertFrom-Json
        if ($saved.Name -eq $name -and [int64]$saved.Size -eq $size -and [int64]$saved.Stamp -eq $stamp -and [int64]$saved.PartSize -eq $partSize -and $saved.UploadId) {
            $script:uploadId = [string]$saved.UploadId
            foreach ($part in @($saved.Parts)) {
                if ($part -and $part.Md5) {
                    $script:done[[int]$part.N] = [string]$part.Md5
                }
            }
            Write-Line ('[OK] Se reanuda la subida anterior: {0} de {1} partes ya enviadas.' -f $script:done.Count, $partCount)
        } else {
            Write-Line '[INFO] La subida anterior no corresponde a esta ISO o a esta configuracion: se empieza de nuevo.'
            Remove-Journal
        }
    } catch {
        Write-Line '[AVISO] No se pudo leer el diario de la subida anterior: se empieza de nuevo.'
        Remove-Journal
    }
    Write-Line ''
}

if (-not $script:uploadId) {
    $initHeaders = @(
        'x-archive-auto-make-bucket:1',
        'x-amz-auto-make-bucket:1',
        ('x-archive-size-hint:' + $size),
        'x-archive-queue-derive:0',
        ('x-archive-meta-mediatype:' + $env:IA_MEDIATYPE),
        ('x-archive-meta01-collection:' + $env:IA_COLLECTION),
        ('x-archive-meta-title:' + $id),
        ('x-archive-meta-description:' + $env:IA_DESCRIPTION)
    )
    Write-Line '[INFO] Iniciando subida multiparte...'
    $result = Invoke-WithRetry 'POST' ($url + '?uploads') $initHeaders $null 300 'Inicio de la subida'
    if ($result.Status -lt 200 -or $result.Status -ge 300 -or $result.Body -notmatch '<UploadId>([^<]+)</UploadId>') {
        Write-Line ''
        Write-Line '[ERROR] Internet Archive no inicio la subida multiparte.'
        if ($result.Status) { Write-Line ('  HTTP ' + $result.Status) }
        if ($result.Body) { Write-Line ('  ' + [WinSlimIA.Http]::Shorten($result.Body)) }
        if ($result.Error) { Write-Line ('  ' + $result.Error) }
        exit 1
    }
    $script:uploadId = $Matches[1]
    Save-Journal
    Write-Line '[OK] Subida iniciada.'
    Write-Line ''
}

$partUrlBase = $url + '?uploadId=' + [Uri]::EscapeDataString($script:uploadId) + '&partNumber='

# ------------------------------------------------------------
# Envio de las partes en paralelo
# ------------------------------------------------------------

Write-Line ('Partes     : {0} de {1} MiB' -f $partCount, $partMiB)
Write-Line ('Conexiones : {0}' -f $parallel)
Write-Line ''

$pending = New-Object 'System.Collections.Generic.List[int]'
for ($n = 1; $n -le $partCount; $n++) {
    if (-not $script:done.ContainsKey($n)) {
        $pending.Add($n)
    }
}

$doneBytes = [int64]0
foreach ($n in $script:done.Keys) {
    $doneBytes += [Math]::Min($partSize, $size - ([int64]($n - 1) * $partSize))
}

$active = @{}
$attempts = @{}
$notBefore = @{}
$sentAll = @{}
$samples = New-Object 'System.Collections.Generic.Queue[object]'
$started = Get-Date
$lastWidth = 0

# Limite adaptativo de conexiones: Internet Archive responde 503
# SlowDown ("too many parallel requests in flight") cuando hay
# demasiadas, a menudo a varias partes a la vez. Una rafaga cuenta
# como un solo aviso: el limite baja en 2 como mucho una vez por
# minuto (minimo 4) y sube de uno en uno cada minuto sin avisos.
$limit = $parallel
$lastLimitChange = Get-Date
$lastThrottle = [datetime]::MinValue

while ($pending.Count -gt 0 -or $active.Count -gt 0) {
    $now = Get-Date

    # Arrancar partes hasta llenar las conexiones.
    while ($active.Count -lt $limit) {
        $next = $null
        foreach ($candidate in $pending) {
            if (-not $notBefore.ContainsKey($candidate) -or $notBefore[$candidate] -le $now) {
                $next = $candidate
                break
            }
        }
        if ($null -eq $next) {
            break
        }
        [void]$pending.Remove($next)
        $part = New-Object WinSlimIA.PartUpload
        $part.Number = $next
        $part.Offset = [int64]($next - 1) * $partSize
        $part.Length = [Math]::Min($partSize, $size - $part.Offset)
        $part.Start($partUrlBase + $next, $auth, $path)
        $active[$next] = $part
    }

    Start-Sleep -Milliseconds 1000
    $now = Get-Date

    foreach ($n in @($active.Keys)) {
        $part = $active[$n]

        if (-not $part.Done) {
            # Toda la parte enviada pero sin respuesta en 30 min: se repite.
            if ($part.Sent -ge $part.Length) {
                if (-not $sentAll.ContainsKey($n)) {
                    $sentAll[$n] = $now
                } elseif (($now - $sentAll[$n]).TotalMinutes -ge 30) {
                    $part.Cancel()
                }
            }
            continue
        }

        $active.Remove($n)
        $sentAll.Remove($n)

        if ($part.Md5) {
            $script:done[$n] = $part.Md5
            $doneBytes += $part.Length
            Save-Journal
            if ($limit -lt $parallel -and ($now - $lastLimitChange).TotalSeconds -ge 60) {
                $limit++
                $lastLimitChange = $now
            }
            continue
        }

        [Console]::Write("`r" + (' ' * $lastWidth) + "`r")

        if ($part.Status -eq 403) {
            Write-Line ('[ERROR] Parte {0}: Internet Archive rechazo las claves. {1}' -f $n, $part.Error)
            foreach ($other in $active.Values) { $other.Cancel() }
            exit 1
        }

        if ($part.Status -eq 404 -and $part.Error -match 'NoSuchUpload') {
            Write-Line '[ERROR] Internet Archive ya no reconoce esta subida (caducada).'
            Write-Line '        Vuelve a ejecutar el script para empezarla de nuevo.'
            foreach ($other in $active.Values) { $other.Cancel() }
            Remove-Journal
            exit 1
        }

        # Saturacion de Internet Archive: no cuenta como fallo de la
        # parte; se reduce el numero de conexiones y se reintenta.
        if ($part.Status -eq 503 -or $part.Status -eq 429) {
            $notBefore[$n] = $now.AddSeconds(60 + (Get-Random -Maximum 30))
            $pending.Add($n)
            if (($now - $lastThrottle).TotalSeconds -ge 60) {
                $lastThrottle = $now
                $lastLimitChange = $now
                if ($limit -gt 4) {
                    $limit = [Math]::Max(4, $limit - 2)
                    Write-Line ('[AVISO] Internet Archive pide menos conexiones (HTTP {0}). Se baja a {1}.' -f $part.Status, $limit)
                } else {
                    Write-Line ('[AVISO] Internet Archive saturado (HTTP {0}). Las partes afectadas se reintentan en 1 min.' -f $part.Status)
                }
            }
            continue
        }

        $attempts[$n] = 1 + [int]$attempts[$n]
        if ($attempts[$n] -gt 10) {
            Write-Line ('[ERROR] La parte {0} fallo 10 veces: {1}' -f $n, $part.Error)
            Write-Line '        Vuelve a ejecutar el script para reanudar la subida.'
            foreach ($other in $active.Values) { $other.Cancel() }
            exit 1
        }

        $wait = [Math]::Min(300, 15 * [Math]::Pow(2, $attempts[$n] - 1))
        $notBefore[$n] = $now.AddSeconds($wait)
        $pending.Add($n)
        Write-Line ('[AVISO] Parte {0}: {1}. Reintento {2} en {3} s.' -f $n, $part.Error, $attempts[$n], $wait)
    }

    # Progreso y velocidad media de los ultimos 30 s.
    $activeBytes = [int64]0
    foreach ($part in $active.Values) {
        $activeBytes += $part.Sent
    }
    $total = [Math]::Min($size, $doneBytes + $activeBytes)

    $samples.Enqueue(@($now, $total))
    while ($samples.Count -gt 1 -and ($now - $samples.Peek()[0]).TotalSeconds -gt 30) {
        [void]$samples.Dequeue()
    }
    $first = $samples.Peek()
    $elapsed = ($now - $first[0]).TotalSeconds
    $speed = if ($elapsed -gt 0) { ($total - $first[1]) / $elapsed } else { 0 }
    $eta = if ($speed -gt 0) { ($size - $total) / $speed } else { -1 }

    $line = '  {0,5:N1}%  {1:N2} / {2:N2} GB  {3,7:N2} MB/s  quedan {4}  partes {5}/{6}  conexiones {7}/{8}' -f (
        100.0 * $total / $size), ($total / 1GB), ($size / 1GB), ($speed / 1MB), (Format-Duration $eta), $script:done.Count, $partCount, $active.Count, $limit
    $padding = [Math]::Max(0, $lastWidth - $line.Length)
    [Console]::Write("`r" + $line + (' ' * $padding))
    $lastWidth = $line.Length
}

[Console]::WriteLine('')
Write-Line ''
Write-Line ('[OK] Todas las partes enviadas en {0}.' -f (Format-Duration ((Get-Date) - $started).TotalSeconds))
Write-Line ''

# ------------------------------------------------------------
# Completar la subida
#
# Internet Archive compara cada ETag con el MD5 de la parte que
# recibio, entre comillas y en hexadecimal en minusculas.
# x-archive-queue-derive:0 se repite aqui: si solo va en el inicio,
# Internet Archive puede encolar el derive al completar.
# ------------------------------------------------------------

Write-Line '[INFO] Uniendo las partes en Internet Archive. Puede tardar varios minutos...'

$xml = New-Object System.Text.StringBuilder
[void]$xml.Append('<CompleteMultipartUpload>')
for ($n = 1; $n -le $partCount; $n++) {
    [void]$xml.Append('<Part><PartNumber>' + $n + '</PartNumber><ETag>"' + $script:done[$n] + '"</ETag></Part>')
}
[void]$xml.Append('</CompleteMultipartUpload>')

$completeHeaders = @('Content-Type: application/xml', 'x-archive-queue-derive:0')
$result = Invoke-WithRetry 'POST' ($url + '?uploadId=' + [Uri]::EscapeDataString($script:uploadId)) $completeHeaders $xml.ToString() 3600 'Union de las partes'

if ($result.Status -lt 200 -or $result.Status -ge 300 -or $result.Body -match '<Error>') {
    Write-Line ''
    Write-Line '[ERROR] Internet Archive no pudo unir las partes.'
    if ($result.Status) { Write-Line ('  HTTP ' + $result.Status) }
    if ($result.Body) { Write-Line ('  ' + [WinSlimIA.Http]::Shorten($result.Body)) }
    if ($result.Error) { Write-Line ('  ' + $result.Error) }
    if ($result.Body -match 'InvalidPart|NoSuchUpload') {
        Write-Line ''
        Write-Line 'Se descarta la subida: al volver a ejecutar el script empezara de nuevo.'
        Remove-Journal
    } else {
        Write-Line ''
        Write-Line 'Vuelve a ejecutar el script: las partes ya enviadas no se repetiran.'
    }
    exit 1
}

Remove-Journal
Write-Line '[OK] Partes unidas.'
Write-Line ''

# ------------------------------------------------------------
# Verificacion: Internet Archive publica el MD5 del archivo al
# terminar de procesarlo. Se espera hasta 20 minutos.
# ------------------------------------------------------------

if ($verifyMinutes -le 0) {
    exit 0
}

Write-Line '[INFO] Esperando a que Internet Archive procese la ISO para comprobar su MD5...'

$deadline = (Get-Date).AddMinutes($verifyMinutes)
while ((Get-Date) -lt $deadline) {
    try {
        $metadata = Invoke-RestMethod -Uri ('https://archive.org/metadata/' + $id) -TimeoutSec 60
        $file = @($metadata.files | Where-Object { $_.name -eq $name }) | Select-Object -First 1
        if ($file -and $file.md5) {
            if ([int64]$file.size -eq $size -and ([string]$file.md5).ToLowerInvariant() -eq $expectedMd5) {
                Write-Line ''
                Write-Line '[OK] Verificada: Internet Archive tiene la ISO con el mismo tamano y MD5.'
                exit 0
            }
            Write-Line ''
            Write-Line '[ERROR] La ISO publicada no coincide con la local.'
            Write-Line ('  Tamano local {0}, publicado {1}' -f $size, $file.size)
            Write-Line ('  MD5 local {0}, publicado {1}' -f $expectedMd5, $file.md5)
            exit 1
        }
    } catch {
    }
    [Console]::Write('.')
    Start-Sleep -Seconds 30
}

Write-Line ''
Write-Line '[AVISO] Internet Archive aun no ha terminado de procesarla.'
Write-Line '        La subida se completo; comprueba el estado mas tarde.'
exit 0
