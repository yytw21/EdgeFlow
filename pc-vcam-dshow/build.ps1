$ErrorActionPreference = "Stop"
$vsPath = "D:\VisualStudioCommunity2022"
$vcvars = Join-Path $vsPath "VC\Auxiliary\Build\vcvars64.bat"
$srcDir = Join-Path $PSScriptRoot "src"
$outDir = Join-Path $PSScriptRoot "build"
New-Item -ItemType Directory -Force -Path $outDir | Out-Null

$cmd = "`"$vcvars`" && cl.exe /nologo /O2 /EHsc /LD `"$srcDir\EdgeFlowVCam.cpp`" /Fe:`"$outDir\edgeflow_vcam_x64.dll`" /link /DEF:`"$srcDir\EdgeFlowVCam.def`" ole32.lib oleaut32.lib uuid.lib advapi32.lib strmiids.lib user32.lib"
cmd.exe /c $cmd
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
Write-Host "Built $outDir\edgeflow_vcam_x64.dll"
