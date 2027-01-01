# Ferry

Android ↔ Mac continuity: our own protocol, our own apps, growing to iPhone, iPad, Windows and Linux.

**Spec and plan:** [Ferry: spec and build phases](https://claude.ai/artifact/13p5cB47puGtu6bCdfztvC) is what
gets built, in phases P0 to P13; decisions behind it are in its *Source of truth* section. The phase tables
below (Phase 0 to Phase 6) record the first build plan, which the spec's "Built" column starts from.

```
proto/   wire schema (ferry.proto, protobuf via prost + protox, no system protoc)
core/    Rust core: identity, pairing, trust, discovery, node (sessions), channel framing, file engine
cli/     `ferry` headless peer: test bench, benchmarks, interop
ffi/     UniFFI bindings (Swift and Kotlin)
mac/     menu-bar app (see mac/README.md)
android/ Compose app (see android/README.md)
scripts/ build-apple.sh, build-android.sh, bundle-mac.sh, release-mac.sh, udp-baseline.py
site/    landing page: picks the visitor's system and offers that download from the latest release
```

## Build and test

CI (`.github/workflows/ci.yml`) runs on every pull request: Rust tests and clippy, `cargo audit` and
`cargo deny` (`deny.toml`), the Android unit tests and the FerryLogic Swift tests.

```sh
cargo test --workspace --release        # unit + integration tests (incl. a real SIGKILL crash/resume test)
cargo clippy --workspace --all-targets -- -D warnings
cargo deny check && cargo audit         # licences, sources, advisories
cargo build --release -p ferry-cli      # → target/release/ferry
scripts/build-apple.sh && scripts/bundle-mac.sh && open mac/build/Ferry.app
```

## Landing page (`site/`)

Plain HTML, CSS and two scripts, no build step. `site/site.js` adds the motion (sections fading in, the
animated ferry, the small-screen menu) and leaves the page still when the system asks for reduced motion. `site/download.js` works out the visitor's system (client
hints, then the user agent; an iPad asking for the desktop site still counts as an iPad), reads the newest
published release from the GitHub API and leads with that system's file: the Mac zip, the Windows
installer, the AppImage, the signed full APK. Every other system stays one click away. With no release
yet, or when the API can't be reached, the buttons go to the releases page. Store links go in
`PLAY_URL` and `APP_STORE_URL` at the top of the script once the apps are listed.

```sh
node --test 'site/*.test.mjs'            # detection and file picking (CI job "Landing page")
npx http-server site                     # look at it locally
```

Publishing: turn on GitHub Pages with *GitHub Actions* as the source, then run the **Landing page**
workflow (`.github/workflows/pages.yml`) by hand. It never runs on its own.

## Try it: two CLI peers on one Mac

```sh
F=target/release/ferry
$F --data-dir /tmp/ferryA --name MacA pair-show --dir /tmp/recvA      # terminal 1: prints QR + ticket, keeps listening
$F --data-dir /tmp/ferryB --name PhoneB pair 'ferry://pair?...'       # terminal 2: confirm the same 6-digit code in both
$F --data-dir /tmp/ferryB bench-file /tmp/big.bin 4                   # 4 GiB random file
$F --data-dir /tmp/ferryB send MacA /tmp/big.bin                      # prints MiB/s; Ctrl-C halfway and rerun to see resume
```
On one machine, edit the ticket's `a=` to `127.0.0.1:<port>`. Over Wi-Fi, use the ticket as printed.

Without a camera (P3, typed code): `ferry pair-code` on one device prints 8 digits; `ferry pair-type <digits>`
on the other finds it over mDNS (or add `--peer <id> --addr ip:port`) and pairs.

## Phase 0 status (foundation)

| Exit check | Result |
|---|---|
| Two CLI peers pair from a ticket (6-digit code, bound to the TLS session) | ✅ automated tests + manual run |
| 4 GiB transfer, byte-identical | ✅ loopback, `cmp` identical |
| Resume after the sender is killed | ✅ `cli/tests/crash_resume.rs` (fails on the pre-fix code, passes now) |
| Throughput ≥ 80% of raw UDP on the same path | ✅ 37.7 MiB/s vs 43 MiB/s raw UDP = 88%. **This Mac's UDP is capped by socket-filter extensions (Cisco Secure Client, Tailscale)**: `scripts/udp-baseline.py` shows the ceiling. Measure again over Wi-Fi with the phone in Phase 1 |
| 5,000 × 50 KB at ≥ 60% of bulk | ✅ 83% (`cargo test --release -p ferry-core small_files_throughput -- --ignored`) |
| Hostile input (names, offsets, sizes, oversized messages) | ✅ unit tests + 20k randomized names |
| Mac app runs the core, advertises `_ferry._udp` | ✅ (pairing with the CLI is a manual GUI check, see below) |

**Manual check: Mac app ↔ CLI**
1. `open mac/build/Ferry.app`, then menu bar → **Pair Your Phone…** → **Copy Pairing Link**.
2. `target/release/ferry --data-dir /tmp/ferryB --name PhoneB pair '<ticket>'` and confirm the code on both sides.
3. `target/release/ferry --data-dir /tmp/ferryB send <Mac name> some-file`: it lands in `~/Downloads`.
4. In the app: **Send Files…** while `ferry --data-dir /tmp/ferryB listen` runs.

## Phase 1 status (pairing + file sharing, tested on a vivo V2222, Android 15)

| Check | Result |
|---|---|
| Rust core starts on Android; NSD advertises `_ferry._udp` | ✅ |
| QR pairing Mac app ↔ phone over Wi-Fi | ✅ (campus Wi-Fi blocks mDNS discovery, but direct unicast works) |
| USB link: adb auto-attach, ticket pushed to the phone, code confirmed | ✅ |
| 100 MB Mac → phone over USB | ✅ 29.5 MiB/s, SHA-256 identical, saved in Download/Ferry |
| 100 MB phone → Mac over USB (share/picker) | ✅ SHA-256 identical |
| First USB pairing attempt saved on the Mac only | ⚠️ not reproduced on retry; watch for it |
| Wi-Fi throughput benchmark on a network that allows device-to-device traffic | ⏳ |

