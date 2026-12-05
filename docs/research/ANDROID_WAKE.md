# R1: Receiving on Android without a constant notification

5 December 2026 · Research for roadmap item R1 ([ROADMAP-1.1.md](../ROADMAP-1.1.md)). No code changes.

Builds on [BACKGROUND_DELIVERY.md](BACKGROUND_DELIVERY.md) (4 Dec), which chose today's opt-in **Instant receive**
design. This doc asks a narrower question: *can the PC "ping" the phone awake instead of the phone staying awake?*

## TL;DR

- **The core fact:** Android won't hand a LAN packet to an app that isn't running. A "ping" only works if
  *something already running* receives it and starts our app. On stock Android that something can be:
  Google Play services (FCM), another app's always-on service (a UnifiedPush distributor), or the system
  Bluetooth stack (CompanionDeviceManager presence). Nothing else is both prompt and sanctioned.
- **FCM** is the only proven, low-effort, prompt wake. It conflicts with two standing rules: "no FCM / cloud
  wake-ups" (2026-12-04) and "cloud is backup only". It also needs a relay server we would run.
- **CompanionDeviceManager (CDM) BLE presence** is the only option that stays local, Google-free and
  server-free. The idea: the PC **advertises over Bluetooth LE only while it has something queued for the
  phone**. Android's Bluetooth stack sees the PC "appear", binds our `CompanionDeviceService` (even if the app
  is closed), and we pull over the LAN as today. It is unproven for a Windows PC, and wake latency is
  unknown, so it needs a spike first.
- **Recommendation:** spike CDM BLE presence (about 2–3 days, phone + PC). If it passes, ship it as the
  default receive path on phones and PCs that have Bluetooth LE. **Fallback** (and ship it anyway, it's
  cheap): keep today's opt-in FGS, but make its notification as quiet as Android allows (minimum-importance
  channel, no status-bar icon, swipe-away on Android 14+). FCM stays parked unless the owner relaxes the
  cloud rule.

## Today's design (for reference)

- **Instant receive** (opt-in): `InstantReceiveService` is a `connectedDevice` foreground service. It parks
  one pinned-TLS long-poll on `GET /lan/v1/events` and drains the outbox and shelf on each event
  ([LAN_PROTOCOL.md](../LAN_PROTOCOL.md), [PHONE_OUTBOX.md](../PHONE_OUTBOX.md)). Its notification channel is
  `IMPORTANCE_LOW`, `setOngoing(true)`, titled "Ready to receive from …".
- **Fallback, always on:** a 15-minute `PeriodicWorkRequest` (`OutboxScheduler` in `OutboxReceiver.kt`) and a
  check when the app opens.
- Long transfers run through WorkManager as `dataSync` foreground work. `FgBudget.kt` keeps a ledger under
  Android 15's 6 h / 24 h `dataSync` limit.
- `minSdk 30`, `targetSdk 35`. The only Google dependency is the Play services code scanner (pairing QR).

So the PC side already has the "ping" (an outbox generation bump). What's missing is a way to deliver it to a
phone process that isn't running.

## How other apps do it

