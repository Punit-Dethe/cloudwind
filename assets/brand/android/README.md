# Slipstream Android Brand Assets (Temporary Logo)

> **Note:** The current Slipstream logo used here is **temporary**, traced directly from
> [`assets/brand/slipstream-logo-source.png`](../slipstream-logo-source.png) ahead of the first v1 release.
> Replace the source geometry/assets and regenerate once the final logo is finalized.

## Regenerating Android Icons & Previews

Run from the repository root on Windows (uses built-in PowerShell + `.NET System.Drawing`, no Python or ImageMagick required):

```powershell
powershell -ExecutionPolicy Bypass -File assets/brand/android/generate_android_icons.ps1
```

## Outputs

- **Adaptive icon (`mipmap-anydpi-v26`)**:
  - `android/app/src/main/res/mipmap-anydpi-v26/ic_launcher.xml`
  - `android/app/src/main/res/mipmap-anydpi-v26/ic_launcher_round.xml`
  - `android/app/src/main/res/drawable/ic_launcher_background.xml` (white-to-blue diagonal vector gradient)
  - `android/app/src/main/res/drawable/ic_launcher_foreground.xml` (black mark inside the 66 dp safe zone)
  - `android/app/src/main/res/drawable/ic_launcher_monochrome.xml` (Android 13+ themed icon mark)
- **Legacy launcher PNGs**:
  - `android/app/src/main/res/mipmap-{mdpi,hdpi,xhdpi,xxhdpi,xxxhdpi}/ic_launcher.png`
  - `android/app/src/main/res/mipmap-{mdpi,hdpi,xhdpi,xxhdpi,xxxhdpi}/ic_launcher_round.png`
- **Notification status bar icon**:
  - `android/app/src/main/res/drawable/ic_stat.xml` (24 dp monochrome Slipstream mark)
- **Splash screen**:
  - `android/app/src/main/res/drawable/ic_splash_mark.xml` (288 dp static mark inside the 160 dp safe zone)
  - `android/app/src/main/res/drawable/avd_splash_mark.xml` (260 ms wing-convergence animated vector for API 31+)
- **Owner review previews**:
  - `assets/brand/android/previews/adaptive_icon_masks.png`
  - `assets/brand/android/previews/splash_screen_preview.png`
