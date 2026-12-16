param(
    [string]$Adb = "E:\Android\Sdk\platform-tools\adb.exe",
    [string]$LeftSerial = "192.168.137.185:5555",
    [string]$RightSerial = "192.168.137.247:5555",
    [string]$DaemonApk = "$PSScriptRoot\..\android-agent\app\build\outputs\apk\debug\app-debug.apk",
    [string]$AppApk = "$PSScriptRoot\..\android-app\app\build\outputs\apk\debug\app-debug.apk",
    [string]$CoreExe = "$PSScriptRoot\..\pc-core\target\release\edgeflow-core.exe",
    [string]$VCamDll = "$PSScriptRoot\..\pc-vcam-dshow\build\edgeflow_vcam_x64.dll"
)

$ErrorActionPreference = "Stop"

function Start-Device($serial, $ctrlPort, $label) {
    Write-Host "[$label] Pushing daemon APK & installing EdgeFlow 2.0 app on $serial..."
    & $Adb -s $serial push $DaemonApk /data/local/tmp/edgeflow-agent.apk | Out-Null
    & $Adb -s $serial install -r $AppApk | Out-Null
    & $Adb -s $serial shell "pkill -f com.edgeflow.agent.EdgeFlowAgent || true" | Out-Null
    & $Adb -s $serial forward tcp:$ctrlPort tcp:27183 | Out-Null
    & $Adb -s $serial shell "nohup sh -c 'CLASSPATH=/data/local/tmp/edgeflow-agent.apk app_process64 /system/bin com.edgeflow.agent.EdgeFlowAgent --port 27183 --audio-port 27184 >/data/local/tmp/edgeflow.log 2>&1' >/dev/null 2>&1 &"
}

Start-Device -serial $LeftSerial -ctrlPort 27183 -label "LEFT:OPPO"
Start-Device -serial $RightSerial -ctrlPort 27185 -label "RIGHT:Xiaomi"

if (Test-Path $VCamDll) {
    Write-Host "[VCam] Registering $VCamDll..."
    Start-Process -FilePath "regsvr32.exe" -ArgumentList "/s `"$VCamDll`"" -Wait -NoNewWindow
}

Start-Sleep -Seconds 1
Write-Host "`n=== Launching EdgeFlow 2.0 Core ==="
& $CoreExe --left 127.0.0.1:27183 --right 127.0.0.1:27185 @args
