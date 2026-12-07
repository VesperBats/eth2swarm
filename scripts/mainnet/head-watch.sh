#!/usr/bin/env bash
# Restarts the head publisher when it published nothing for 3 minutes (a hung RPC).
while true; do
  sleep 60
  last=$(journalctl --user -u e2s-mainnet-head --no-pager --since "-3min" | grep -c "published slot")
  if [ "$last" = 0 ]; then echo "$(date -u +%FT%TZ) no head published in 3 min: restarting"; systemctl --user restart e2s-mainnet-head; sleep 120; fi
done
