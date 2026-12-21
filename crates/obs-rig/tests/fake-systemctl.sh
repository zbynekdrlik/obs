#!/bin/bash
set -euo pipefail
# A recording fake of `systemctl --user <verb> <unit>` for obs-rig's tests (an external tool).
# Run through a link <dir>/systemctl (common::fake_systemctl, obs#173). <dir> holds: active (the
# unit's word), calls (one line per call), fail-<verb> (that verb fails), hang-<verb> (that verb
# hangs 30 s), late-<verb> (it changes the unit, then hangs 30 s), slow (start/stop sleep 1 s).
[ "$(basename "$0")" = systemctl ] || { echo "fake: run me through a <dir>/systemctl link" >&2; exit 64; }
dir="$(dirname "$0")"
[ "$1" = "--user" ] || { echo "want --user" >&2; exit 64; }
verb="$2"
unit="$3"
echo "$verb $unit" >> "$dir/calls"
if [ -f "$dir/fail-$verb" ]; then echo "fake: $verb refused" >&2; exit 1; fi
if [ -f "$dir/hang-$verb" ]; then sleep 30; fi
if [ -f "$dir/late-$verb" ]; then echo "$( [ "$verb" = start ] && echo active || echo inactive)" > "$dir/active"; sleep 30; fi
case "$verb" in
  is-active)
    word="$(cat "$dir/active" 2>/dev/null || echo inactive)"
    echo "$word"
    [ "$word" = active ] ;;
  start) if [ -f "$dir/slow" ]; then sleep 1; fi; echo active > "$dir/active" ;;
  stop) if [ -f "$dir/slow" ]; then sleep 1; fi; echo inactive > "$dir/active" ;;
  *) echo "fake: unknown verb $verb" >&2; exit 64 ;;
esac
