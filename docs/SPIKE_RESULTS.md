# Cloudwind Shelf spike results

WP-S1a ran on Windows 11 x64 26H2, build 26300.9974, with Rust 1.96.0 MSVC,
Slint 1.19.1, and an NVIDIA RTX 3080. The desktop had one 1920 × 1080
display at 100% scaling and a 1920 × 1032 work area. The overall G1
decision includes the drag tests below.

## Gate G1

| Criterion | S1a result | Evidence |
|---|---|---|
| 1. Keep foreground focus | Passed the Windows programmatic checks for all three renderers. | The same external HWND remained foreground immediately after the first reveal, after animation, after a `SendInput` hover and click, after a global-hotkey reopen, and after the posted tray command. Slint reported the pointer hover and exactly one card click. `WM_MOUSEACTIVATE` returned `MA_NOACTIVATE`. A separate WinForms text box received Escape and kept focus while the shelf hid. |
| 2. Blur on Windows 10 and 11, or a documented fallback | Windows 11 plain blur verified. Windows 10 hardware check pending. The fallback is the Slint dark tinted panel with 20 px corners. | DWM readback accepted acrylic, mica and the round-corner preference. Desktop pixel samples showed opaque acrylic and mica in this inactive window. Plain blur preserved broad contrast and removed fine stripes. |
| 6. Memory | Software passed both budgets for the spike workload. | Software added 0.76 MB of private working set while created and hidden, and 2.23 MB while open with 50 placeholder cards. WP-M needs to repeat the test with production thumbnails and the agent running. |

The recovered style after winit's first show was `0x08000198`. It includes
`WS_EX_NOACTIVATE`, `WS_EX_TOOLWINDOW` and `WS_EX_TOPMOST`, with
`WS_EX_APPWINDOW` clear. Primary and under-cursor placement both landed at
`(580, 0)` with a 760 × 224 window at 96 DPI. The geometry unit tests
also exercise 125%, 150%, 200%, negative display coordinates, work-area
clamping and a point between monitors. The manual checklist covers physical
mixed-DPI behavior and shell presentation.

### Backdrop and rounded corners

