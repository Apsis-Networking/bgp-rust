"""Run an isolated two-speaker exchange on an ephemeral loopback port."""
import json
import os
from pathlib import Path
import subprocess as sp

exe = Path(os.getenv("CARGO_TARGET_DIR", "target")) / "debug/bgpd"
route = "198.51.100.128/25"


def exchange(peer_as):
    with sp.Popen([exe, "listen", "127.0.0.1:0", "--peer", "127.0.0.1",
                   "--local-as", "64512", "--peer-as", str(peer_as),
                   "--router-id", "192.0.2.1", "--allow", route],
                  stdout=sp.PIPE, text=True) as listener:
        try:
            addr = json.loads(listener.stdout.readline())["listening"]
            client = sp.run([exe, "announce", addr, "--local-as", "64513",
                             "--peer-as", "64512", "--router-id", "192.0.2.2",
                             "--prefix", route, "--next-hop", "192.0.2.2"],
                            timeout=8, text=True, capture_output=True)
            events = list(map(json.loads, listener.communicate(timeout=5)[0].splitlines()))
            if peer_as != 64513:
                assert listener.returncode and client.returncode and not events
                return
            assert listener.returncode == client.returncode == 0, client.stderr
            assert [e["event"] for e in events] == ["established", "announced", "withdrawn"]
            assert events[1]["prefix"] == events[2]["prefix"] == route
            assert events[1]["path"] == [64513]
            assert events[1]["next_hop"] == "192.0.2.2"
        finally:
            if listener.poll() is None:
                listener.kill()


exchange(64513)
exchange(64514)
print("eBGP announcement, withdrawal and wrong AS checks passed")


def reconnect():
    with sp.Popen([exe, "serve", "127.0.0.1:0", "--peer", "127.0.0.1=64513",
                   "--local-as", "64512", "--router-id", "192.0.2.1",
                   "--allow", route, "--duration-ms", "1200"],
                  stdout=sp.PIPE, text=True) as server:
        try:
            address = json.loads(server.stdout.readline())["listening"]
            for _ in range(2):
                sp.run([exe, "announce", address, "--local-as", "64513",
                        "--peer-as", "64512", "--router-id", "192.0.2.2",
                        "--prefix", route, "--next-hop", "192.0.2.2"],
                       timeout=5, capture_output=True, check=True)
            events = list(map(json.loads, server.communicate(timeout=4)[0].splitlines()))
            assert server.returncode == 0
            assert [e["event"] for e in events if e["event"] != "established"] == [
                "selected", "withdrawn", "selected", "withdrawn"]
        finally:
            if server.poll() is None:
                server.kill()


reconnect()
print("Persistent speaker accepted a reconnect")
