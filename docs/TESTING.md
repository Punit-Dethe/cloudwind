# Testing Cloudwind at home (first run)

You need: the Windows PC on your home Wi-Fi (or wired), and the Android phone (Android 11+).

## 1. PC
1. Make a folder, e.g. `C:\Cloudwind`, and put `cloudwind.exe` and `setup.ps1` in it.
2. Open PowerShell in that folder and run:
   `powershell -ExecutionPolicy Bypass -File .\setup.ps1`
   It creates the config (photos land in `Pictures\Cloudwind`) and shows the pairing QR. It also writes
   `pair.svg`: open it in a browser if the QR in the console looks garbled.
3. Start the agent and leave the window open:
   `.\cloudwind.exe run`
   When Windows Firewall asks, allow **Private networks** (that's how the phone reaches the PC directly).

## 2. Phone
1. Install `Cloudwind.apk` (allow "install unknown apps" for your browser/file manager when asked).
2. Open it, tap **Scan QR code**, scan the code. Allow photos/videos and notifications.
3. Tap **Battery settings** and set Cloudwind to *Unrestricted* (or "Don't optimise").

## 3. Things to try (and what should happen)
| Try | Expect |
| --- | --- |
| On home Wi-Fi with `cloudwind run` open, take a photo | Within about a minute it appears in `Pictures\Cloudwind`; the app says "PC found on your home network" and the last pass shows "sent directly". Tap **Back up now** to skip the wait. |
| Turn the phone's Wi-Fi off (mobile data), take a photo | Small photos still upload to the cloud; the PC window prints `synced …` within ~60 s. |
| On mobile data, record a video bigger than 50 MB | Held back: "waiting for Wi-Fi". Back on Wi-Fi it goes (directly if the PC is on). |
| Turn on **Include all folders**, take a screenshot, on mobile data | Screenshots are Home-only: "waiting for your home network". On home Wi-Fi it goes straight to the PC and never touches the cloud. |
| Close `cloudwind run`, take photos on Wi-Fi | They go to the cloud. Start `cloudwind run` again: it pulls them. |
| Tap **Free up space** | Android asks once; photos move to the phone's trash (restorable ~30 days). |
| On the PC: `.\cloudwind.exe status` | What's waiting, inbox use, and when the phone last checked in. |

## 4. What to send back if something is off
- A screenshot of the app's home screen (the "Last problem" / "Held back" lines matter most).
- The text in the `cloudwind run` window.
- What you did just before.

## Known gaps for this first test
- The Windows build is cross-compiled and was not run on Windows before you (it builds cleanly; the same code passes all tests on Linux).
- Finding the PC uses an encrypted hint relayed through your Worker, so the first direct sync needs internet on both. Local-only discovery (mDNS) isn't built yet.
- Photos edited after backup are kept on the phone (not offered for deletion) and backed up again; they arrive on the PC as a second file.

## Developer checks (run before merging any change)
From the repository root:

| Command | What it proves |
| --- | --- |
| `cargo test --workspace` | All unit tests, including the shelf crates (`cloudwind-shelf-core`, `cloudwind-platform`, `cloudwind-shelf-ui`). |
| `cargo build -p cloudwind-agent --no-default-features` | The agent still builds without the shelf. |
| `cargo build -p cloudwind-agent --features shelf` | The agent builds with the Shelf backend and LocalSend receiver. |
| `cargo clippy --workspace --all-targets` | No new lints (the older agent code has some known warnings). |
| `cargo check --target x86_64-unknown-linux-gnu -p cloudwind-shelf-core -p cloudwind-platform` | The OS-free core and the non-Windows platform stubs compile for Linux (needs `rustup target add x86_64-unknown-linux-gnu`). |

Notes:
- `cloudwind-shelf-ui` cannot be cross-checked for Linux from Windows: Slint's font stack needs the Linux `fontconfig`
  headers (`yeslogic-fontconfig-sys` build script fails). Check it on a Linux machine with `libfontconfig1-dev` instead.
- The shelf fakes (`FakeStore`, `FakeShelfApi`) live behind the `fake` feature of `cloudwind-shelf-core`:
  `cargo test -p cloudwind-shelf-core` enables them automatically.

## Shelf (preview)

On Windows, launch the backend preview with a disposable config and a local inbox. Pick
unused ports if the examples below are already taken.

```powershell
$shelfTest = Join-Path $env:TEMP ("cloudwind-shelf-" + [guid]::NewGuid())
New-Item -ItemType Directory -Path "$shelfTest\inbox" | Out-Null
cargo run -p cloudwind-agent --features shelf --bin cloudwind -- --config "$shelfTest\config.json" init --library "$shelfTest\photos" --inbox "$shelfTest\inbox"
```

In that config file, set `files_dir` and `receive_dir` to folders inside `$shelfTest` before
starting the agent. Use double backslashes in JSON path strings. The agent puts its state next to
this config. Leave the dashboard's Windows startup and installation settings alone during this test.

```powershell
cargo run -p cloudwind-agent --features shelf --bin cloudwind -- --config "$shelfTest\config.json" run --bind 127.0.0.1 --port 47715 --ui-port 47716 --open
```

- [ ] Open **Settings → Shelf**. Check that LocalSend receive, clipboard capture, and link previews
  start off. Clipboard capture and link previews can be configured for their upcoming integrations.
- [ ] Enter an invalid hotkey and confirm the dashboard reports an error. Save a valid shortcut,
  change the drag hot zone and clipboard retention, then restart with the same config. Confirm the
  settings persist. Test the shortcut and look for the Shelf preview activity entry in Overview.
- [ ] Enable **Receive with LocalSend** and look for **Cloudwind Shelf** from LocalSend on a device
  on the same private network. If Windows Firewall prompts, allow the preview app on private networks.
  Set a PIN and confirm a sender needs it.
- [ ] Send a file from an unknown device. Review its name in the dashboard banner and reject it.
  Resend, accept, and check **Received** for the Quick Send file. Send a short message and confirm the
  activity entry records its arrival without displaying its text.
- [ ] With a certificate-authenticated sender, select **Always trust this device** and accept. Confirm
  the next offer skips the banner. Remove the device from **Trusted devices** and confirm it prompts
  again. Disable LocalSend receiving and confirm new connections stop working. A peer may briefly
  keep a cached discovery entry.
- [ ] Choose **Open shelf** from the tray. Confirm **Shelf preview: toggle** appears in Overview.
  Drag a file into the enabled hot-zone edge and check for **Shelf preview: enter drag mode**.
  Enter fullscreen video and confirm that drag entry and Quick Send auto-reveal are suppressed.
  The preview records these events in Overview while the Slint window integration is pending.
- [ ] Quit via the tray and restart. Confirm the shortcut is released on quit and registered again
  on startup. The preview build leaves the normal Cloudwind config untouched when run as above.
