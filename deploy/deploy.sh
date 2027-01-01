#!/bin/sh
# Deploys one release on the VM. The workflow uploads modcord-VERSION and run.sh.new to ~/Modcord, then runs:
#   sh Modcord/deploy.sh VERSION
# Everything that can fail is done while the old bot runs. Between the stop and the start there are only renames.
# HUP and PIPE are ignored, so a dropped SSH session cannot stop the deploy half way.
trap '' HUP PIPE
set -eu

STOPPED=0
STARTED=0
msg() { printf '%s\n' "$*" >&2 || true; }

version=${1:-}
case "$version" in
  '' | *[!0-9A-Za-z._-]*)
    msg "Usage: sh Modcord/deploy.sh VERSION"
    exit 1
    ;;
esac

cd "$HOME/Modcord"
dir=$(pwd -P)

# If the script dies after the bot was stopped and before it was started, start it again
# shellcheck disable=SC2329 # run by the EXIT trap
on_exit() {
  if [ "$STOPPED" -eq 1 ] && [ "$STARTED" -eq 0 ]; then
    msg "The deploy ended while Modcord was stopped; starting it again"
    start_bot || msg "Could not start Modcord; run: sudo rc-service modcord start"
  fi
}
trap on_exit EXIT
trap 'exit 1' INT TERM

# One deploy at a time: a second run could overwrite the saved previous version.
exec 9> deploy.lock
flock -n 9 || {
  msg "Another deploy is running; nothing was changed"
  exit 1
}

if [ ! -f "modcord-$version" ] || [ ! -f run.sh.new ]; then
  msg "modcord-$version or run.sh.new was not uploaded"
  exit 1
fi
chmod 755 "modcord-$version" run.sh.new

# Keep the running version for a rollback. Copies, so the running bot is not disturbed.
if [ -f modcord ]; then cp modcord modcord.previous; else rm -f modcord.previous; fi
if [ -f run.sh ]; then cp run.sh run.sh.previous; else rm -f run.sh.previous; fi

# PIDs of the bot running from this directory. The launcher is not listed: it stays up after the bot exits.
bot_pids() {
  for pid in $(pgrep -f '^\./modcord$' 2>/dev/null || true); do
    if [ "$(readlink "/proc/$pid/cwd" 2>/dev/null || true)" = "$dir" ]; then
      echo "$pid"
    fi
  done
}

# Stops the bot and waits for it to exit. Returns 1 if it still runs, so nothing is replaced.
stop_bot() {
  # from here the EXIT trap must start the service again
  STOPPED=1
  STARTED=0
  # rc-service can give up early, so the bot is signalled directly if it is still there
  sudo -n rc-service modcord stop >/dev/null 2>&1 || true
  # the launcher too, in case OpenRC lost track of it and it would start the bot again
  for pid in $(bot_pids) $(pgrep -f "^/bin/sh $dir/run\.sh\$" || true); do kill -TERM "$pid" 2>/dev/null || true; done
  waited=0
  while [ -n "$(bot_pids)" ]; do
    if [ "$waited" -ge 90 ]; then
      msg "Modcord did not exit within 90s; sending KILL"
      for pid in $(bot_pids); do kill -KILL "$pid" 2>/dev/null || true; done
      sleep 2
      break
    fi
    sleep 1
    waited=$((waited + 1))
  done
  if [ -n "$(bot_pids)" ]; then
    msg "Modcord is still running and could not be stopped"
    return 1
  fi
  # Clears the state OpenRC keeps after a crash or /shutdown, so that start does something
  sudo -n rc-service modcord zap >/dev/null 2>&1 || true
}

# Starts the service with the SSH streams, the lock and the ignored signals left behind
start_bot() {
  rm -f logs/ready
  STARTED=1
  (
    trap - HUP PIPE
    exec sudo -n rc-service modcord start </dev/null >/dev/null 2>&1 9>&-
  )
}

# True when the bot has written logs/ready and is still running 5 s later
healthy() {
  waited=0
  while [ ! -f logs/ready ]; do
    if [ "$waited" -ge 90 ]; then
      msg "Modcord did not report ready within 90s"
      return 1
    fi
    sleep 1
    waited=$((waited + 1))
  done
  sleep 5
  [ -n "$(bot_pids)" ] || { msg "Modcord stopped shortly after it reported ready"; return 1; }
}

if ! stop_bot; then
  STOPPED=0 # the old bot may still run, so the EXIT trap must not start another
  msg "Deploy of $version stopped: the old Modcord did not exit; nothing was replaced"
  exit 1
fi

mv -f "modcord-$version" modcord
mv -f run.sh.new run.sh

if start_bot && healthy; then
  msg "Modcord $version is running and ready"
  exit 0
fi

msg "Deploy of Modcord $version failed; rolling back to the previous version"
if ! stop_bot; then
  STOPPED=0
  msg "ROLLBACK FAILED: the new Modcord could not be stopped"
  exit 1
fi
if [ ! -f modcord.previous ] || [ ! -f run.sh.previous ]; then
  STOPPED=0 # on purpose: the EXIT trap must not start the broken version again
  msg "ROLLBACK FAILED: there is no previous version; Modcord is left stopped"
  exit 1
fi
mv -f modcord.previous modcord
mv -f run.sh.previous run.sh
if start_bot && healthy; then
  msg "Rolled back: the previous version is running again"
else
  msg "ROLLBACK FAILED: the previous version did not start; see /var/log/modcord.err"
fi
exit 1
