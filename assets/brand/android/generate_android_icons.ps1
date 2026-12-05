<#
.SYNOPSIS
    Generates Slipstream Android launcher icons (adaptive vector + monochrome + legacy mipmap PNGs),
    notification status icon, splash screen vector/AVD, and preview contact sheets.

.DESCRIPTION
    Self-contained Windows PowerShell 5.1 + .NET System.Drawing script (no Python/ImageMagick required).
    The Slipstream emblem geometry and white-to-blue diagonal gradient are traced directly from
    assets/brand/slipstream-logo-source.png (temporary logo) so Android ships crisp vector drawables
    plus supersampled legacy PNG mipmaps.

    When the final logo arrives, update the geometry/gradient definitions (or switch to raster cropping
    from the final master PNG) and re-run this script from the repository root:
        powershell -ExecutionPolicy Bypass -File assets/brand/android/generate_android_icons.ps1
#>
param(
    [string]$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..\..\..")).Path,
    [string]$SourceImage = (Join-Path (Resolve-Path (Join-Path $PSScriptRoot "..\..\..")).Path "assets\brand\slipstream-logo-source.png")
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

Add-Type -AssemblyName System.Drawing
$inv = [System.Globalization.CultureInfo]::InvariantCulture

function Fmt([double]$n) {
    return $n.ToString("0.##", $inv)
}

# Build SVG/Android VectorDrawable pathData for one wing of the Slipstream mark.
# Normalized mark coordinates live in [0..1] x [0..1] (centered at u=0.5, v=0.5).
# $side = -1 for left wing, +1 for right wing (mirrored across u = 0.5).
function Get-WingPathData([int]$side, [double]$scale, [double]$ox, [double]$oy) {
    $pt = {
        param([double]$u, [double]$v)
        $uu = if ($side -eq -1) { $u } else { 1.0 - $u }
        $x = $ox + $uu * $scale
        $y = $oy + $v * $scale
        return "$(Fmt $x),$(Fmt $y)"
    }
    $parts = @(
        "M$(& $pt 0.478 0.135)",
        "L$(& $pt 0.478 0.353)",
        "C$(& $pt 0.478 0.415) $(& $pt 0.440 0.466) $(& $pt 0.336 0.495)",
        "C$(& $pt 0.438 0.514) $(& $pt 0.478 0.554) $(& $pt 0.478 0.620)",
        "L$(& $pt 0.478 0.684)",
        "L$(& $pt 0.153 0.863)",
        "L$(& $pt 0.153 0.776)",
        "C$(& $pt 0.153 0.728) $(& $pt 0.168 0.706) $(& $pt 0.194 0.683)",
        "L$(& $pt 0.314 0.587)",
        "L$(& $pt 0.171 0.635)",
        "L$(& $pt 0.171 0.495)",
        "C$(& $pt 0.171 0.452) $(& $pt 0.186 0.431) $(& $pt 0.215 0.402)",
        "Z"
    )
    return ($parts -join " ")
}

function Get-FullMarkPathData([double]$scale, [double]$ox, [double]$oy) {
    return "$(Get-WingPathData -1 $scale $ox $oy) $(Get-WingPathData 1 $scale $ox $oy)"
}

# Build System.Drawing.Drawing2D.GraphicsPath for the Slipstream mark.
function New-MarkGraphicsPath([float]$scale, [float]$ox, [float]$oy) {
    $gp = [System.Drawing.Drawing2D.GraphicsPath]::new()
    foreach ($side in @(-1, 1)) {
        $pt = {
            param([float]$u, [float]$v)
            $uu = if ($side -eq -1) { $u } else { 1.0 - $u }
            [System.Drawing.PointF]::new($ox + $uu * $scale, $oy + $v * $scale)
        }
        $sub = [System.Drawing.Drawing2D.GraphicsPath]::new()
        $sub.AddLine((& $pt 0.478 0.135), (& $pt 0.478 0.353))
        $sub.AddBezier((& $pt 0.478 0.353), (& $pt 0.478 0.415), (& $pt 0.440 0.466), (& $pt 0.336 0.495))
        $sub.AddBezier((& $pt 0.336 0.495), (& $pt 0.438 0.514), (& $pt 0.478 0.554), (& $pt 0.478 0.620))
        $sub.AddLine((& $pt 0.478 0.620), (& $pt 0.478 0.684))
        $sub.AddLine((& $pt 0.478 0.684), (& $pt 0.153 0.863))
        $sub.AddLine((& $pt 0.153 0.863), (& $pt 0.153 0.776))
        $sub.AddBezier((& $pt 0.153 0.776), (& $pt 0.153 0.728), (& $pt 0.168 0.706), (& $pt 0.194 0.683))
        $sub.AddLine((& $pt 0.194 0.683), (& $pt 0.314 0.587))
        $sub.AddLine((& $pt 0.314 0.587), (& $pt 0.171 0.635))
        $sub.AddLine((& $pt 0.171 0.635), (& $pt 0.171 0.495))
        $sub.AddBezier((& $pt 0.171 0.495), (& $pt 0.171 0.452), (& $pt 0.186 0.431), (& $pt 0.215 0.402))
        $sub.AddLine((& $pt 0.215 0.402), (& $pt 0.478 0.135))
        $sub.CloseFigure()
        $gp.AddPath($sub, $false)
    }
    return $gp
}

function Write-Utf8NoBom([string]$path, [string]$content) {
    $dir = Split-Path -Parent $path
    if (-not (Test-Path $dir)) { New-Item -ItemType Directory -Force -Path $dir | Out-Null }
    $utf8 = [System.Text.UTF8Encoding]::new($false)
    [System.IO.File]::WriteAllText($path, $content.Replace("`r`n", "`n"), $utf8)
}

function New-RoundedRectPath([float]$x, [float]$y, [float]$w, [float]$h, [float]$r) {
    $p = [System.Drawing.Drawing2D.GraphicsPath]::new()
    $d = $r * 2.0
    $p.AddArc($x, $y, $d, $d, 180, 90)
    $p.AddArc($x + $w - $d, $y, $d, $d, 270, 90)
    $p.AddArc($x + $w - $d, $y + $h - $d, $d, $d, 0, 90)
    $p.AddArc($x, $y + $h - $d, $d, $d, 90, 90)
    $p.CloseFigure()
    return $p
}

# Superellipse (squircle, n=4.5) path for launcher mask preview
function New-SquirclePath([float]$x, [float]$y, [float]$size) {
    $p = [System.Drawing.Drawing2D.GraphicsPath]::new()
    $cx = $x + $size / 2.0
    $cy = $y + $size / 2.0
    $r = $size / 2.0
    $exp = 2.0 / 4.5
    $steps = 160
    $pts = [System.Drawing.PointF[]]::new($steps)
    for ($i = 0; $i -lt $steps; $i++) {
        $t = (2.0 * [Math]::PI * $i) / $steps
        $ct = [Math]::Cos($t)
        $st = [Math]::Sin($t)
        $px = $cx + $r * [Math]::Sign($ct) * [Math]::Pow([Math]::Abs($ct), $exp)
        $py = $cy + $r * [Math]::Sign($st) * [Math]::Pow([Math]::Abs($st), $exp)
        $pts[$i] = [System.Drawing.PointF]::new([float]$px, [float]$py)
    }
    $p.AddClosedCurve($pts, 0.0)
    return $p
}

# Render adaptive icon background (108x108 space mapped to a square canvas of size $canvasPx)
function Draw-BrandGradient([System.Drawing.Graphics]$g, [float]$x, [float]$y, [float]$size) {
    # Span the full 108dp square from top-left to bottom-right so GDI+ never wraps,
    # while placing the white->blue transition squarely across the visible 72dp inner window [0.167..0.833].
    $grad = [System.Drawing.Drawing2D.LinearGradientBrush]::new(
        [System.Drawing.PointF]::new($x, $y),
        [System.Drawing.PointF]::new($x + $size, $y + $size),
        [System.Drawing.Color]::White,
        [System.Drawing.Color]::FromArgb(255, 0x3A, 0x3B, 0xF5)
    )
    $cb = [System.Drawing.Drawing2D.ColorBlend]::new(7)
    $cb.Positions = [float[]]@(0.0, 0.42, 0.53, 0.64, 0.74, 0.83, 1.0)
    $cb.Colors = [System.Drawing.Color[]]@(
        [System.Drawing.Color]::FromArgb(255, 0xFF, 0xFF, 0xFF),
        [System.Drawing.Color]::FromArgb(255, 0xFF, 0xFF, 0xFF),
        [System.Drawing.Color]::FromArgb(255, 0xEE, 0xEE, 0xFF),
        [System.Drawing.Color]::FromArgb(255, 0xB4, 0xB6, 0xFD),
        [System.Drawing.Color]::FromArgb(255, 0x67, 0x68, 0xF8),
        [System.Drawing.Color]::FromArgb(255, 0x3A, 0x3B, 0xF5),
        [System.Drawing.Color]::FromArgb(255, 0x3A, 0x3B, 0xF5)
    )
    $grad.InterpolationColors = $cb
    $g.FillRectangle($grad, $x, $y, $size, $size)
    $grad.Dispose()
}

# Render a full 108dp-proportion adaptive icon into a clipped mask of visible 72dp region.
function Render-MaskedAdaptiveIcon([int]$px, [string]$maskKind, [switch]$Monochrome, [System.Drawing.Color]$MonoBg, [System.Drawing.Color]$MonoFg) {
    $ss = 4 # 4x supersampling for razor-sharp edges
    $hi = $px * $ss
    $hiBmp = [System.Drawing.Bitmap]::new($hi, $hi, [System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
    $g = [System.Drawing.Graphics]::FromImage($hiBmp)
    $g.SmoothingMode = [System.Drawing.Drawing2D.SmoothingMode]::AntiAlias
    $g.PixelOffsetMode = [System.Drawing.Drawing2D.PixelOffsetMode]::HighQuality
    $g.Clear([System.Drawing.Color]::Transparent)

    $pad = if ($maskKind -eq "legacy_square") { [float]($hi * 0.04) } elseif ($maskKind -eq "legacy_round") { [float]($hi * 0.04) } else { 0.0 }
    $vis = $hi - 2.0 * $pad

    $clipPath = switch ($maskKind) {
        "circle" {
            $p = [System.Drawing.Drawing2D.GraphicsPath]::new()
            $p.AddEllipse($pad, $pad, $vis, $vis)
            $p
        }
        "legacy_round" {
            $p = [System.Drawing.Drawing2D.GraphicsPath]::new()
            $p.AddEllipse($pad, $pad, $vis, $vis)
            $p
        }
        "squircle" { New-SquirclePath $pad $pad $vis }
        "rounded"  { New-RoundedRectPath $pad $pad $vis $vis ($vis * 0.22) }
        "legacy_square" { New-RoundedRectPath $pad $pad $vis $vis ($vis * 0.22) }
        "square"   { New-RoundedRectPath $pad $pad $vis $vis ($vis * 0.06) }
        default    { New-RoundedRectPath $pad $pad $vis $vis ($vis * 0.22) }
    }

    $g.SetClip($clipPath)

    # Adaptive icon visible area is the central 72dp of a 108dp canvas (factor 108/72 = 1.5)
    $full108 = $vis * (108.0 / 72.0)
    $off108X = $pad - ($full108 - $vis) / 2.0
    $off108Y = $pad - ($full108 - $vis) / 2.0

    if ($Monochrome) {
        $bgBrush = [System.Drawing.SolidBrush]::new($MonoBg)
        $g.FillRectangle($bgBrush, $off108X, $off108Y, $full108, $full108)
        $bgBrush.Dispose()
    } else {
        Draw-BrandGradient $g $off108X $off108Y $full108
    }

    # Foreground mark: 64dp scale inside 108dp canvas, optically shifted -0.8dp vertically
    $dp = $full108 / 108.0
    $markScale = [float](64.0 * $dp)
    $markOx = [float]($off108X + 22.0 * $dp)
    $markOy = [float]($off108Y + 21.2 * $dp)
    $markPath = New-MarkGraphicsPath $markScale $markOx $markOy

    $fgBrush = if ($Monochrome) { [System.Drawing.SolidBrush]::new($MonoFg) } else { [System.Drawing.SolidBrush]::new([System.Drawing.Color]::Black) }
    $g.FillPath($fgBrush, $markPath)
    $fgBrush.Dispose()
    $markPath.Dispose()
    $clipPath.Dispose()
    $g.Dispose()

    # Downsample to target size
    $out = [System.Drawing.Bitmap]::new($px, $px, [System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
    $gOut = [System.Drawing.Graphics]::FromImage($out)
    $gOut.InterpolationMode = [System.Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
    $gOut.SmoothingMode = [System.Drawing.Drawing2D.SmoothingMode]::AntiAlias
    $gOut.PixelOffsetMode = [System.Drawing.Drawing2D.PixelOffsetMode]::HighQuality
    $gOut.DrawImage($hiBmp, 0, 0, $px, $px)
    $gOut.Dispose()
    $hiBmp.Dispose()
    return $out
}

$resDir = Join-Path $RepoRoot "android\app\src\main\res"
$previewDir = Join-Path $RepoRoot "assets\brand\android\previews"
New-Item -ItemType Directory -Force -Path $previewDir | Out-Null

# ==============================================================================
# 1. Adaptive Icon Vector Drawables (background, foreground, monochrome)
# ==============================================================================

# Background: white-to-blue diagonal gradient matching slipstream-logo-source.png
$bgXml = @"
<?xml version="1.0" encoding="utf-8"?>
<vector xmlns:android="http://schemas.android.com/apk/res/android"
    xmlns:aapt="http://schemas.android.com/aapt"
    android:width="108dp"
    android:height="108dp"
    android:viewportWidth="108"
    android:viewportHeight="108">
    <path android:pathData="M0,0h108v108h-108z">
        <aapt:attr name="android:fillColor">
            <gradient
                android:type="linear"
                android:startX="22"
                android:startY="18"
                android:endX="89"
                android:endY="89">
                <item android:offset="0.0" android:color="#FFFFFFFF" />
                <item android:offset="0.34" android:color="#FFFFFFFF" />
                <item android:offset="0.52" android:color="#FFEEEEFE" />
                <item android:offset="0.70" android:color="#FFB4B6FD" />
                <item android:offset="0.86" android:color="#FF6768F8" />
                <item android:offset="1.0" android:color="#FF3A3BF5" />
            </gradient>
        </aapt:attr>
    </path>
</vector>
"@
Write-Utf8NoBom (Join-Path $resDir "drawable\ic_launcher_background.xml") $bgXml

# Foreground mark inside 66dp safe zone (scale=64dp, ox=22dp, oy=21.2dp -> max radius 31.57dp < 33dp)
$fgPath = Get-FullMarkPathData 64.0 22.0 21.2
$fgXml = @"
<?xml version="1.0" encoding="utf-8"?>
<vector xmlns:android="http://schemas.android.com/apk/res/android"
    android:width="108dp"
    android:height="108dp"
    android:viewportWidth="108"
    android:viewportHeight="108">
    <path
        android:fillColor="#FF000000"
        android:pathData="$fgPath" />
</vector>
"@
Write-Utf8NoBom (Join-Path $resDir "drawable\ic_launcher_foreground.xml") $fgXml

# Monochrome mark for Android 13+ themed icons
$monoXml = @"
<?xml version="1.0" encoding="utf-8"?>
<vector xmlns:android="http://schemas.android.com/apk/res/android"
    android:width="108dp"
    android:height="108dp"
    android:viewportWidth="108"
    android:viewportHeight="108">
    <path
        android:fillColor="#FF000000"
        android:pathData="$fgPath" />
</vector>
"@
Write-Utf8NoBom (Join-Path $resDir "drawable\ic_launcher_monochrome.xml") $monoXml

# Adaptive icon XMLs (anydpi-v26)
$adaptiveXml = @"
<?xml version="1.0" encoding="utf-8"?>
<adaptive-icon xmlns:android="http://schemas.android.com/apk/res/android">
    <background android:drawable="@drawable/ic_launcher_background" />
    <foreground android:drawable="@drawable/ic_launcher_foreground" />
    <monochrome android:drawable="@drawable/ic_launcher_monochrome" />
</adaptive-icon>
"@
Write-Utf8NoBom (Join-Path $resDir "mipmap-anydpi-v26\ic_launcher.xml") $adaptiveXml
Write-Utf8NoBom (Join-Path $resDir "mipmap-anydpi-v26\ic_launcher_round.xml") $adaptiveXml

# ==============================================================================
# 2. Notification Status Bar Icon (24dp monochrome white Slipstream mark)
# ==============================================================================
$statPath = Get-FullMarkPathData 26.0 -1.0 -1.0
$statXml = @"
<?xml version="1.0" encoding="utf-8"?>
<vector xmlns:android="http://schemas.android.com/apk/res/android"
    android:width="24dp"
    android:height="24dp"
    android:viewportWidth="24"
    android:viewportHeight="24">
    <path
        android:fillColor="#FFFFFFFF"
        android:pathData="$statPath" />
</vector>
"@
Write-Utf8NoBom (Join-Path $resDir "drawable\ic_stat.xml") $statXml

# ==============================================================================
# 3. Splash Screen Vector + Animated Vector (288dp canvas, mark inside 160dp safe circle)
# ==============================================================================
$splashLeft = Get-WingPathData -1 144.0 72.0 70.0
$splashRight = Get-WingPathData 1 144.0 72.0 70.0

$splashStaticXml = @"
<?xml version="1.0" encoding="utf-8"?>
<vector xmlns:android="http://schemas.android.com/apk/res/android"
    xmlns:aapt="http://schemas.android.com/aapt"
    android:width="288dp"
    android:height="288dp"
    android:viewportWidth="288"
    android:viewportHeight="288">
    <group android:name="mark_root" android:pivotX="144" android:pivotY="144">
        <group android:name="left_wing">
            <path android:pathData="$splashLeft">
                <aapt:attr name="android:fillColor">
                    <gradient
                        android:type="linear"
                        android:startX="100"
                        android:startY="92"
                        android:endX="192"
                        android:endY="200">
                        <item android:offset="0.0" android:color="#FFFFFFFF" />
                        <item android:offset="0.58" android:color="#FFF3F4FF" />
                        <item android:offset="1.0" android:color="#FF7F81FA" />
                    </gradient>
                </aapt:attr>
            </path>
        </group>
        <group android:name="right_wing">
            <path android:pathData="$splashRight">
                <aapt:attr name="android:fillColor">
                    <gradient
                        android:type="linear"
                        android:startX="100"
                        android:startY="92"
                        android:endX="192"
                        android:endY="200">
                        <item android:offset="0.0" android:color="#FFFFFFFF" />
                        <item android:offset="0.58" android:color="#FFF3F4FF" />
                        <item android:offset="1.0" android:color="#FF7F81FA" />
                    </gradient>
                </aapt:attr>
            </path>
        </group>
    </group>
</vector>
"@
Write-Utf8NoBom (Join-Path $resDir "drawable\ic_splash_mark.xml") $splashStaticXml

# AnimatedVectorDrawable for API 31+ splash: subtle aerodynamic wing convergence + gentle settle (280ms)
$splashAvdXml = @"
<?xml version="1.0" encoding="utf-8"?>
<animated-vector xmlns:android="http://schemas.android.com/apk/res/android"
    xmlns:aapt="http://schemas.android.com/aapt"
    android:drawable="@drawable/ic_splash_mark">
    <target android:name="left_wing">
        <aapt:attr name="android:animation">
            <objectAnimator
                android:duration="260"
                android:interpolator="@android:interpolator/fast_out_slow_in"
                android:propertyName="translateX"
                android:valueFrom="-8"
                android:valueTo="0"
                android:valueType="floatType" />
        </aapt:attr>
    </target>
    <target android:name="right_wing">
        <aapt:attr name="android:animation">
            <objectAnimator
                android:duration="260"
                android:interpolator="@android:interpolator/fast_out_slow_in"
                android:propertyName="translateX"
                android:valueFrom="8"
                android:valueTo="0"
                android:valueType="floatType" />
        </aapt:attr>
    </target>
    <target android:name="mark_root">
        <aapt:attr name="android:animation">
            <set android:ordering="together">
                <objectAnimator
                    android:duration="260"
                    android:interpolator="@android:interpolator/fast_out_slow_in"
                    android:propertyName="scaleX"
                    android:valueFrom="0.92"
                    android:valueTo="1.0"
                    android:valueType="floatType" />
                <objectAnimator
                    android:duration="260"
                    android:interpolator="@android:interpolator/fast_out_slow_in"
                    android:propertyName="scaleY"
                    android:valueFrom="0.92"
                    android:valueTo="1.0"
                    android:valueType="floatType" />
            </set>
        </aapt:attr>
    </target>
</animated-vector>
"@
Write-Utf8NoBom (Join-Path $resDir "drawable\avd_splash_mark.xml") $splashAvdXml

# ==============================================================================
# 4. Legacy PNG Mipmaps for All Densities
# ==============================================================================
$densities = [ordered]@{
    "mdpi"    = 48
    "hdpi"    = 72
    "xhdpi"   = 96
    "xxhdpi"  = 144
    "xxxhdpi" = 192
}

$totalBytes = 0
foreach ($entry in $densities.GetEnumerator()) {
    $dir = Join-Path $resDir "mipmap-$($entry.Key)"
    New-Item -ItemType Directory -Force -Path $dir | Out-Null

    $sqBmp = Render-MaskedAdaptiveIcon $entry.Value "legacy_square"
    $sqPath = Join-Path $dir "ic_launcher.png"
    $sqBmp.Save($sqPath, [System.Drawing.Imaging.ImageFormat]::Png)
    $sqBmp.Dispose()
    $totalBytes += (Get-Item $sqPath).Length

    $rdBmp = Render-MaskedAdaptiveIcon $entry.Value "legacy_round"
    $rdPath = Join-Path $dir "ic_launcher_round.png"
    $rdBmp.Save($rdPath, [System.Drawing.Imaging.ImageFormat]::Png)
    $rdBmp.Dispose()
    $totalBytes += (Get-Item $rdPath).Length
}
Write-Host ("Generated 10 legacy mipmap PNGs ({0:F1} KB total)" -f ($totalBytes / 1024.0))

# ==============================================================================
# 5. Preview Contact Sheets (Adaptive Icon Masks + Splash Screen)
# ==============================================================================
$tile = 216
$gap = 32
$cols = 5
$sheetW = $gap + $cols * ($tile + $gap)
$sheetH = 340

$sheet = [System.Drawing.Bitmap]::new($sheetW, $sheetH, [System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
$gs = [System.Drawing.Graphics]::FromImage($sheet)
$gs.SmoothingMode = [System.Drawing.Drawing2D.SmoothingMode]::AntiAlias
$gs.TextRenderingHint = [System.Drawing.Text.TextRenderingHint]::ClearTypeGridFit
$gs.Clear([System.Drawing.Color]::FromArgb(255, 0x10, 0x10, 0x13))

$titleFont = [System.Drawing.Font]::new("Segoe UI", 16, [System.Drawing.FontStyle]::Bold)
$labelFont = [System.Drawing.Font]::new("Segoe UI", 11, [System.Drawing.FontStyle]::Regular)
$titleBrush = [System.Drawing.SolidBrush]::new([System.Drawing.Color]::White)
$labelBrush = [System.Drawing.SolidBrush]::new([System.Drawing.Color]::FromArgb(255, 0xB8, 0xB8, 0xC4))
$sf = [System.Drawing.StringFormat]::new()
$sf.Alignment = [System.Drawing.StringAlignment]::Center

$gs.DrawString("Slipstream Adaptive Icon Previews (Temporary Logo)", $titleFont, $titleBrush, [float]$gap, [float]16)

$variants = @(
    @{ Label = "Circle";             Kind = "circle";   Mono = $false },
    @{ Label = "Squircle";           Kind = "squircle"; Mono = $false },
    @{ Label = "Rounded Square";     Kind = "rounded";  Mono = $false },
    @{ Label = "Square";             Kind = "square";   Mono = $false },
    @{ Label = "Themed (Mono Dark)"; Kind = "circle";   Mono = $true; Bg = [System.Drawing.Color]::FromArgb(255, 0x1F, 0x24, 0x33); Fg = [System.Drawing.Color]::FromArgb(255, 0xBD, 0xC6, 0xFF) }
)

for ($i = 0; $i -lt $variants.Count; $i++) {
    $v = $variants[$i]
    $x = $gap + $i * ($tile + $gap)
    $y = 64
    if ($v.Mono) {
        $icon = Render-MaskedAdaptiveIcon $tile $v.Kind -Monochrome -MonoBg $v.Bg -MonoFg $v.Fg
    } else {
        $icon = Render-MaskedAdaptiveIcon $tile $v.Kind
    }
    $gs.DrawImage($icon, $x, $y)
    $icon.Dispose()
    $gs.DrawString($v.Label, $labelFont, $labelBrush, [float]($x + $tile / 2.0), [float]($y + $tile + 14), $sf)
}

$sheetPath = Join-Path $previewDir "adaptive_icon_masks.png"
$sheet.Save($sheetPath, [System.Drawing.Imaging.ImageFormat]::Png)
$gs.Dispose()
$sheet.Dispose()

# Splash screen preview (Pixel 5 portrait aspect 1080x2340 scaled to 450x975)
$sw = 450; $sh = 975
$sp = [System.Drawing.Bitmap]::new($sw, $sh, [System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
$gsp = [System.Drawing.Graphics]::FromImage($sp)
$gsp.SmoothingMode = [System.Drawing.Drawing2D.SmoothingMode]::AntiAlias
$gsp.TextRenderingHint = [System.Drawing.Text.TextRenderingHint]::ClearTypeGridFit
$gsp.Clear([System.Drawing.Color]::Black) # Pure OLED #000000 matching DarkCwColors.bgApp

# Android 12+ splash icon container is 288dp on a ~411dp wide screen -> ~70% width; mark itself is 144/288 = 50% of container -> 158px
$markPx = [float]($sw * (144.0 / 411.0))
$mx = [float](($sw - $markPx) / 2.0)
$my = [float](($sh - $markPx) / 2.0 - 2.0)
$spPath = New-MarkGraphicsPath $markPx $mx $my

$spGrad = [System.Drawing.Drawing2D.LinearGradientBrush]::new(
    [System.Drawing.PointF]::new($mx + $markPx * 0.20, $my + $markPx * 0.14),
    [System.Drawing.PointF]::new($mx + $markPx * 0.85, $my + $markPx * 0.90),
    [System.Drawing.Color]::White,
    [System.Drawing.Color]::FromArgb(255, 0x7F, 0x81, 0xFA)
)
$spCb = [System.Drawing.Drawing2D.ColorBlend]::new(3)
$spCb.Positions = [float[]]@(0.0, 0.58, 1.0)
$spCb.Colors = [System.Drawing.Color[]]@(
    [System.Drawing.Color]::White,
    [System.Drawing.Color]::FromArgb(255, 0xF3, 0xF4, 0xFF),
    [System.Drawing.Color]::FromArgb(255, 0x7F, 0x81, 0xFA)
)
$spGrad.InterpolationColors = $spCb
$gsp.FillPath($spGrad, $spPath)
$spGrad.Dispose()
$spPath.Dispose()
$gsp.Dispose()

$splashPreviewPath = Join-Path $previewDir "splash_screen_preview.png"
$sp.Save($splashPreviewPath, [System.Drawing.Imaging.ImageFormat]::Png)
$sp.Dispose()

$titleFont.Dispose()
$labelFont.Dispose()
$titleBrush.Dispose()
$labelBrush.Dispose()
$sf.Dispose()

Write-Host "Generated Android icon vectors, mipmaps, and previews:"
Write-Host "  $sheetPath"
Write-Host "  $splashPreviewPath"
