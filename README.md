# bgp-rust

Run a short IPv4 eBGP exchange between two lab peers. The listener accepts
one configured peer and prefix, reports the announcement and withdrawal
as JSON, then closes the session. It makes no changes to kernel routes.

## Run the loopback checks

Use Rust 1.92 and Python 3. The tests use an ephemeral TCP port and need
no root privileges.

```sh
cargo test --locked
cargo build --locked
python3 tests/loopback.py
```

## Announce and withdraw a prefix

Run the commands together after building. The listener waits up to five
seconds for the peer to connect.

```sh
target/debug/bgpd listen 127.0.0.1:1179 --peer 127.0.0.1 \
  --local-as 64512 --peer-as 64513 --router-id 192.0.2.1 \
  --allow 198.51.100.128/25 &
listener=$!
sleep 0.2
target/debug/bgpd announce 127.0.0.1:1179 \
  --local-as 64513 --peer-as 64512 --router-id 192.0.2.2 \
  --prefix 198.51.100.128/25 --next-hop 192.0.2.2 --hold-ms 100
wait "$listener"
```

The listener prints its bound address, then emits `established`, `announced`
and `withdrawn` events. The announcing peer waits for a Cease notification.
The `--hold-ms` option controls the delay before withdrawal (0–3600000 ms, up to 5000 ms with the one-shot listener).

## Scope

The [initial experiment](docs/specs/) implements a subset of
[RFC 4271](https://www.rfc-editor.org/rfc/rfc4271). Use two instances of
`bgpd` on an isolated network with two-octet AS numbers, zero BGP Hold
Time and no optional OPEN parameters. Import checks include the exact
prefix, first AS and absence of the local AS from the path. Full Internet
peering, capability negotiation, general route propagation and forwarding are outside
this version's scope.

## Persistent listener

```sh
target/debug/bgpd serve 127.0.0.1:1179 --peer 127.0.0.1=64513 \
  --local-as 64512 --router-id 192.0.2.1 --allow 198.51.100.128/25
```

Repeat the announcement above. The listener remains available after
withdrawal or disconnection. Repeat `--peer IP=ASN` for additional peers.
The selected route has the shortest AS path, then the lowest peer address.
The lab protocol closes each session on withdrawal. It negotiates a zero
hold timer, so silent peer loss depends on TCP detection. Use
`--duration-ms` for a bounded run, or stop with SIGINT or SIGTERM.

By default the listener reports decisions only. Inside a dedicated network
namespace with iproute2 and network administration privileges, use
`--table 100` to install the selected next hop. Reserve an empty table
(1–252) exclusively for this speaker and use reachable next hops. The
first install uses add, subsequent selections use change, and the final
withdrawal deletes the installed route. The operator controls policy
routing rules. Forced termination can leave routes behind.

Run `sh tests/kernel.sh` on Linux with unprivileged user namespaces and
the dummy network driver to check route installation and withdrawal.
