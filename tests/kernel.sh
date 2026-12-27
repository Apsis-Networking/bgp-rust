#!/bin/sh
# Always isolate Linux route changes from the caller.
set -eu
exec unshare --user --map-root-user --net sh -eu <<'LAB'
ip link set lo up
ip link add lab0 type dummy
ip addr add 192.0.2.1/24 dev lab0
ip link set lab0 up
bgpd="${CARGO_TARGET_DIR:-target}/debug/bgpd"
"$bgpd" serve 127.0.0.1:1179 --peer 127.0.0.1=64513 --local-as 64512 \
  --router-id 192.0.2.1 --allow 198.51.100.128/25 --table 100 --duration-ms 4000 &
listener=$!
sleep 0.1
"$bgpd" announce 127.0.0.1:1179 --local-as 64513 --peer-as 64512 \
  --router-id 192.0.2.2 --prefix 198.51.100.128/25 --next-hop 192.0.2.2 --hold-ms 1200 &
peer=$!
sleep 0.4
ip -4 route show table 100 | grep -F '198.51.100.128/25 via 192.0.2.2 dev lab0 proto bgp'
wait "$peer"
test -z "$(ip -4 route show table 100)"
kill -TERM "$listener"
wait "$listener"
LAB