Android: `android/README.md`. Install over USB: `adb install -r android/app/build/outputs/apk/full/debug/app-full-debug.apk`.

## Phase 2 status (everyday sync, tested on the vivo V2222 over USB and Wi-Fi)

| Feature | Result |
|---|---|
| Phone notifications on the Mac; dismissing on the Mac clears the phone | ✅ (needs macOS notification permission for Ferry) |
| Find my phone (ring on silent, stop from either side) | ✅ |
| Clipboard Mac → phone (automatic with sync on, or one-shot) | ✅ |
| Clipboard phone → Mac | ✅ via in-app button, Quick Settings tile or Share. Android 10+ blocks background clipboard reads; automatic needs a Ferry keyboard (not built) |
| Links, media controls, battery | ✅ |
| Cable-free on campus Wi-Fi (mDNS blocked) | ✅ stable ports + addresses exchanged in the handshake + check-in on network change |
| Battery | idle sessions close after ~30 s; phone discovery/multicast lock 1 min per 15 min; Mac uses `adb track-devices` instead of polling |

vivo notes: app Info logs are hidden (`log.tag=M`), so Kotlin diagnostics use `Log.w`.

## Phase 3 status (Bluetooth, tested on the vivo V2222 with Wi-Fi off and no cable)

| Check | Result |
|---|---|
| Phone finds the Mac by its rotating Bluetooth presence UUID (low-power background scan) | ✅ |
| L2CAP channel carries the same QUIC/TLS session (no second security protocol) | ✅ link up within about a minute of turning Wi-Fi off |
| Ring, notifications and clipboard over Bluetooth | ✅ |
| Companion association lets the service start from the background | ✅ granted from the app |
| Switch back to Wi-Fi when it returns | built; see the checklist |
| Restart after reboot / force-stop | ⚠️ open the app once to restart the scan |
| Bridge hello is unauthenticated | ⚠️ a nearby device could knock the link offline (denial of service only: QUIC still authenticates every packet) |
| Throughput / battery while a Bluetooth link idles | ⏳ not measured |

## Phase 4 status (Share Cursor, tested on the vivo V2222 over USB/Wi-Fi)

| Check | Result |
|---|---|
| Click, drag, scroll and type from the Mac (Ferry control accessibility service, off by default) | ✅ |
| Cursor crossing at a Mac screen edge, overlay cursor on the phone, Esc / move back to return | ✅ |
| Locked phone | ends the session; unlock on the phone, then push at the edge again |
| Known limit | Mac Accessibility grant must be re-added after each ad-hoc rebuild |

## Phase 5 status (messages and calls, phone is the source of truth)

| Feature | Result |
|---|---|
| Conversations and texts on the Mac (newest 50 threads, last 100 texts, unread dots, search) | ✅ |
| Send and reply from the Mac; incoming texts as Mac notifications with Reply | ✅ |
| One-time codes in texts: code first in the notification, **Copy code** | ✅ |
| Calls: ringing notification with Answer / Decline, hang up, dial from the Mac, recent calls | ✅ (audio stays on the phone) |
| Talk on the Mac over Bluetooth hands-free | ⚠️ trial only, not on macOS 27: it refuses call audio (`mac/README.md`, Trial: talk on the Mac) |
| Read state back to the phone, MMS and group chats, paging | ⏳ not built |
| Play release with SMS and call-log permissions | ⏳ needs Google's permissions declaration |

## Phase 6 status (phone files, Wi-Fi sharing, Do Not Disturb)

| Feature | Result |
|---|---|
| Browse the phone's shared storage from the Mac (full build only; Play can't) | ✅ |
| Download files and folders from the phone (adb pull over USB, Ferry otherwise); upload by drop | ✅ |
| Share the Mac's Wi-Fi with the phone (Android's own Save network dialog is the consent) | ✅ |
| Do Not Disturb both ways (Mac side through the Ferry Focus On / Off Shortcuts) | ✅ |
| Listing paging, Mac Focus changes reaching the phone, WPA3 and enterprise networks | ⏳ not built |

## P1 status (protocol groundwork, spec phase P1)

| Item | Result |
|---|---|
| Hello fields 5 to 8 (features, platform, OS version, LinkInfo); feature intersection | ✅ `core/src/capabilities.rs`, tested both ways |
| Capability table (T2, T50): per peer in the apps (`capabilities()`), published in `docs/capabilities.md` | ✅ `ferry capabilities` regenerates it |
| Service registry (T37): file, events and screen channels registered, not hard-wired | ✅ `core/src/services.rs` |
| Control messages on channel 0 (`control.v2/1`): settings and LinkInfo updates on the open session | ✅ |
| network_tag: keyed per session, equal only on the same access point; the BSSID never leaves | ✅ |
| Transport: UDP 47101 then random (T4), keep-alive 15 s, idle 45 s (T3), QUIC datagrams on | ✅ |
| `network_changed()` (T6) in the core; called by the Android service and the Mac's NWPathMonitor | ✅ core; ⏳ apps not yet run on a device |
| Subnet probe 30 s after a network change for peers nothing has seen (T40) | ✅ found a peer across a /24 in a test |
| `events.ordered/1`: one ordered events stream per direction, priority over file data | ✅ |
| Close codes 0x01 to 0x10 as tabled (0x08 and 0x09 used from P2 and P3) | ✅ `core/src/node.rs` |
| A peer built before P1 still pairs, sends files and events both ways | ✅ CLI from d2741c3 against this build, both directions |
| 1,000 events in order during a 1 GB transfer, none later than 100 ms (loopback) | ✅ worst 4.3 ms, all 1,000 sent while the 1 GB moved (release, `--ignored`) |
| Path switch time Mac with vivo, cable pulled mid-transfer [D5] | ⏳ device test |

## P2 status (reliable transfers, `file.manifest/1`)

