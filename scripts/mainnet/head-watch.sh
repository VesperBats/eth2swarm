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
  if ! journalctl --user -u e2s-mainnet-head --no-pager --since "-3min" | grep -q "published slot"; then
    echo "$(date -u +%FT%TZ) no head published in 3 min: restarting"
    systemctl --user restart e2s-mainnet-head
  fi
done
