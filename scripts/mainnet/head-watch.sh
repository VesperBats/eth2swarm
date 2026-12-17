#!/usr/bin/env bash
# Restarts the head publisher when it has run for 3 minutes without publishing a slot (a
# hung RPC). A publisher that started less than 3 minutes ago is left alone.
while true; do
  sleep 60
  # Only a running publisher: one stopped on purpose, or in its restart back-off, is left alone.
  systemctl --user is-active --quiet e2s-mainnet-head || continue
  start=$(systemctl --user show e2s-mainnet-head -p ActiveEnterTimestampMonotonic --value)
  now=$(python3 -c 'import time; print(int(time.monotonic() * 1e6))')  # the same clock
  [ -n "$start" ] && [ "$start" -gt 0 ] && [ $((now - start)) -ge 180000000 ] || continue
  # -a and the escape filter: a line the formatter colours still counts.
  if ! journalctl --user -u e2s-mainnet-head --no-pager -a --since "-3min" | sed 's/\x1b\[[0-9;]*m//g' | grep -q "head: published"; then
    echo "$(date -u +%FT%TZ) no head published in 3 min: restarting"
    # A hung head never reaches the check of its stop flag: killed, as before SIGTERM became
    # a clean stop (records are written ahead, so a kill costs nothing).
    systemctl --user kill -s KILL e2s-mainnet-head || true
    systemctl --user restart e2s-mainnet-head
  fi
done