| Item | Result |
|---|---|
| Manifest with whole-file BLAKE3, ManifestReply, chunk frames with per-chunk BLAKE3, PackHeader, EntryResult, BatchDone | ✅ `core/src/file/manifest.rs`, channel version 2; older peers keep v1 |
| A file is complete or absent: verified chunks only, whole-file check, fsync, no-replace placement, `name (1).ext` | ✅ |
| Resume from the last whole chunk, also from a different batch (partials keyed by content) | ✅ tested with a damaged partial too |
| Refusals: declined, no space (free-space check), over per-device limits, busy; per-device auto-accept | ✅ core; ⏳ the per-device Ask / auto-accept switch in the apps |
| Folders (structure kept, never mixed into an earlier copy), pause and continue | ✅ core (`pause_transfer`); ⏳ app buttons |
| Retry queue in the core (outbox) | ⏳ not built: resends resume, but nothing re-queues a batch by itself yet |
| 7-day cleanup of partials (T53); failures listed per file for an end screen (`SendReport.failed`) | ✅ core; ⏳ app end screen |
| Download-mark API in the core (`Receiver::set_download_mark`) | ✅ hook; the Mac keeps its own quarantine; Windows and Linux in P6 |
| 10,000 files of 50 KB at ≥ 60% of bulk (loopback, release) | ✅ 61% (234 vs 383 MiB/s); thin margin |
| Sender or receiver killed 20 times at random points; batch completes, files identical, nothing partial | ✅ in-process kills (`cli/tests/transfers.rs`); the SIGKILL CLI test (`crash_resume`) also passes on v2 |
| Disk full | ✅ refused up front by the free-space check; ENOSPC while writing reports NO_SPACE (unit test, no real full disk here) |
| Manifest and frame fuzzers for 1 h | ⏳ 20,000 random inputs in a unit test only; cargo-fuzz targets come with P3.6 |
| 2 GB folder Mac to vivo and back over USB and Wi-Fi with a cable pull | ⏳ device test |

## P3 status (pairing and hardening)

| Item | Result |
|---|---|
| S1 (T15): QR ticket burnt only by a valid proof; after 10 invalid ones a new ticket, and the app shows it | ✅ core + Mac (Pair window swaps the QR); attack tests in `core/src/pairing.rs` |
| Typed 8-digit code, SPAKE2 (RustCrypto, Ed25519) on `ferry/pair/2`, confirmation MAC bound to the TLS exporter (T16) | ✅ core, CLI (`pair-code`, `pair-type`), Mac (show and type), Android (type); pairing-mode mDNS record `p=1` with no part of the code |
| One guess per connection, three wrong codes burn the code, both sides warn | ✅ tested, also with guesses in parallel (at most 3 are ever checked) |
| S3 (T20): `KeyStore` trait in the core; Keychain (Mac), Android Keystore (AES-GCM, StrongBox when present); one-time migration from the 0600 files | ✅; the core moves every old `*.key` file and the presence keys in `peers.json`, then deletes them; ⏳ on-device check on the vivo |
| S4 (T21): bridge caps: 8 overall, 1 per device, 1 per adb serial, 2 to unpaired devices (USB only), 4 hellos in flight | ✅ `core/src/usb.rs` |
| S5: a `ferry://pair` link from another app (or from the Mac over USB) shows the target and needs a tap | ✅ Android |
| S6 (T19): presence rekeyed on forget; still-paired devices get the new key over Control now and in every Hello | ✅ core, Mac and Android re-advertise at once |
| FRY2 signed bridge hello: key, nonce, time (±120 s), Ed25519 signature; nonces never reused; Bluetooth only from paired devices | ✅; `FRY1` peers are refused with "update the other device" |
| Gate before any parser; caps on unauthenticated connections (64 handshakes, 16 per address; 8 pairing connections, 2 per address) | ✅ |
| Identity checks: mismatched ticket key and address, a paired device using another's name, a forgotten device dialing in | ✅ `cli/tests/hardening.rs` |
| cargo-fuzz targets: Hello, framing, Manifest, chunk frames, Event, bridge hello and frames, pairing inputs | ✅ `fuzz/`; 60 s each on every PR, 1 h each nightly (`.github/workflows/fuzz.yml`); FSP frames come with FSP2 in Rust (P9) |
| No key bytes in files on Mac or Android | ✅ tested in the core (`no_key_bytes_in_files_after_migration`) and the Android store (`KeysTest`); ⏳ on the devices |
| Device tests: typed-code pairing Mac with vivo; key migration on the vivo | ⏳ |

## P4 status (Android 17 and Bluetooth fixes)

