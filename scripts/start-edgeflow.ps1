# Builds and launches EdgeFlow. Optionally installs the Android app on every phone that is
# currently attached over ADB (USB or wireless). Nothing here is machine-specific:
#   -Adb      path to adb.exe (default: from ANDROID_SDK_ROOT / ANDROID_HOME / PATH)
#   -Install  build and install the Android app + push the L2 agent to attached phones
param(
    [string]$Adb = "",
    [switch]$Install
)

$ErrorActionPreference = "Stop"
$root = Resolve-Path "$PSScriptRoot\.."

function Find-Adb {
    if ($Adb -and (Test-Path $Adb)) { return $Adb }
    foreach ($sdk in @($env:ANDROID_SDK_ROOT, $env:ANDROID_HOME, "$env:LOCALAPPDATA\Android\Sdk")) {
        if ($sdk) {
            $p = Join-Path $sdk "platform-tools\adb.exe"
            if (Test-Path $p) { return $p }
        }
    }
    $cmd = Get-Command adb.exe -ErrorAction SilentlyContinue
    if ($cmd) { return $cmd.Source }
    return $null
}

Write-Host "=== Building EdgeFlow desktop (release) ==="
Push-Location $root
cargo build --release -p edgeflow-desktop
Pop-Location

if ($Install) {
    $adbExe = Find-Adb
    if (-not $adbExe) { throw "adb.exe not found: pass -Adb or set ANDROID_SDK_ROOT" }
    Write-Host "=== Building Android app and L2 agent ==="
    Push-Location "$root\android-app";   & gradle assembleDebug; Pop-Location
    Push-Location "$root\android-agent"; & gradle assembleDebug; Pop-Location
    $appApk   = "$root\android-app\app\build\outputs\apk\debug\app-debug.apk"
    $agentApk = "$root\android-agent\app\build\outputs\apk\debug\app-debug.apk"
    $serials = & $adbExe devices | Select-Object -Skip 1 | Where-Object { $_ -match "\tdevice$" } | ForEach-Object { ($_ -split "\t")[0] }
    foreach ($s in $serials) {
        Write-Host "[$s] installing app and pushing agent"
        & $adbExe -s $s install -r $appApk | Out-Null
        & $adbExe -s $s push $agentApk /data/local/tmp/edgeflow-agent.apk | Out-Null
    }
}

Write-Host "=== Launching EdgeFlow ==="
Write-Host "New phones: both screens show a 6-digit one-time code. Type the code shown on the OTHER device and confirm on both."
Start-Process -FilePath "$root\target\release\edgeflow-desktop.exe"
