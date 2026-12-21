# Ferry benchmark (P13.2)

Every target in the spec, with what has been measured and where. Figures from devices are added
as the device tests (D1 to D18) are run; until then they read **not measured**, never an estimate.

## Measured in software

Loopback on one machine (a 4-core Linux cloud container, release build), from
`cargo test -p ferry-cli --release --test benchmark -- --ignored --nocapture` on 21 December 2026.
Loopback has no radio, so these show Ferry's own overhead, not what a Wi-Fi link gives.

| What | Result |
|---|---|
| One 512 MiB file (file.manifest/1, hashed and verified) | 251 MB/s |
| An event send call (opens a stream and waits until the other side takes it) | 28 ms median, 30 ms 99th percentile |
| Event delay behind a 1 GB transfer, 1,000 events (P1, `cli/tests/events.rs`) | 4.3 ms worst |
| Phone camera frames, 60 KB at 30 fps: spread of arrival delay | 0.25 ms median, 0.62 ms 99th percentile |
| Relay: two devices that only know each other's relay connect and exchange data; an unlisted device and a wrong pin are refused (`relay/tests/relay.rs`) | passes |

## Targets that need devices

| Target | Device test | Result |
|---|---|---|
| Path switch time, QUIC windows on a phone, cursor latency | D5 | not measured |
| Direct link: join time, 10 MB/s or more, host keeps its Wi-Fi, three phone makers | D6 | not measured |
| AWDL between iPhone and Mac with no router | D7 | not measured |
| Bluetooth link: throughput, idle battery, event delay behind a file | D8 | not measured |
| Wi-Fi Aware between iPhones and an iPad | D11 | not measured |
| Remote phone over wireless debugging | D15 | not measured |
| Phone camera delay, glass to glass, into each desktop, over Wi-Fi and the direct link | D16 | not measured |
| Windows Bluetooth GATT pipe throughput | D17 | not measured |
| New-phone mode: 10,000 photos, contacts and calendars, both directions, resumed run | P12 exit | not measured |
| Relay: two devices on different networks connect only through the user's relay | P13 exit | not measured |
