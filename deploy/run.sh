#!/bin/sh
# Started by the modcord OpenRC service. Runs ./modcord from this directory (the bot reads .env and
# config/ from here). If the bot exits with an error it is started again after a delay. If it exits
# with status 0 (for example after /shutdown), this script exits too. TERM or INT sent to this script
# is passed to the bot, and the script then exits.
cd "$(dirname "$0")" || exit 1

child=
sleeper=
stop=0

# shellcheck disable=SC2329 # run by the TERM and INT traps below
on_signal() {
  stop=1
  if [ -n "$child" ]; then
    kill -"$1" "$child" 2>/dev/null || true
  fi
  if [ -n "$sleeper" ]; then
    kill "$sleeper" 2>/dev/null || true
  fi
}
trap 'on_signal TERM' TERM
trap 'on_signal INT' INT

# Seconds to wait before a restart. Doubles after each restart, up to 600, and goes back to 10
# after a run that lasted longer than 10 minutes.
delay=10
while [ "$stop" -eq 0 ]; do
  started=$(date +%s)
  ./modcord &
  child=$!
  if [ "$stop" -eq 1 ]; then
    kill -TERM "$child" 2>/dev/null || true
  fi
  status=0
  wait "$child" || status=$?
  # wait returns early when a signal arrives, so keep waiting until the bot has really gone
  while kill -0 "$child" 2>/dev/null; do
    wait "$child" || status=$?
  done
  child=
  if [ "$stop" -eq 1 ]; then
    break
  fi
  if [ "$status" -eq 0 ]; then
    echo "modcord exited with status 0; not restarting it" >&2
    exit 0
  fi

  ran=$(($(date +%s) - started))
  if [ "$ran" -gt 600 ]; then
    delay=10
  fi
  echo "modcord exited with status $status after ${ran}s; restarting in ${delay}s" >&2
  sleep "$delay" &
  sleeper=$!
  if [ "$stop" -eq 1 ]; then
    kill "$sleeper" 2>/dev/null || true
  fi
  wait "$sleeper" 2>/dev/null || true
  sleeper=
  if [ "$stop" -eq 1 ]; then
    break
  fi
  delay=$((delay * 2))
  if [ "$delay" -gt 600 ]; then
    delay=600
  fi
done
exit 0