| App | Background receive mechanism | Constant notification? | Google / server? |
|---|---|---|---|
| **KDE Connect** | Sticky `connectedDevice` FGS holding LAN links (UDP/mDNS discovery, TLS). The maintainer closed the "remove persistent notification" request as *RESOLVED INTENTIONAL*: "background apps need to create a persistent notification on Android". Users hide it per channel. [bug 515406](https://bugs.kde.org/show_bug.cgi?id=515406) · [discuss thread](https://discuss.kde.org/t/how-to-turn-off-kde-connects-persistent-notification-on-android/15316) · [BackgroundService](https://github.com/KDE/kdeconnect-android/blob/f9e829325a10976868ca8359639e217dc5e467ac/src/main/java/org/kde/kdeconnect/BackgroundService.kt) | Yes (user can hide the channel) | No / no |
| **Sefirah** | Sticky FGS (`connectedDevice`) with TLS listener + mDNS/UDP discovery, plus a battery-exemption request. [NetworkService](https://github.com/shrimqy/Sefirah-Android/blob/6596ffc4df97305282f4b55a5c5517382430b2e5/core/network/src/main/java/sefirah/network/NetworkService.kt) | Yes | No / no |
| **Warpinator (Android)** | `MainService` declared as a `dataSync` FGS, with boot autostart, a wake lock, a Quick Settings tile and a stop receiver. No "only while open" option found. [manifest](https://github.com/slowscript/warpinator-android/blob/master/app/src/main/AndroidManifest.xml) | Yes | No / no |
| **LocalSend** | `dataSync` FGS only *during* a transfer. Receiving needs the app open. Background auto-accept is an open issue. [manifest](https://github.com/localsend/localsend/blob/0b4639adc39535ced99478feb5f634c5022332a8/app/android/app/src/main/AndroidManifest.xml) · [issue #3326](https://github.com/localsend/localsend/issues/3326) | No, but no background receive either | No / no |
| **Syncthing-Android** | Sticky service running the native binary, with run conditions (Wi-Fi, charging). [SyncthingService](https://github.com/Catfriend1/syncthing-android/blob/422e075f678e07af0e033fbb085b56cf339ec759/app/src/main/java/com/nutomic/syncthingandroid/service/SyncthingService.java) | Yes | No / optional relays |
| **Snapdrop / PairDrop** | The browser tab is the receiver. A closed tab can't be woken. [PairDrop FAQ](https://github.com/schlagmichdoch/PairDrop/blob/master/docs/faq.md) | n/a | Signalling server |
| **Quick Share (Nearby Share)** | Built into Google Play services / system. Uses BLE advertising to wake the receiver, then Wi-Fi/Bluetooth for data. It runs with system privileges, so ordinary apps can't copy its wake path (exact path unverified). [Quick Share help](https://support.google.com/googleplay/answer/9286773) | No | Built into Google |
| **Pushbullet / Join** | Cloud push. Join's FAQ describes a server relay and an `appspot.com` push API. The Android wake transport isn't documented; FCM is implied, not stated. [Join FAQ](https://joaoapps.com/join/faq/) · [Pushbullet API](https://docs.pushbullet.com/) | No | Yes / yes |
| **ntfy (UnifiedPush distributor)** | For instant delivery: "a foreground service, which you'll see as a permanent notification". The Play build uses Firebase only for the `ntfy.sh` host. [ntfy phone docs](https://docs.ntfy.sh/subscribe/phone/) | Yes (in ntfy) | Optional / yes |

**Pattern:** every LAN-only app either keeps a foreground service with a notification (KDE Connect,
Sefirah, Warpinator, Syncthing) or simply doesn't receive in the background (LocalSend, PairDrop). The apps that
receive with no notification use cloud push (Join, Pushbullet) or are part of the OS (Quick Share). None of the
open-source LAN apps we checked uses CDM presence. That's a reason to spike before promising anything.

## Mechanisms

Latency is wake-to-first-request. Values marked *est.* are expectations and weren't measured.

### 1. FCM high-priority data message → LAN pull

- **How:** the PC tells a relay "phone X has something". The relay calls FCM HTTP v1. Play services wakes the
  app (`FirebaseMessagingService.onMessageReceived`). The app starts an expedited worker or FGS and pulls
  from the PC over the LAN as today. The payload is an empty "wake"; no item data goes through Google.
- **Latency:** seconds, including in Doze (high priority). [FCM priority](https://firebase.google.com/docs/cloud-messaging/android-message-priority)
- **Battery:** best of all. It shares Google's existing connection, and we use nothing at idle.
- **Google services:** required. No wake on de-Googled phones (and none in China).
- **Server:** yes. A relay we host holding the FCM service-account key; the key can't ship inside the PC app.
  The PC also needs internet. That breaks "LAN-only, cloud is backup only", and Google sees the timing of every
  send plus a device token.
- **Reliability:** good, with one catch. FCM looks at 7 days of behaviour per app instance and **demotes
  high-priority messages that don't lead to a visible notification** (for example, notifications denied or the
  phone off the LAN so nothing arrives). Every successful wake here does post a "Received from PC"
  notification, which helps. A high-priority message is an official exemption for **starting an FGS from the
  background**, but a demoted message isn't, so check `getPriority()` first.
  [FGS background-start exemptions](https://developer.android.com/develop/background-work/services/fgs/restrictions-bg-start)
- **Permissions/prompts:** notification permission (13+). Nothing else.
- **Play policy:** standard and low risk.
- **Effort:** medium. Firebase SDK + `google-services.json` on Android. Token registration over the paired LAN
  channel. A tiny relay service (hosting, auth, rate limits, abuse handling) that we would operate forever.
  PC: POST to the relay after a durable enqueue.

### 2. UnifiedPush (ntfy or another distributor)

- **How:** the user installs a distributor app (ntfy, Sunup, …). Our app registers with it, and the PC POSTs to
  the endpoint. The distributor wakes us; the spec says it "MUST raise the application to the foreground
  importance for 5 seconds". Messages must be RFC 8291-encrypted.
  [UnifiedPush Android spec](https://unifiedpush.org/developers/spec/android/)
- **Latency:** seconds, if the distributor's connection is up.
- **Battery:** the distributor keeps its own socket and **its own persistent notification** (ntfy's docs
  say so directly). So the notification just moves to another app.
- **Google:** not needed (ntfy's F-Droid build). **Server:** an ntfy server. It could be self-hosted on the
  PC/LAN in principle; LAN-only operation isn't covered by the spec and wasn't verified.
- **Effort:** medium, plus a big UX cost: "install a second app and set it up". **Not a fit** for a
  consumer AirDrop-style app. Worth it only as an optional extra for privacy users later.

### 3. CompanionDeviceManager BLE presence ("PC advertises when it has mail")

- **How it works on Android:**
  1. One-time association: `CompanionDeviceManager.associate()` with a `BluetoothLeDeviceFilter` shows a
     system chooser and the user picks the PC. This can go in the pairing flow right after the QR scan.
  2. `startObservingDevicePresence(...)` (Android 12+; the String-address overload is deprecated in API 36 in
     favour of `ObservingDevicePresenceRequest`). Needs `REQUEST_OBSERVE_COMPANION_DEVICE_PRESENCE`.
  3. When the system's BLE scanning sees the associated address, it delivers `EVENT_BLE_APPEARED` and **binds
     our `CompanionDeviceService` even if the app isn't running**, raising the process priority. It unbinds on
     `EVENT_BLE_DISAPPEARED`. "For Bluetooth LE devices, this is based on scanning for device with the given
     address. The system will scan for the device when Bluetooth is ON or Bluetooth scanning is ON."
     "WiFi devices are not supported."
     [CompanionDeviceManager](https://developer.android.com/reference/android/companion/CompanionDeviceManager) ·
     [CompanionDeviceService](https://developer.android.com/reference/android/companion/CompanionDeviceService) ·
     [DevicePresenceEvent](https://developer.android.com/reference/android/companion/DevicePresenceEvent) ·
     [Companion device pairing](https://developer.android.com/develop/connectivity/bluetooth/companion-device-pairing)
  4. A CDM-associated app can declare `REQUEST_COMPANION_START_FOREGROUND_SERVICES_FROM_BACKGROUND` (an official
     background-FGS-start exemption) and `REQUEST_COMPANION_RUN_IN_BACKGROUND` (which excludes it from battery
     optimizations). So on "appeared" we can start a short FGS or expedited work, pull over the LAN, and stop.
     [FGS background-start exemptions](https://developer.android.com/develop/background-work/services/fgs/restrictions-bg-start)
- **The "ping":** the PC **starts BLE advertising when the phone's outbox (or shared shelf) goes non-empty
  and stops when the phone acks**. Appear = "you have mail". Disappear = idle. No resident app process, no
  notification at idle, no internet, no Google.
- **Latency:** *unknown*. It depends on how often the system scans in the background (not documented). Expect
  seconds when the screen is on. With the screen off it could be much slower. **This is the main spike question.**
- **Battery:** phone: the OS's batched BLE scanning, shared with watches and earbuds (*est.* low). PC: advertising
  only while something is queued.
- **Google:** no (CDM is AOSP). **Server:** no.
- **Reliability (unverified):** OEM killers matter less, because the system binds the service (Garmin users on
  Samsung Android 16 report trouble when an app misuses the API, so we need OEM testing:
  [Garmin forum](https://forums.garmin.com/apps-software/mobile-apps-web/f/garmin-connect-mobile-andriod/438059/bug-garmin-connect-never-calls-companiondevicemanager-notifydeviceappeared-causes-ble-bond-loss-on-android-16)).
  In Doze, a bound service with elevated priority probably still needs network access. Whether a presence binding
  lifts Doze network limits isn't documented. The CDM run-in-background permission's battery-optimization
  exemption should cover it, but **verify**.
- **Big unknowns on the PC side:**
  - CDM matches by **address**. Windows' `BluetoothLEAdvertisementPublisher` doesn't document which address type it
    uses (public vs. random/rotating). If Windows rotates the address, matching needs bonding (RPA resolution) or
    the Android 16 UUID-based request (`setUuid`, needs `REQUEST_OBSERVE_DEVICE_UUID_PRESENCE`; whether a
    UUID request matches a plain advertisement with no connection is **unverified**).
    [BluetoothLEAdvertisementPublisher](https://learn.microsoft.com/en-us/uwp/api/windows.devices.bluetooth.advertisement.bluetoothleadvertisementpublisher?view=winrt-26100) ·
    [ObservingDevicePresenceRequest](https://developer.android.com/reference/android/companion/ObservingDevicePresenceRequest)
  - Needs Bluetooth LE on the PC (most laptops have it; many desktops don't) and Bluetooth on the phone.
  - Range is about one room, not "same Wi-Fi". Sends to a phone in another room may not wake it. The periodic
    check still catches those.
- **Permissions/prompts:** one system CDM chooser at pairing. `BLUETOOTH_CONNECT`/`SCAN` may be needed for the
  association filter (check during the spike). No location permission with CDM.
- **Play policy:** low risk. CDM is the API Google itself recommends instead of long-running `connectedDevice`
  services ([FGS types → alternatives](https://developer.android.com/develop/background-work/services/fgs/service-types)).
- **Effort:** spike 2–3 days. Productising about 1–1.5 weeks: association UI in pairing, `CompanionDeviceService`,
  wake → pull, PC advertiser in Rust via WinRT (`windows` crate), advertise/stop tied to outbox state, tests on
  Pixel + Samsung + one Chinese OEM.

### 4. Wi-Fi Aware (NAN)

- Device-to-device discovery over Wi-Fi, Android 8+. Publish/subscribe sessions belong to a running app, and
  the system manages clustering ([Wi-Fi Aware overview](https://developer.android.com/guide/topics/connectivity/wifi-aware)).
  Nothing documents it as a wake path for a closed app. **Windows PCs don't support NAN** as a publisher
  (not verified for 2026 hardware; we found no Windows API). **Not viable.**

### 5. Google Nearby Connections

- A Play services SDK over BLE, Bluetooth and Wi-Fi. Advertising/discovery happens inside a running app. The
  docs don't describe waking a closed app
  ([overview](https://developers.google.com/nearby/connections/overview)). There's no Windows SDK for ordinary
  apps. **Not viable** for the PC side, and it adds a Google dependency anyway.

### 6. WorkManager periodic polling (today's fallback)

- 15-minute minimum interval. Doze and standby buckets push it later (often 30–60 min+ overnight). No
  notification, no Google, no server. Android 16 adds job runtime quotas by standby bucket
  ([Android 16 behavior changes](https://developer.android.com/about/versions/16/behavior-changes-all)).
  **Keep it as the safety net. It isn't "instant".**

### 7. Exact alarms

- `setExactAndAllowWhileIdle` is limited to roughly once per 9 minutes per app in Doze. `SCHEDULE_EXACT_ALARM` is
  denied by default on fresh Android 14+ installs. Play restricts `USE_EXACT_ALARM` to alarm/calendar apps.
  Polling also wakes the phone when there's nothing to fetch.
  [Alarms](https://developer.android.com/develop/background-work/services/alarms) ·
  [Doze](https://developer.android.com/training/monitoring-device-state/doze-standby). **Not a fit.**

### 8. mDNS / "on-demand" LAN discovery

- mDNS/NSD only works while our process is running. Android 16 adds **local network protection**: apps that
  target it will need `NEARBY_WIFI_DEVICES` for raw LAN sockets and mDNS once it's enforced (announced for a later
  release) ([Android 16 behavior changes](https://developer.android.com/about/versions/16/behavior-changes-16)).
  This affects *all* our LAN code. **Track it when we raise `targetSdk`.** It isn't a wake path.

### 9. Foreground-service types and limits (what we may use for the *pull* once awake)

| Type | Limits relevant to us | Use |
|---|---|---|
| `connectedDevice` | No runtime cap. Prerequisite: one of `CHANGE_NETWORK_STATE`, `CHANGE_WIFI_STATE`, … or a Bluetooth runtime permission. CDM association is *not* itself a prerequisite. | Today's Instant receive |
| `dataSync` | 6 h / 24 h in the background (target 35+), can't start from `BOOT_COMPLETED`, `onTimeout()` | Big transfers (already budgeted by `FgBudget`) |
| `shortService` | About 3 min, `onTimeout()` then ANR if not stopped. Not sticky. Still needs a background-start exemption. | Good fit for "woken → pull → done" after FCM or CDM |

Starting *any* FGS from the background needs an exemption: high-priority FCM, CDM
`REQUEST_COMPANION_START_FOREGROUND_SERVICES_FROM_BACKGROUND`, user-disabled battery optimization, boot, and a few
others. Exact alarms only count for "an action that the user requests".
[FGS types](https://developer.android.com/develop/background-work/services/fgs/service-types) ·
[FGS timeouts](https://developer.android.com/develop/background-work/services/fgs/timeout) ·
[Background start](https://developer.android.com/develop/background-work/services/fgs/restrictions-bg-start)

### 10. Making the existing notification less "constant" (not a wake, but cheap)

- **Android 14+ lets users swipe away FGS notifications** (`setOngoing(true)` is ignored except on the lock
  screen and for call/media/navigation). The service keeps running.
  [Android 14 behavior changes](https://developer.android.com/about/versions/14/behavior-changes-all)
- A channel with **`IMPORTANCE_MIN`** (we use `IMPORTANCE_LOW` today) has no status-bar icon and collapses into the
  silent section. The user can also turn off just the "Instant receive" channel, as KDE Connect users do. Received-item
  notifications use a separate channel and are unaffected.
- **Effort:** under a day. It fits with P4 (logo + "Slipstream is connected to <device>").

## Comparison

| Option | Wake latency | Idle battery | Google? | Server? | Doze / OEM | Prompts | Play risk | Effort | Fits rules? |
|---|---|---|---|---|---|---|---|---|---|
| FCM high-priority | Seconds | Best | **Yes** | **Yes (relay)** | Best available | Notif. | Low | Medium + ops | **No** (cloud wake) |
| UnifiedPush/ntfy | Seconds | Distributor's | No | Yes (ntfy) | Distributor's | Install 2nd app | Low | Medium | Partly; poor UX |
| **CDM BLE presence** | **Unknown (spike)** | Low *est.* | No | No | System-bound *est.* | 1 system chooser | Low | Spike 2–3 d, then ~1–1.5 wk | **Yes** |
| Wi-Fi Aware | n/a | n/a | No | No | n/a | Nearby perm. | Low | n/a | No Windows side |
| Nearby Connections | n/a | n/a | Yes | No | n/a | Several | Low | n/a | No Windows SDK |
| WorkManager 15 min | 15 min–hours | Low | No | No | Deferred | None | None | Exists | Yes (fallback) |
| Exact alarms | ≥9 min in Doze | Wasteful | No | No | Rate-limited | Special access | **High** | Small | No |
| FGS + quiet notif. (today+) | Seconds | Resident process | No | No | Needs battery exemption | Notif. | Medium (FGS declaration) | < 1 day | Yes |

## Recommendation

1. **Ship now (cheap, any outcome):** make the Instant receive notification as quiet as Android allows
   (`IMPORTANCE_MIN` channel, Slipstream logo, "Slipstream is connected to <device>", and a line in Settings saying
   it can be swiped away on Android 14+). This covers P4 and most of the "constant notification" complaint.
2. **Spike CDM BLE presence** as the real "ping" (2–3 days). Pass criteria:
   - A Windows PC advertisement can be associated once and matched again after a PC reboot (stable address or UUID).
   - With the phone's screen off for 30+ minutes (natural Doze), appear → `CompanionDeviceService` bound → LAN pull
     completes, p50 ≤ 15 s and p95 ≤ 60 s, on a Pixel and a Samsung.
   - Starting a `shortService`/`connectedDevice` FGS from `onDevicePresenceEvent` works and has network access.
   - It doesn't wake when nothing is queued.
3. **If the spike passes:** make "wake by Bluetooth" the default on devices that have it. Instant receive (FGS)
   becomes an advanced toggle for PCs without BLE. Keep the 15-minute worker.
4. **Fallback if the spike fails:** stay with the quiet FGS (step 1) plus the 15-minute worker. Revisit FCM only if
   the owner decides a Google-relayed *empty* wake is acceptable as an opt-in ("Faster delivery via Google"). The
   design for that is in BACKGROUND_DELIVERY.md step 4.

## What the PC side needs

- **For CDM presence (recommended spike):**
  - A BLE advertiser in the agent (WinRT `BluetoothLEAdvertisementPublisher` via the `windows` crate) with a
    Slipstream service UUID and a short per-pairing tag in the service/manufacturer data, so other people's PCs
    don't wake your phone. No secrets in the advertisement.
  - Start advertising when a phone's outbox or shared shelf becomes non-empty. Stop when that phone acks or
    connects for `/events`, or after a timeout (for example 10 minutes, then back off). Per paired phone.
  - Pairing: add the BLE identity (UUID and tag, plus the address if it's stable) to the pairing QR / `POST /pair`
    response, so the phone can build its CDM association filter. Version the field. This is additive to
    `/lan/v1`.
  - Handle "no Bluetooth adapter" and "radio off" quietly by falling back to today's behaviour.
  - RAM: WinRT publisher only while advertising. Measure the agent's working-set delta (top priority per the
    memory rule).
- **For FCM (only if the owner changes the rule):** an authenticated, rate-limited relay; phone token
  registration over the paired LAN; the PC POSTs an empty wake after a durable enqueue. Needs internet and an
  account or secret per PC.
- **Nothing changes** in `/lan/v1/events`, outbox or shelf routes. The wake only triggers the existing pull.

## Couldn't verify

- How Windows chooses the BLE advertising address (public, static random or rotating), and whether CDM can match it
  without bonding.
- Whether `ObservingDevicePresenceRequest.setUuid` works for advertisement-only (unconnected) presence.
- Background BLE scan cadence for CDM with the screen off, so wake latency in Doze.
- Whether a CDM presence binding grants network access in Doze without the battery-optimization exemption.
- The API levels of the individual presence events (the docs don't state them; the request-based API is Android 16).
- Quick Share's exact wake path. The Wi-Fi Aware support status on Windows in 2026.
- Join's and Pushbullet's Android wake transport (FCM implied, not documented).
- Latency, battery and Doze numbers in the tables are expectations, not measurements.
