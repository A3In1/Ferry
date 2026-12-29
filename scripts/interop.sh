#!/usr/bin/env bash
# Runs cli/examples/interop.rs with its phone half and computer half on two systems.
#   scripts/interop.sh local   <phone binary> <computer binary>   both on this machine
#   scripts/interop.sh android <phone binary> <computer binary>   phone in the running emulator (adb)
#   scripts/interop.sh ios     <phone binary> <computer binary>   phone in the booted simulator ($SIM)
#   scripts/interop.sh wine    <phone binary> <computer .exe>     computer half under Wine
# The computer half prints PASS or FAIL for each feature and exits 1 if any failed.
set -euo pipefail

mode=$1 phone=$2 computer=$3
PORT=47301
work=$(mktemp -d)
pc_dir=$work/pc
reach=127.0.0.1
pid=
pusher=
extra=()

cleanup() {
  if [[ -n "$pid" ]]; then kill "$pid" 2>/dev/null || true; fi
  if [[ -n "$pusher" ]]; then kill "$pusher" 2>/dev/null || true; fi
  echo "--- phone half's log"
  tail -40 "$work/phone.log" 2>/dev/null || true
}
trap cleanup EXIT

wait_ready() { # <command that prints the ready line>
  for _ in $(seq 120); do
    if line=$("$@" 2>/dev/null) && [[ "$line" == READY* ]]; then
      echo "$line" > "$work/ready.txt"
      return 0
    fi
    sleep 1
  done
  echo "the phone half never got ready"
  return 1
}

case "$mode" in
  local)
    "$phone" phone --dir "$work/phone" --port $PORT --platform android > "$work/phone.log" 2>&1 &
    pid=$!
    wait_ready cat "$work/phone/ready.txt"
    ;;
  android)
    adb push "$phone" /data/local/tmp/interop > /dev/null
    adb shell chmod 755 /data/local/tmp/interop
    adb shell rm -rf /data/local/tmp/io
    # the emulator's own network: the host reaches its port through a redirect, it reaches the
    # host at 10.0.2.2
    adb emu redir add udp:$PORT:$PORT
    # the emulator's network comes up a little after boot
    timeout 120 adb shell 'until ping -c 1 -W 1 10.0.2.2 > /dev/null; do sleep 1; done' ||
      echo "the emulator can't reach the host yet"
    reach=10.0.2.2
    adb shell "cd /data/local/tmp && ./interop phone --dir /data/local/tmp/io --port $PORT --platform android \
      --pair-from /data/local/tmp/io/handoff" > "$work/phone.log" 2>&1 &
    pid=$!
    wait_ready adb shell cat /data/local/tmp/io/ready.txt
    # a connection into the emulator through the redirect doesn't always get through, so the
    # phone starts each pairing (as a real phone scanning a QR code does); the computer's
    # requests go in through adb
    extra=(--handoff "$work/handoff")
    (while sleep 1; do
      if [[ -f "$work/handoff" ]]; then adb push "$work/handoff" /data/local/tmp/io/handoff > /dev/null; fi
    done) &
    pusher=$!
    ;;
  ios)
    # simulator processes share the Mac's network
    xcrun simctl spawn "$SIM" "$(cd "$(dirname "$phone")" && pwd)/$(basename "$phone")" \
      phone --dir "$work/phone" --port $PORT --platform ios > "$work/phone.log" 2>&1 &
    pid=$!
    wait_ready cat "$work/phone/ready.txt"
    ;;
  wine)
    export WINEDEBUG=-all WINEPREFIX=$work/wine
    "$phone" phone --dir "$work/phone" --port $PORT --platform android > "$work/phone.log" 2>&1 &
    pid=$!
    wait_ready cat "$work/phone/ready.txt"
    pc_dir="Z:${work//\//\\}\\pc"
    # Ubuntu's wine64 package has no `wine` launcher
    wine=$(command -v wine || echo /usr/lib/wine/wine64)
    "$wine" wineboot --init > /dev/null 2>&1 || true
    computer="$wine $computer"
    ;;
  *)
    echo "unknown mode $mode"
    exit 2
    ;;
esac

# shellcheck disable=SC2086 # $computer is "wine <exe>" under Wine
$computer computer --dir "$pc_dir" --ready "$(cat "$work/ready.txt")" \
  --addr 127.0.0.1:$PORT --reach $reach "${extra[@]}"