DWM reported backdrop values **3** for acrylic, **2** for mica and **1**
for plain blur and the no-material control. Plain blur comes from the
Win32 accent policy, so its DWM system-backdrop value is **1**. DWM
reported corner preference **2** for all three renderers. The native
rounding request is advisory. The Slint panel also draws its own rounded
corners. [DWM backdrop types](https://learn.microsoft.com/windows/win32/api/dwmapi/ne-dwmapi-dwm_systembackdrop_type) · [DWM corner preferences](https://learn.microsoft.com/windows/apps/desktop/modernize/ui/apply-rounded-corners)

The desktop pixel test put a synthetic WinForms pattern directly behind
the shelf. It sampled composited pixels after the reveal animation, in the
lower panel area without text. The background used alternating 4 px
black and white stripes and broad black and white blocks. All three
renderers had the same results below. Values are brightness differences
on a 0–255 scale.

| Material | Fine stripes | Broad blocks |
|---|---:|---:|
| Bare control | 255.0 | 255.0 |
| Shelf with tint only (`--backdrop none`) | 48.0 | 48.0 |
| DWM acrylic | 0.0 | 0.0 |
| DWM mica | 0.0 | 0.0 |
| Plain blur | 0.2 | 39.2 |

Windows can render desktop acrylic as a solid color on an inactive
window. That behavior is consistent with this test. Use `Backdrop::Blur`
for this design and keep the Slint tint for systems that do not apply blur.
The platform first requests DWM material for acrylic or mica. If the
system backdrop API or frame extension is unavailable, it tries the
legacy acrylic accent and then the plain blur accent. Those legacy
requests use a runtime-discovered Win32 export. This avoids a dependency
on a window styling crate. The Win10 automatic fallback and the visual
quality of animation and rounding still need the manual checks below.
[Microsoft acrylic guidance](https://learn.microsoft.com/windows/apps/design/style/acrylic)

### Renderer and memory comparison

Each process ran the same release example built with `renderer-skia` and
selected one renderer explicitly. The baseline is after tray creation
and before Slint/backend/hotkey setup. At the hidden sample Slint has a
native HWND and renderer, and the card model is empty. The visible
sample has 50 placeholder card entries in one horizontal scroller, with
about five visible in the viewport. The spike removes the model after
the hide animation and takes the last sample immediately after
`EmptyWorkingSet`. That last sample measures the trim and does not
represent settled idle usage after pages come back into use.

Each stage lists **private bytes / total working set / private working
set**, in MiB. Budget deltas use decimal MB and subtract the same
process's baseline private working set. On Windows versions without the
extended process counters, the spike prints private working set as
`unavailable`.

| Renderer | Before window | Created, hidden | Visible, 50 cards | Hidden, trimmed | Hidden / visible added private working set | Blur and rounding |
|---|---:|---:|---:|---:|---:|---|
| Software | 2.43 / 12.49 / 1.78 | 3.24 / 18.80 / 2.50 | 4.68 / 21.91 / 3.91 | 5.01 / 0.07 / 0.02 | 0.76 / 2.23 MB | Plain blur sampled, DWM corner preference 2 |
| FemtoVG | 2.43 / 12.50 / 1.78 | 49.06 / 57.28 / 28.59 | 73.61 / 74.11 / 42.39 | 75.61 / 0.07 / 0.02 | 28.11 / 42.58 MB | Plain blur sampled, DWM corner preference 2 |
| Skia | 2.41 / 12.48 / 1.77 | 135.27 / 89.12 / 43.70 | 211.44 / 139.13 / 86.57 | 211.44 / 0.07 / 0.02 | 43.97 / 88.92 MB | Plain blur sampled, DWM corner preference 2 |

Software is the recommendation for WP-M. FemtoVG also met both limits
in the plain-blur run, but an earlier acrylic run added about 84.8 MB
hidden and 99.1 MB visible. The spike does not isolate driver warmup
from the backdrop choice. Skia exceeded the 30 MB hidden limit. Both GPU
renderers retained substantial private bytes after the working set was
trimmed. The spike measures process memory, with GPU allocations and
real thumbnail caches outside its workload.

The existing release profile produced these executable sizes. The
`shelf` feature currently adds dependency wiring. WP-M must measure
again when the agent actually starts and uses the shelf.

| Agent executable | Without default features (bytes) | With `shelf` (bytes) | Delta (bytes) |
|---|---:|---:|---:|
| `cloudwind.exe` | 4,303,360 | 4,315,648 | +12,288 |
| `cloudwind-app.exe` | 3,861,504 | 3,874,304 | +12,800 |

The combined spike executable that enabled all three renderers was
20,333,056 bytes.

## WP-M integration

Use the Slint/winit event loop on the agent's main thread. Establish
per-monitor DPI awareness before any HWND is created. Construct the
`tray-icon` tray and register the hotkey on that same thread. The
spike checked both HWND thread IDs and posted the tray menu's
`WM_COMMAND` through the normal message pump. The command reached
`MenuEvent` and changed shelf visibility. An injected
`Ctrl+Shift+V` also reached `RegisterHotKey` via the UI thread's
message-only HWND and reopened the shelf.

Adapt the agent tray setup and handlers to the Slint loop in the
`shelf` feature path. Drive shutdown with `slint::quit_event_loop`
and preserve the existing server shutdown and worker joins after it
returns. Queue UI work with `slint::invoke_from_event_loop` or
`Weak::upgrade_in_event_loop`. Keep the hotkey guard on its registering
thread and drop it there. Its callback runs during native message
dispatch, so keep it short.

Create the Slint component with winit's `visible=false` and
`active=false` attributes and set Slint's `always-on-top` property.
Get the HWND while it is still hidden,
then apply the native styles and place it. The first Slint `show()`
initializes rendering and uses winit's non-activating first-show path.
Use `SetWindowPos` with `SWP_NOACTIVATE` for later visibility changes.
The platform subclass preserves the extended styles when winit rewrites
them and grants mouse input with `MA_NOACTIVATE`. Display the hotkey
shelf on the primary monitor and use under-cursor placement in drag
mode. Repeat the hardware check if a future winit or Slint update changes
its visibility behavior.

The prototype polls only Escape while open and lets the foreground app
also receive it. A tap entirely between polls can be missed. Decide how
the production UI should handle keyboard
search and card navigation while keeping foreground focus. The spike
search box is a placeholder. Drop the real thumbnail model or caches
on hide and call the existing agent memory trim. Consider lazy window
creation if the integrated hidden baseline grows.

## Windows manual test checklist

Build and launch the spike from the workspace. Use the desktop
interactively for the first command. Leave the foreground app and mouse
alone for the second.

```powershell
cargo run --release -p cloudwind-shelf-ui --example spike -- --renderer software
cargo build --release -p cloudwind-shelf-ui --example spike --features renderer-skia
foreach ($renderer in @("software", "femtovg", "skia")) {
    .\target\release\examples\spike.exe --renderer $renderer --measure --verify
}
```

- [ ] Put the insertion point in Notepad or a browser text box. Press
  **Ctrl+Shift+V**, continue typing, then hover and click a shelf card.
  Expect the shelf to animate in and respond to the pointer. Typing
  should continue in the original text box without moving its caret.
- [ ] Press **Esc**, then reopen and close the shelf repeatedly with the
  hotkey. Expect the panel to slide and fade in both directions. The
  foreground application should continue to receive Escape.
- [ ] Check the taskbar and Alt+Tab while the shelf is open. Expect a
  tray icon and no shelf taskbar button or Alt+Tab entry. The shelf
  should stay above ordinary application windows.
- [ ] Use the system tray overflow if needed, then right-click
  **Cloudwind Shelf Spike** and select **Toggle shelf** twice. Expect
  the shelf to open and close. Use **Quit spike** and expect the icon
  to disappear and the hotkey to be released.
- [ ] On Windows 11 and Windows 10, try the default plain blur against
  a high-detail window. Then repeat with `--backdrop acrylic`,
  `--backdrop mica` and `--backdrop none`. Expect a dark rounded
  panel in every mode. Where Windows applies blur, expect background
  detail to soften without stealing focus. The no-material control
  should show a tinted background. Check for seams or flashes at the
  corners, especially during the first reveal and when transparency
  effects are turned off.
- [ ] Set the primary display to 125%, 150% and 200%, or test multiple
  monitors at different scales. Expect the hotkey panel to stay at the
  top-center of the primary work area. With the pointer on a secondary
  display, run `--verify` and check that `placement UnderCursor`
  records the secondary display's coordinates and DPI before the
  primary show.
- [ ] Repeat ten open/close cycles and run `--measure`. For WP-M
  repeat with 50 representative cards and thumbnails, and sample
  settled memory as well as the immediate trim result.

## Build verification

- `cargo test --workspace` and `cargo build -p cloudwind-agent --no-default-features`
  passed on Windows. The suite had 87 passing tests after S1a.
- `cargo check -p cloudwind-platform --target x86_64-unknown-linux-gnu`
  passed for the platform stubs.
- `cargo build --release -p cloudwind-agent --no-default-features` and
  `cargo build --release -p cloudwind-agent --features shelf` passed
  and produced the binaries above.
- The release example exited successfully for all three renderers with
  `--measure --verify`. The separate Escape and desktop pixel
  checks used temporary WinForms fixtures.

## Drag-out (S1b)

*Reserved for WP-S1b evidence for G1 criterion 3.*

## Drag-in & hot zone (S1c)

*Reserved for WP-S1c evidence for G1 criteria 4 and 5.*
