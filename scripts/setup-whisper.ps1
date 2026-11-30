# Downloads whisper.cpp (CUDA 12.4 build) and the models meeting-scribe uses
# into %LOCALAPPDATA%\meeting-scribe. Safe to re-run; existing files are kept.
#
#   pwsh scripts/setup-whisper.ps1
#   pwsh scripts/setup-whisper.ps1 -Cpu        # no NVIDIA GPU
param(
  [string] $Release = "b5907",
  [switch] $Cpu
)
$ErrorActionPreference = "Stop"
$base = Join-Path $env:LOCALAPPDATA "meeting-scribe"
$downloads = Join-Path $base "downloads"
$models = Join-Path $base "models"
$whisper = Join-Path $base "whisper"
New-Item -ItemType Directory -Force $downloads, $models, $whisper | Out-Null

function Get-File([string] $Url, [string] $Path) {
  if (Test-Path $Path) { Write-Host "skip  $Path"; return }
  Write-Host "fetch $Url"
  curl.exe -fL --retry 3 -o "$Path.part" $Url
  if ($LASTEXITCODE -ne 0) { throw "download failed: $Url" }
  Move-Item "$Path.part" $Path
}

$zip = if ($Cpu) { "whisper-bin-x64.zip" } else { "whisper-bin-win-cuda-12.4.0-x64.zip" }
$zipPath = Join-Path $downloads $zip
if (-not (Test-Path (Join-Path $whisper "Release\whisper-cli.exe"))) {
  Get-File "https://github.com/ggml-org/whisper.cpp/releases/download/$Release/$zip" $zipPath
  Expand-Archive -Force $zipPath $whisper
  Remove-Item $zipPath   # ~700MB, no longer needed once extracted
} else {
  Write-Host "skip  $whisper (already installed)"
}

Get-File "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-large-v3-turbo-q8_0.bin" (Join-Path $models "ggml-large-v3-turbo-q8_0.bin")
Get-File "https://huggingface.co/ggml-org/whisper-vad/resolve/main/ggml-silero-v6.2.0.bin" (Join-Path $models "ggml-silero-v6.2.0.bin")

Write-Host "ready: $base"
