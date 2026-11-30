# Builds assets/icon/meeting-scribe.ico from a square PNG (1024px recommended).
#
#   pwsh scripts/make-icon.ps1                      # assets/icon/icon-1024.png
#   pwsh scripts/make-icon.ps1 -Source other.png
#
# Each size is resampled from the source with high-quality bicubic and stored
# as PNG inside the ICO (Windows Vista and later read these). build.rs embeds
# the result as resource 1: the exe, window and taskbar icon.
param(
  [string] $Source = (Join-Path $PSScriptRoot '..\assets\icon\icon-1024.png'),
  [string] $Out = (Join-Path $PSScriptRoot '..\assets\icon\meeting-scribe.ico'),
  [int[]] $Sizes = @(16, 20, 24, 32, 40, 48, 64, 96, 128, 256)
)
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing

$src = [System.Drawing.Image]::FromFile((Resolve-Path $Source))
try {
  if ($src.Width -ne $src.Height) { throw "正方形の PNG を渡してください: $($src.Width)x$($src.Height)" }
  $images = foreach ($size in ($Sizes | Sort-Object)) {
    $bmp = New-Object System.Drawing.Bitmap $size, $size, ([System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $g.CompositingMode = [System.Drawing.Drawing2D.CompositingMode]::SourceCopy
    $g.CompositingQuality = [System.Drawing.Drawing2D.CompositingQuality]::HighQuality
    $g.InterpolationMode = [System.Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
    $g.PixelOffsetMode = [System.Drawing.Drawing2D.PixelOffsetMode]::HighQuality
    $g.SmoothingMode = [System.Drawing.Drawing2D.SmoothingMode]::HighQuality
    # Clamp edges so the resampler does not pull transparent pixels in from outside.
    $attr = New-Object System.Drawing.Imaging.ImageAttributes
    $attr.SetWrapMode([System.Drawing.Drawing2D.WrapMode]::TileFlipXY)
    $g.DrawImage($src, (New-Object System.Drawing.Rectangle 0, 0, $size, $size), 0, 0, $src.Width, $src.Height, [System.Drawing.GraphicsUnit]::Pixel, $attr)
    $g.Dispose()
    $ms = New-Object System.IO.MemoryStream
    $bmp.Save($ms, [System.Drawing.Imaging.ImageFormat]::Png)
    $bmp.Dispose()
    [pscustomobject]@{ Size = $size; Bytes = $ms.ToArray() }
  }
} finally {
  $src.Dispose()
}

New-Item -ItemType Directory -Force -Path (Split-Path $Out) | Out-Null
$fs = [System.IO.File]::Create($Out)
$w = New-Object System.IO.BinaryWriter $fs
try {
  $w.Write([uint16]0); $w.Write([uint16]1); $w.Write([uint16]$images.Count)   # ICONDIR
  $offset = 6 + 16 * $images.Count
  foreach ($img in $images) {                                                  # ICONDIRENTRY
    $dim = if ($img.Size -ge 256) { 0 } else { $img.Size }
    $w.Write([byte]$dim); $w.Write([byte]$dim); $w.Write([byte]0); $w.Write([byte]0)
    $w.Write([uint16]1); $w.Write([uint16]32)
    $w.Write([uint32]$img.Bytes.Length); $w.Write([uint32]$offset)
    $offset += $img.Bytes.Length
  }
  foreach ($img in $images) { $w.Write($img.Bytes) }
} finally {
  $w.Dispose()
}
"$Out ($($images.Count) sizes: $($Sizes -join ', '))"
