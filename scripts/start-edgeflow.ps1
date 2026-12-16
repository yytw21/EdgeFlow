param(
    [string]$Adb = "E:\Android\Sdk\platform-tools\adb.exe",
    [string]$LeftSerial = "192.168.137.21:5555",
    [string]$RightSerial = "192.168.137.247:5555",
    [string]$ApkPath = "$PSScriptRoot\..\android-agent\app\build\outputs\apk\debug\app-debug.apk",
    [string]$HostExe = "$PSScriptRoot\..\pc-host\target\release\edgeflow-host.exe"
)

$ErrorActionPreference = "Stop"

function Start-DeviceAgent($serial, $ctrlPort, $audioPort, $label) {
    Write-Host "[$label] Pushing APK to $serial..."
    & $Adb -s $serial push $ApkPath /data/local/tmp/edgeflow-agent.apk | Out-Null

    Write-Host "[$label] Stopping any old EdgeFlowAgent..."
    & $Adb -s $serial shell "pkill -f com.edgeflow.agent.EdgeFlowAgent || true" | Out-Null

    Write-Host "[$label] Setting up adb forward tcp:$ctrlPort->27183, tcp:$audioPort->27184..."
    & $Adb -s $serial forward tcp:$ctrlPort tcp:27183
    & $Adb -s $serial forward tcp:$audioPort tcp:27184

    Write-Host "[$label] Launching app_process64 EdgeFlowAgent..."
    & $Adb -s $serial shell "nohup sh -c 'CLASSPATH=/data/local/tmp/edgeflow-agent.apk app_process64 /system/bin com.edgeflow.agent.EdgeFlowAgent --port 27183 --audio-port 27184 >/data/local/tmp/edgeflow.log 2>&1' >/dev/null 2>&1 &"
}

Start-DeviceAgent -serial $LeftSerial -ctrlPort 27183 -audioPort 27184 -label "LEFT:OPPO"
Start-DeviceAgent -serial $RightSerial -ctrlPort 27185 -audioPort 27186 -label "RIGHT:Xiaomi"

Start-Sleep -Seconds 1

Write-Host "`n=== Device Agent Logs ==="
foreach ($d in @($LeftSerial, $RightSerial)) {
    Write-Host "--- $d ---"
    & $Adb -s $d shell "cat /data/local/tmp/edgeflow.log"
}

Write-Host "`n=== Launching edgeflow-host.exe ==="
& $HostExe --left 127.0.0.1:27183 --right 127.0.0.1:27185 --left-audio 127.0.0.1:27184 --right-audio 127.0.0.1:27186 @args