| Item | Result |
|---|---|
| targetSdk 37; `ACCESS_LOCAL_NETWORK` asked together with Bluetooth (one Nearby devices question), on first launch and from Connection | ✅ app; ⏳ on an Android 17 phone |
| Local network refused: pairing and reconnecting through Android's device picker (`DiscoveryRequest.FLAG_SHOW_PICKER`), whose picks may be dialed without the permission; mDNS stays off; USB and Bluetooth unaffected (T24, T26b) | ✅ app; the Mac advertises a pairing-mode record named after the Mac while a QR code or typed code is shown, so the picker lists it |
| After a reboot or update: the Bluetooth presence scan is re-armed by a boot receiver (no node needed); on Android 16+ companion presence observing (`startObservingDevicePresence`) also starts Ferry through `FerryCompanion` | ✅ app; ⏳ reboot test on an Android 16 or 17 phone |
| Bluetooth send queue capped at 64 KiB with drop-tail (the core's shim), and a 16 KiB pipe to the radio, so QUIC sees loss instead of seconds of buffer and events (stream priority 10) overtake file data | ✅ `core/src/usb.rs` (`udp_to_stream_capped`) |
| Measured here (emulated 200 KiB/s radio, a datagram sent right after a flood): uncapped median 0.74 s, worst 1.02 s; capped median 0.47 s, worst 0.78 s | ✅ `cargo test --release -p ferry-core -- --ignored slow_link_numbers --nocapture`; the kernel buffer on this machine is small, phones buffer more |
| Bluetooth throughput, idle battery and event delay behind a file on the vivo | ⏳ device test |

## P5 status (nearby direct link, `link.upgrade/1`)

| Item | Result |
|---|---|
| Host election for every pair of platforms (Android hosts for anyone; Windows and Linux for Apple; two Apple devices never; ties go to the larger device id), retry with the other host after a failure | ✅ `core/src/upgrade.rs` (`elect`, table test) |
| Network name `DIRECT-Fy-<6 hex of BLAKE3(pairing)>` fixed per pairing; 32-character passphrase fresh each time, sent only inside the session | ✅ |
| Trigger: a send over 5 MB (or screen control or camera) while only Bluetooth links the two, or both are on different Wi-Fi; files over 500 MB also on the same Wi-Fi; never with a USB cable | ✅ automatic in `send_files`; apps call `request_direct_link` |
| Exchange: UpgradeRequest, UpgradeOffer (now also carrying the size and purpose for the joiner's question), UpgradeResult, UpgradeClose; the joiner waits for a path to the host before answering; the host closes after 60 s without stream traffic (10 s after files, unless only Bluetooth is left); both clean up when the session ends | ✅ `cli/tests/direct_link.rs` with fake radios over loopback |
| Backoff 10 s, 30 s, 120 s per peer | ✅ |
| Android host: local-only hotspot with Ferry's name on Android 16+ for a computer, Wi-Fi Direct group on 10 to 15 and always for another phone (which joins as a Wi-Fi Direct client and keeps its Wi-Fi) | ✅ app (`Direct.kt`); ⏳ [D6] on three phone makers, [D10] |
| Mac join through CoreWLAN: asks first (Allow Once, Always for This Device, Decline), writes a marker with the previous Wi-Fi, goes back to it on close and at the next launch after a crash | ✅ app (`DirectLink.swift`); ⏳ 20 runs including Ferry killed mid-transfer |
| Share-sheet fallback: a big send over Bluetooth with no direct link offers Send over Bluetooth, Share another way (system share sheet) or Cancel | ✅ Android |
| 1 GB Mac with Android and no shared Wi-Fi, measured speed | ⏳ device test |
| Not yet: Android with Android over Wi-Fi Aware (Wi-Fi Direct is used, the spec's fallback); the Mac can't drop the joined network's default route without admin rights, so it has no internet while joined (the phone's network has none) | |

## P6 status (Windows and Linux app)

`desktop/` is a Tauri 2 app on the core with its own Cargo workspace (the GUI stack stays out of
the core's builds). `cd desktop && cargo run` on Linux needs WebKitGTK 4.1, GTK 3, librsvg and
Ayatana AppIndicator (see the CI job for the package names); on Windows, WebView2.

| Item | Result |
|---|---|
| P6.1 Window: pairing (QR code shown, typed 8-digit code both ways, pasted link), device list, send files, transfers with progress and Cancel, settings; closing the window keeps Ferry in the tray | ✅ builds, lint-clean, starts under Xvfb here; ⏳ on a Windows and a Linux desktop |
| P6.2 Discovery with the core's mdns-sd | ✅; ⏳ [D4] beside Avahi and Windows' own mDNS |
| P6.3 Download marks (S8): Mark of the Web on Windows, `user.xdg.origin.url` on Linux, in the core so the CLI marks too | ✅ `cli/tests/download_marks.rs` (Linux here, Windows in CI) |
| P6.3 Key store: Windows Credential Manager (DPAPI, per user), Secret Service on Linux; 0600 files when there is none | ✅ |
| P6.4 Clipboard sync both ways without echo; links from the phone open in the browser (http and https only); Continue on, in the tray and per device, sends the copied link or text | ✅ `desktop/src/logic.rs` tests |
| P6.6 Linux direct link through NetworkManager: hosts an access point when the adapter can, joins with no default route or DNS after asking; profiles left by a crash are removed at start | ✅ code; ⏳ [D6] |
| P6.7 USB to Android through adb (PATH or ANDROID_HOME) | ✅ the core's watcher |
| P6.8 Linux: phone notifications as desktop notifications; Windows: off by default (Phone Link) | ✅ |
| P6.5 Linux Bluetooth: BLE peripheral like the Mac (rotating presence UUID, the Ferry GATT service with the L2CAP PSM, unencrypted LE channel), bridged into the core as `ble:` (paired devices only), so Android needs no change | ✅ code, PSM and UUIDs pinned to Android's by a test; ⏳ with a phone |
| P6.6 Windows direct link: hosts a Wi-Fi Direct legacy access point (WinRT), joins with a temporary manual WLAN profile through `netsh wlan` after asking; profiles left by a crash are removed at start | ✅ builds for Windows (CI and a cross-check here); ⏳ [D6] |
| P6.8 Texts from an Android phone in the window (conversations, a conversation, reply), new texts as notifications | ✅ |
| Not yet: Windows Bluetooth (needs a GATT pipe on Windows and in the Android app; Windows has no public LE L2CAP), inverted-role advertising for iPhones (P7), the browser extension shared with the Mac, signed installers | |

## P7 status (iPhone and iPad)

`ios/` is the SwiftUI app for iOS and iPadOS 26 on the same core (FerryCore and FerryLogic come
from `mac/`). `scripts/build-apple.sh` now builds the iOS slices too; then `cd ios && xcodegen`
and open `Ferry.xcodeproj`. CI builds it for the simulator.

| Item | Result |
|---|---|
| P7.1 Pairing by QR (camera) or typed code; keys in the Keychain (this device only) | ✅ builds in CI; ⏳ on an iPhone; AccessorySetupKit waits on [D9] |
| P7.2 Share extension queues files (or a link) for a paired device; the app sends what waits whenever it's open and the device is reachable; failed sends wait too; long sends run in a continued-processing task with the system progress; senders say "Open Ferry on <iPhone>" when it doesn't answer (Android, Mac, desktop) | ✅ queue logic tested in FerryLogic; ⏳ background behaviour on an iPhone |
| P7.3 Local Push Connectivity | ⏳ needs Apple's entitlement first |
| P7.4 Inverted roles: computers and Android advertise the fixed Ferry service while an iPhone or iPad is paired (platform kept from each Hello in the trust store) and serve nonce‖tag; the iPhone scans for it (also in the background), checks it's a paired device, then opens the L2CAP channel | ✅ core and its test (`cli/tests/iphone.rs`); Mac and Linux serve it; ⏳ with an iPhone |
| P7.5 Joining a computer's or Android phone's network (NEHotspotConfiguration, join once, asks first) | ✅ builds; ⏳ [D6]; AWDL with a Mac and Wi-Fi Aware between iPhones: not yet ([D7], [D11]) |
| P7.6 Send Clipboard button; paste prompt when Ferry opens with something new copied; a link shared to Ferry opens on the other device | ✅ |
| P7.7 Linux: iPhone notifications and texts over Bluetooth (ANCS, MAP) | not yet ([D3]) |

## P8 status (phone features and release 1.0)

Every app is version 0.1.0 (`scripts/check-version.sh`, checked in CI). A version tag (`v0.1.0`)
runs `.github/workflows/release.yml`, which builds Android (Play bundle, Play and full APKs), Mac,
Linux (.deb, AppImage, Flatpak) and Windows (MSI, installer) and puts them on a draft GitHub
release. Signing and notarisation run only when their secrets are set. Nothing is published: the
draft, App Store, Play and Flathub uploads are done by hand.

| Item | Result |
|---|---|
| P8.1 Calls: Android sends caller name and number; Answer, Decline and Reply by text (decline, then the phone texts the caller) from the Windows and Linux window; Mac answers on the Mac or the phone (TalkOnMac) | ✅ desktop and Android; ⏳ Mac hands-free on devices [D12]; Linux PipeWire hands-free audio not yet [D13] |
| P8.2 Codes: the core finds the one-time code in a text (`core/src/codes.rs`, several languages, skips amounts, phone numbers, times); Android sends a Code event; Mac, Windows and Linux show it with Copy (Linux in the notification, Windows in the window); copied codes are marked sensitive and cleared after 60 s; never logged or stored | ✅ core tests; ⏳ on devices; iPhone codes on Linux wait on [D3] |
| P8.3 ClipboardItem (text, PNG) with a sensitive mark: EXTRA_IS_SENSITIVE on Android, the concealed type on Mac, `x-kde-passwordManagerHint` on Linux, no history, cloud or monitoring on Windows, local-only and expiring on iPhone; automatic sync never sends a password manager's copy, Send Clipboard does (marked) | ✅ |
| P8.4 Phone Link rule: Windows checks for Phone Link and asks once per phone "Do you use Phone Link with …?"; on yes it sends PhoneLinkState and the phone stops sending that computer notifications, texts, codes and calls; a Phone Link switch per phone in the window | ✅ Android rule tested (`Phase8Test`), desktop rule tested; ⏳ detection on Windows [D18] |
| P8.5 Play SMS and call-log declaration | ⏳ yours to submit in the Play Console |
| P8.6 Release builds: draft release from a tag | ✅ workflow; ⏳ first tag; MSIX, App Store and Play uploads by hand |

## P9 status (cursor and keyboard over datagrams)

`core/src/fsp2.rs` is FSP2 (`screen.fsp2/1`, documented in `docs/screen-protocol.md`): motion in
QUIC datagrams where the newest wins, clicks fenced to the move they follow, keys and scrolls in
order, epochs, a heartbeat, release-all. Keys travel as USB HID usages (`core/src/keymap.rs` maps
them to Linux, Windows and Mac codes). Place a computer beside this one (Windows and Linux: in the
device list; Mac: Share Cursor and Cursor Crosses At) and push the pointer past that edge.

| Item | Result |
|---|---|
| P9.1 FSP2: motion datagrams, epochs, fencing, heartbeat, release-all; a silent source leaves no key held | ✅ `fsp2` tests and `cli/tests/fsp2.rs` (two real nodes) |
| P9.2 Capture and injection: Windows low-level hooks and SendInput; X11 XInput 2 raw events, grabs and XTest; Mac event taps and CGEvent posting | ✅ builds, desktop logic tested; ⏳ on real machines; Wayland portals and libei not yet (the window says so) |
| P9.3 Layout (which edge each computer sits at), edge crossing after an 8 px push, Ctrl+Alt+Esc (Control-Option-Escape on a Mac); S7: off by default per device, an indicator while another computer is in control, nothing posted on the Windows lock screen | ✅; ⏳ on devices |
| P9.4 File drag across the edge | not yet (DROP_FILE is in the protocol) |
| Exit: latency at p99 on a timing rig, a 1 h soak with 5% loss | ⏳ needs the rig [D5] |

## P10 status (remote phone)

Use an Android phone, even locked and far away, from a computer (developer mode). On the phone:
Developer options and Wireless debugging on, this computer's adb key allowed once, and Remote
phone turned on in Ferry (off by default, and never switched on by "Turn on all sharing"). Then
**Use phone** in the Windows and Linux window. The Mac app doesn't have it: each session needs wireless
debugging turned on at the phone first.

| Item | Result |
|---|---|
| P10.1 adb carried inside the Ferry session (`core/src/tunnel.rs`, channel 0x05): the phone connects each stream to its own wireless debugging port, only for computers it allows; the fallback straight to that port on the same Wi-Fi is `RemotePhone::start_direct` | ✅ `cli/tests/tunnel.rs`; ⏳ [D15] |
| P10.2 Server inside the app (`remote/Server.kt`), started over adb as the shell user: the screen mirrored into H.264 media frames (`core/src/media.rs`, shared with P11), touch, keys, wheel, text, Back, Home, Recents, Power, phone screen off | ✅ builds; ⏳ on a phone |
| P10.3 Viewers: Windows and Linux (WebCodecs); the laptop's own login first each session (Windows Hello, polkit); an ongoing notification on the phone while a computer is connected; ending the session stops the server and turns wireless debugging off | ✅ builds and unit tests; ⏳ [D15] |
| P10.4 iPhone Mirroring item on the Mac for iPhones; Extend Unlock guidance | ✅ link; guidance text not yet |

Decided (1 January 2027): starting a session while the phone is far away needs wireless
debugging turned back on, and you turn it on at the phone. Ferry gets no WRITE_SECURE_SETTINGS
grant and never turns it on itself; ending a session turns it off.

## P11 status (phone as camera)

A phone's camera on a computer. On the phone, turn on **Camera** in Ferry (off by default, never
switched on by "Turn on all sharing"; on an iPhone it works only while Ferry is on screen). Then
**Camera** in the Windows and Linux window, or **Use as Camera…** in the Mac menu. An iPhone with
a Mac uses Apple's Continuity Camera; the Mac menu explains it.

| Item | Result |
|---|---|
| P11.1 Media channel (`core/src/camera.rs`, channel 0x04, `media.camera/1`): Start, Stop and Keyframe on a bi stream, frames on a uni stream in the P10 media format; more than 200 ms queued drops to the next keyframe; per-computer permission, one desktop at a time, turning Camera off ends a session with a reason | ✅ `cli/tests/camera.rs` and unit tests |
| P11.1 Android: Camera2 into MediaCodec (H.264, HEVC when asked), in a camera foreground service so it keeps going with the screen locked; iPhone: AVCaptureSession into VideoToolbox, foreground only | ✅ builds and unit tests; ⏳ [D16] |
| P11.2 Camera windows: Windows and Linux (WebCodecs, turned upright), Mac (AVSampleBufferDisplayLayer); the last picture stays when the phone stops | ✅ builds; ⏳ [D16] |
| P11.2 Linux virtual camera: a v4l2loopback device fed by ffmpeg (both installed by the user) | ✅ unit tests; ⏳ [D16] |
| P11.2 Mac camera extension and Windows media source (MFCreateVirtualCamera), so Zoom, Meet and Teams can pick the phone there; PipeWire camera node on Linux | ❌ not built yet |
| P11.3 USB webcam mode and Continuity Camera guidance | ✅ text in the camera windows and Mac menu |

## P12 status (new-phone mode)

Photos, videos, contacts and calendars from an old phone to a new one after setup, iPhone to
Android and back. On both phones: **Moving to a new phone…**, then pick which is which. During
setup the official tools come first (Transfer to Android, Google's cable route, Move to iOS);
only they move messages, call history and app data, and the report says so.

| Item | Result |
|---|---|
| P12.1 MIGRATE batches over file.manifest/1 (`core/src/migrate.rs`, `migrate/1`): the new phone accepts them only from the phone it picked, skips content it already imported (duplicates by hash), and hands each file to the app's importer; the old phone's ledger makes a stopped run resume; MigrateReport (event 34) lists what moved and what can't, with the official route | ✅ `cli/tests/migrate.rs` and unit tests |
| P12.2 Contacts as vCard 3.0 and calendars as iCalendar, written and read in the core (`migrate/cards.rs`) so both apps only map their own stores; dates kept | ✅ unit tests (round trips, an iPhone export, all-day dates) |
| P12.2 Android: MediaStore, ContactsContract and CalendarContract export and import; iPhone: PhotoKit (iCloud-only items downloaded first or counted), Contacts and EventKit | ✅ builds and unit tests; ⏳ one iPhone and one Android phone, both directions |
| P12.3 The official tools named first on both screens | ✅ |

## P13 status (relay, benchmark, extras)

| Item | Result |
|---|---|
| P13.1 Self-hosted relay (`relay/`, `ferry-relay`, with `relay/Dockerfile`): opt-in, off by default; a self-signed certificate made on first start and pinned by its BLAKE3 hash on each device (`core/src/relay.rs`), so no certificate authority is trusted; only device ids listed in `allowed.txt` get in, and there is no password. Set with `ferry relay <address> <pin>` or `set_relay` in the apps' core; used from the next start | ✅ `relay/tests/relay.rs` (two devices through the relay; unlisted device and wrong pin refused); ⏳ two devices on different networks |
| P13.1 Relay setting in the apps' screens | ❌ not built yet (CLI and core only) |
| P13.2 Benchmark page (`docs/benchmark.md`): loopback figures measured, every device target listed as not measured until run | ✅ |
| P13.3 Receive from anyone for 10 minutes | ✅ see "Sharing with anyone nearby" below |
| P13.4 Wi-Fi Aware between iPhone and Android (experiment) | ❌ not built yet |

## Phone extras on Windows and Linux

The Mac app's phone extras, in the Windows and Linux window (`desktop/src/phone.rs`, `desktop/src/dnd.rs`).
They use the existing events, so the Android app needs no change.

| Item | Result |
|---|---|
| Phone notifications with the phone's own buttons and **Dismiss** (dismissed on the phone too), in the window and as desktop notifications; reply buttons open a reply box in the window (desktop notifications here can't take text); removed from the desktop when the phone removes them (Linux) | ✅ `phone.rs` tests; ⏳ on a desktop with a phone |
| Find my phone: **Ring** under More, stopped from the window or the phone | ✅; ⏳ with a phone |
| Battery in the device row; what the phone plays, with previous, play/pause and next | ✅ `phone.rs` tests; ⏳ with a phone |
| Phone files: **Files** under More lists the phone's shared storage (Files must be on for this computer in Ferry on the phone), downloads picked files and folders, uploads to Download/Ferry; paths with `.` or `..` are refused here as on the Mac | ✅ `phone.rs` tests; ⏳ with a phone |
| Do Not Disturb: the button on the phone's Home page; *Settings → Do Not Disturb follows my phone* (off by default) syncs both ways without echoes, through GNOME's banner switch, KDE Plasma's notification inhibition, or a Windows 11 Focus session | ✅ `dnd.rs` tests; ⏳ on GNOME, Plasma and Windows 11 |
## Phone sound on a computer (`media.audio/1`)

What an Android phone plays (music, video, games; never calls), heard on a paired computer. The
computer asks over channel 0x06 (`core/src/audio.rs`); the phone needs **Sound** on for that
computer (off by default, never turned on by "Turn on all sharing"), and Android shows its own
capture prompt each session. The sound is 48 kHz stereo 16-bit PCM in 10 ms chunks (1.5 Mbit/s); the
phone drops what has waited more than 200 ms, so it never drifts behind.

| Item | Result |
|---|---|
| Core: Start/Started/Refused/Stop/Stopped, the audio record format, a time-bounded queue, one computer at a time, Sound turned off ends it | ✅ `core/src/audio.rs` tests, `cli/tests/phone_audio.rs` |
| Android: AudioPlaybackCapture after the capture prompt (opened directly, or from a notification when Android doesn't let it open), in a mediaProjection foreground service with its own notification; stopping from Android's own controls tells the computer | ✅ unit tests; ⏳ on a phone |
| Windows and Linux: **Play phone sound here** under More, and **Phone sound here** in the remote-phone viewer (Web Audio) | ✅ builds; ⏳ with a phone |
| Mac: **Play Phone Sound** in the phone's menu (AVAudioEngine) | ✅ builds; ⏳ with a phone |
| Not here: iPhone (iOS lets no app share other apps' sound); call audio (Android never shares calls this way: it needs Bluetooth hands-free, which the Mac trial and Phone Link use) | |
## Sharing with anyone nearby (P13.3)

For 10 minutes, off by default, a device takes files from devices it isn't paired with, and its
person is asked about every offer before anything is saved (`core/src/drop.rs`).

- **From Ferry**: the receiving device adds `r=1` to the pairing-mode mDNS record, so Ferry nearby
  lists it; the sender dials it with ALPN `ferry/drop/1`. TLS encrypts it, but the key isn't
  checked against the trust store (the sender is a stranger by design), and the connection is
  capped like a pairing attempt. Nothing is paired by it.
- **From a browser** (no app): a small page at `http://<device>:<port>/?k=<key>`, shown as a link
  and a QR code. It sends files (each offer asked about, each accepted file uploaded once at
  exactly its size) and downloads files shared by link. Every request needs the 128-bit key; the
  page sends CSP, `nosniff` and `no-referrer`; chunked bodies are refused. It is plain HTTP on
  the local network, which the window says.

Received names are cleaned, never replace a file, and get the download mark (`ferry://device/anyone`).

| Item | Result |
|---|---|
| Core: window, mDNS `r=1`, app offers, share page, link sharing, caps (2 offers waiting, 16 page connections, 1000 files, free space) | ✅ `core/src/drop.rs` tests, `cli/tests/share_nearby.rs` |
| Windows and Linux: **Share with anyone nearby** (receive with QR code, share by link, send to someone nearby) | ✅ builds; ⏳ on devices |
| Mac: **Receive from Anyone for 10 Minutes** and **Send to Someone Nearby** under Share Nearby | ✅ builds; ⏳ on devices |
| Android: **Share with anyone nearby** on the main screen, sending only (a paired computer sends to the phone directly) | ✅ with a Mac |
| Not here: iPhone and iPad (they can use the share page in Safari) | |
## The phone as a remote

An Android phone works as a touchpad, keyboard, slide clicker and media remote for a paired
computer, and runs commands saved on it (**Remote** beside the computer in Ferry on the phone).
Input goes over FSP2 like another computer's mouse and keyboard, so the computer must allow the
phone first (off by default), shows its indicator, and Ctrl+Alt+Esc (Control-Option-Escape on a
Mac) stops it.

| Item | Result |
|---|---|
| Touchpad (drag, tap, two-finger tap for right click, three-finger tap for middle click, two-finger scroll, and three-finger swipes on a Mac: Spaces, Mission Control, app windows), typing (US layout: `keymap::char_to_hid`, `text_keys` in the FFI), slides (arrows, F5, Esc), media (play/pause, next, previous, volume, mute) | ✅ keymap tests, Android unit tests; ⏳ with a phone |
| Media keys: mute and volume are keyboard-page usages; play/pause, next and previous use Ferry's codes 0xF0 to 0xF2; Windows sends them as media virtual keys | ✅ tests; ⏳ on Windows and Linux; the Mac takes volume only |
| Saved commands (`CommandListRequest`, `CommandList`, `RunCommand`, `CommandResult`, events 35 to 38): Windows and Linux run commands the person saved in Settings, for phones allowed under their More; the Mac runs the Shortcuts in the folder named “Ferry” for phones allowed with **Use as a Remote**. The phone names a command by id only; a notification says which phone ran what | ✅ `desktop/src/logic.rs` tests, proto vectors; ⏳ with a phone |
## Instant hotspot

An Android phone's hotspot for a computer with no internet (`core/src/hotspot.rs`, `desktop/src/hotspot.rs`,
`mac/Sources/Ferry/PhoneHotspot.swift`, `android/.../Hotspot.kt`). Android lets no app switch the hotspot on or read
its name and password, so the person types them once in Ferry on the phone, and the phone turns the computer's ask
into a one-tap notification that opens the hotspot setting. The computer then joins.

| Item | Result |
|---|---|
| Off until the person turns it on, twice: the phone shares its hotspot only with computers switched on under *Instant hotspot* (and withdraws it when one is switched off, at once or when it's next in reach, or forgotten, if it's in reach then); the computer asks by itself only with *When the internet drops…* (Windows, Linux) or *Join Hotspot When Offline* (Mac) on | ✅ |
| The password: required (an open hotspot isn't shared or joined, since anyone nearby could take its name); sealed with the Android Keystore on the phone, in the Keychain on the Mac, in Credential Manager or the Secret Service on Windows and Linux (never in settings; with no Secret Service nothing is kept); sent only over the paired connection | ✅ `hotspot.rs` tests, `HotspotTest` |
| When to ask: offline for 15 s (blips don't count), then ask and try to join every 10 s for 3 minutes; ask again after 5 minutes, at most 3 times per stretch offline; leaving by hand stops the automatic asks until the computer is back online another way. One rule set in the core for all three computers | ✅ `core/src/hotspot.rs` tests |
| Asking over Bluetooth (the Mac and Linux keep a Bluetooth link to the phone with no Wi-Fi); Windows has no Bluetooth link yet, so it tries to join when the person turns the hotspot on | ✅ code; ⏳ with a phone |
| Joining: Linux through NetworkManager (profile *Ferry phone hotspot*, never auto-connects), Windows through `netsh wlan` (same name, manual), the Mac through CoreWLAN (needs Location access to see network names, like Share Wi-Fi); **Use phone hotspot** and **Leave phone hotspot** by hand | ✅ code; ⏳ on each system with a phone |
| iPhone: Apple's own Instant Hotspot covers it | – |
## Photos and scans from the phone

An Android phone's recent photos on a computer, and a photo or a document scan taken on the phone for it
(`core/src/photos.rs`, `android/.../Photos.kt`, `mac/Sources/Ferry/PhonePhotos.swift`, the desktop window).

| Item | Result |
|---|---|
| Off until the person allows each computer under *Photos and scans* on the phone (Android then asks for photo access, or the photos picked on Android 14+); a computer that isn't allowed gets a note saying so | ✅ `PhotosTest` |
| **Recent photos** (Windows and Linux; on the Mac, Browse Files has them): the 24 newest with previews (256 px, at most 32 KiB each, checked again on the computer); the ones picked come as an ordinary transfer into Downloads; the computer names photos only by the phone's own ids, which must be digits | ✅ `photos.rs` and `PhotosTest` tests; ⏳ with a phone |
| **Take photo** and **Scan document**: the phone shows a notification (or opens the camera at once while Ferry is open), the person takes it with the phone's camera app, and it comes under the name the computer asked for. A scan is one PDF, greyscale with more contrast (no edge finding yet): after each page the phone asks to add another or send, up to 20 pages. On the Mac it goes on the clipboard, ready to paste, like Continuity Camera; on Windows and Linux it opens in its app. Cancelling on the phone tells the computer | ✅ code; ⏳ with a phone |
| iPhone: Apple's own Continuity Camera covers a Mac | – |
## Unlock the computer with the phone (Linux)

A Linux lock screen unlocked by an Android phone after the person confirms on the phone, every time
(`core/src/unlock.rs`, `pam/`, `desktop/src/unlock.rs`, `android/.../Unlock.kt`; the design is spec section 12).

| Item | Result |
|---|---|
| Off on both sides until turned on: *Unlock this computer's lock screen with my phone* in the desktop settings, then *Unlock your computers* for that computer on the phone. The computer keeps the phone's key only after the person checks the same six-digit code on both screens | ✅ |
| The phone's key: P-256 in the Android Keystore (StrongBox where the phone has it), usable only right after its own fingerprint, face or screen-lock check, every time. Ferry asks Android to stop the key when a fingerprint or face is added, but Android may keep it because the screen lock can confirm too; adding one needs the screen lock itself. Android 11 or newer with a screen lock | ✅ code, `UnlockTest`; ⏳ with a phone |
| Each try: a fresh 32-byte challenge; the phone signs it with both device ids, the account and the time; the computer accepts the answer once, within 30 s, only over USB, Bluetooth, the same local network or the same Wi-Fi access point (never the relay alone), and stops after 3 refused or failed tries or 72 hours after the last sign-in with the password (the session's sign-in from logind, then every unlock Ferry didn't do; when the system doesn't say, from when Ferry started) | ✅ `core/src/unlock.rs` tests |
| `pam_ferry.so` answers only for the account whose socket it is (owned by that user, in their runtime folder), never for root, waits at most 25 s, and never returns a failure: anything but a signed yes falls through to the password. It doesn't answer for `sudo`, `su`, `polkit-1`, `login`, `sshd` and the like, even when added to their PAM files: the answer comes from the user's own session, so there it would hand out more than an unlocked screen. No Ferry running (after a restart, at the first sign-in) means the password | ✅ `pam/` tests, and checked with `pamtester` against a test socket |
| Windows (needs the password kept encrypted to the phone) and the Mac (no public way) | not built |

To use it, build the module with `cargo build -p pam-ferry --release`, copy `target/release/libpam_ferry.so` to your
system's PAM folder as `pam_ferry.so` (`/usr/lib/x86_64-linux-gnu/security/` on Debian and Ubuntu,
`/usr/lib64/security/` on Fedora), and add this as the first `auth` line of your screen locker's own PAM file only
(`/etc/pam.d/gdm-password` on GNOME, `kde` on Plasma, `swaylock`, `xscreensaver`), never `common-auth`, `login`,
`sudo` or `polkit-1`:

```
auth sufficient pam_ferry.so
```

## Check for Updates

Every desktop app has **Check for Updates…**, and all of them read the newest *published* GitHub release
(drafts and prereleases never count):

- **Mac**: in Ferry's Settings page (click the menu-bar icon, then Settings; Ferry is a menu-bar app, so it has no app-name menu),
  with Sparkle checking once a day too. Release builds read `appcast.xml` from the newest release; see
  `mac/README.md` → Updates for the signing key and the `FERRY_SPARKLE_ED_KEY` secret.
- **Windows and Linux**: in the tray menu and under Settings in the window (`desktop/src/updates.rs`). It asks
  GitHub's releases API, compares versions and offers the release page, where the person picks the installer,
  MSI, AppImage, .deb or Flatpak that matches how they installed Ferry. Settings → **Check for updates
  automatically** (on by default) checks a minute after start and then daily, with one notification per new
  version, and the tray item turns into "Update to Ferry x.y.z…".
- **Android and iPhone**: the stores update them; the landing page offers the newest APK.

## Shared test vectors and wire pins

`testvectors/` holds the cross-language contract: presence tags and BLE UUIDs, pairing tickets, the bridge
hello, links the apps open, and one example of every protobuf message (bytes plus proto3 JSON). The Rust core
generates and checks them (`core/src/vectors.rs`, `proto/tests/wire.rs`); the Android (`VectorsTest.kt`) and
Mac (`VectorsTests.swift`) unit tests check what each app does natively against the same files. Every field and
enum value number is pinned in `proto/tests/field_numbers.txt`, so a renumbered or retyped field fails CI.

After an intended change, regenerate and review the diff:

```sh
FERRY_UPDATE_VECTORS=1 cargo test -p ferry-core vectors
FERRY_UPDATE_VECTORS=1 cargo test -p ferry-proto --test wire
```

## License

MIT, see `LICENSE`.
