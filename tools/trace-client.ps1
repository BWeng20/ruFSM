<#
.SYNOPSIS
Starts the trace client of javaFSM. Downloads it if it is missing.
.PARAMETER Address
Address of the trace server (optional), e.g. 127.0.0.1:4711
.EXAMPLE
powershell -ExecutionPolicy Bypass -File tools/trace-client.ps1 127.0.0.1:4711
#>
param([string] $Address)

$ErrorActionPreference = 'Stop'

# For a newer version, change the version and the checksum here and in "trace-client.sh".
$version = '1.0.0'
$sha256 = 'f6a82e452cc081b7cff967826523d1ceb3310940c1b110051c73f2f96e03b1fc'

$url = "https://github.com/BWeng20/javaFSM/releases/download/v$version/fsm-trace-client.jar"
$minJava = 21
$jar = Join-Path $PSScriptRoot "fsm-trace-client-$version.jar"

function Stop-WithMessage([string] $message) {
    [Console]::Error.WriteLine($message)
    exit 1
}

# Returns the major version of a java command, 0 if it can't be executed.
function Get-JavaVersion([string] $command) {
    # Java prints the version to the error output, this must not stop the script.
    $ErrorActionPreference = 'Continue'
    try {
        $text = & $command -version 2>&1 | Out-String
    } catch {
        return 0
    }
    if ($text -match 'version "(\d+)') { return [int] $Matches[1] }
    return 0
}

# JAVA_HOME is used first, then the path.
$candidates = @()
if ($env:JAVA_HOME) { $candidates += Join-Path (Join-Path $env:JAVA_HOME 'bin') 'java' }
$candidates += 'java'

$java = $null
$found = ''
foreach ($candidate in $candidates) {
    $javaVersion = Get-JavaVersion $candidate
    if ($javaVersion -ge $minJava) {
        $java = $candidate
        break
    }
    # Java 8 calls itself "1.8".
    if ($javaVersion -gt 0) { $found += ", found only version $javaVersion ($candidate)" }
}
if (-not $java) {
    Stop-WithMessage "The trace client needs Java $minJava or newer$found. Install it or set JAVA_HOME."
}

if (-not (Test-Path -LiteralPath $jar)) {
    Write-Host "Downloading $url"
    $part = "$jar.$PID.part"
    try {
        # Windows PowerShell 5.1 doesn't use TLS 1.2 on all systems, and its progress display slows down the download.
        [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
        $ProgressPreference = 'SilentlyContinue'
        Invoke-WebRequest -Uri $url -OutFile $part -UseBasicParsing
        if ((Get-FileHash -LiteralPath $part -Algorithm SHA256).Hash -ne $sha256) {
            throw 'The file has a wrong checksum, it was deleted.'
        }
        Move-Item -LiteralPath $part -Destination $jar
    } catch {
        Stop-WithMessage "The download failed: $($_.Exception.Message)"
    } finally {
        if (Test-Path -LiteralPath $part) { Remove-Item -LiteralPath $part }
    }
}

$arguments = @('-jar', $jar)
if ($Address) { $arguments += $Address }
& $java $arguments
exit $LASTEXITCODE
