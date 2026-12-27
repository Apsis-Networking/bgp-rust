//! One import policy, with deterministic selection across configured peers.
use super::{
    Result, Session, establish, validate,
    wire::{self, Route},
};
use clap::Args;
use ipnet::Ipv4Net;
use serde_json::json;
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    net::{Ipv4Addr, SocketAddrV4, TcpListener, TcpStream},
    num::NonZeroU16,
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

#[derive(Args)]
pub(super) struct Options {
    address: SocketAddrV4,
    #[arg(long)]
    local_as: NonZeroU16,
    #[arg(long)]
    router_id: Ipv4Addr,
    /// Repeat for each peer, in IP=ASN form.
    #[arg(long, required=true, value_parser=parse_peer)]
    peer: Vec<(Ipv4Addr, NonZeroU16)>,
    #[arg(long)]
    allow: Ipv4Net,
    /// Dedicated Linux table. Omit to observe routes without changing the kernel.
    #[arg(long,value_parser=clap::value_parser!(u32).range(1..=252))]
    table: Option<u32>,
    /// Stop after this many milliseconds. Otherwise wait for SIGINT or SIGTERM.
    #[arg(long,value_parser=clap::value_parser!(u64).range(1..))]
    duration_ms: Option<u64>,
}

fn parse_peer(
    s: &str,
) -> std::result::Result<(Ipv4Addr, NonZeroU16), Box<dyn std::error::Error + Send + Sync>> {
    let (ip, asn) = s.split_once('=').ok_or("expected IP=ASN")?;
    Ok((ip.parse()?, asn.parse()?))
}

type Routes = BTreeMap<Ipv4Addr, Route>;

fn best(routes: &Routes) -> Option<(Ipv4Addr, Route)> {
    routes
        .iter()
        .min_by_key(|(peer, r)| (r.path.len(), **peer))
        .map(|(peer, r)| (*peer, r.clone()))
}

fn route_args(table: u32, prefix: Ipv4Net, verb: &str, hop: Ipv4Addr) -> Vec<String> {
    vec![
        "-4".into(),
        "route".into(),
        verb.into(),
        prefix.to_string(),
        "via".into(),
        hop.to_string(),
        "proto".into(),
        "bgp".into(),
        "table".into(),
        table.to_string(),
    ]
}

struct Rib {
    prefix: Ipv4Net,
    table: Option<u32>,
    routes: Routes,
    installed: Option<(Ipv4Addr, Route)>,
}

impl Rib {
    fn reconcile(&mut self) -> Result<()> {
        let next = best(&self.routes);
        if next == self.installed {
            return Ok(());
        }
        if let Some(table) = self.table {
            let (verb, hop) = match (&self.installed, &next) {
                (None, Some((_, r))) => ("add", r.hop),
                (Some(_), Some((_, r))) => ("change", r.hop),
                (Some((_, r)), None) => ("del", r.hop),
                (None, None) => return Ok(()),
            };
            let status = Command::new("ip")
                .args(route_args(table, self.prefix, verb, hop))
                .status()?;
            if !status.success() {
                return Err(format!("ip route {verb} failed: {status}").into());
            }
        }
        self.installed = next;
        match &self.installed {
            Some((peer, r)) => println!(
                "{}",
                json!({"event":"selected","prefix":self.prefix.to_string(),"peer":peer,"path":r.path,"next_hop":r.hop})
            ),
            None => println!(
                "{}",
                json!({"event":"withdrawn","prefix":self.prefix.to_string()})
            ),
        }
        Ok(())
    }
}

enum Event {
    Update(Ipv4Addr, Route),
    Closed(Ipv4Addr, Option<TcpStream>),
}

fn session(
    mut stream: TcpStream,
    config: Session,
    peer: Ipv4Addr,
    prefix: Ipv4Net,
    tx: &mpsc::SyncSender<Event>,
) -> Result<TcpStream> {
    establish(&mut stream, &config)?;
    // OPEN negotiates a zero hold timer. Idle established sessions may persist.
    stream.set_read_timeout(None)?;
    let mut learned = false;
    loop {
        let body = wire::read(&mut stream, wire::UPDATE)?;
        if learned && body == wire::withdraw(prefix) {
            return Ok(stream);
        }
        let route = wire::import(&body, prefix, config.peer_as.get(), config.local_as.get())?;
        tx.send(Event::Update(peer, route))?;
        learned = true;
    }
}

pub(super) fn serve(options: Options) -> Result<()> {
    let peers: BTreeMap<_, _> = options.peer.iter().copied().collect();
    if peers.len() != options.peer.len() {
        return Err("duplicate peer".into());
    }
    let config = |asn| Session {
        local_as: options.local_as,
        peer_as: asn,
        router_id: options.router_id,
    };
    for (&ip, &asn) in &peers {
        if !wire::unicast(ip) {
            return Err("invalid peer IP".into());
        }
        validate(&config(asn), options.allow)?;
    }
    let stopped = Arc::new(AtomicBool::new(false));
    for signal in [signal_hook::consts::SIGINT, signal_hook::consts::SIGTERM] {
        signal_hook::flag::register(signal, Arc::clone(&stopped))?;
    }
    let listener = TcpListener::bind(options.address)?;
    listener.set_nonblocking(true)?;
    let prefix = options.allow;
    let mut rib = Rib {
        prefix,
        table: options.table,
        routes: Routes::new(),
        installed: None,
    };
    let (tx, rx) = mpsc::sync_channel(128);
    let mut active = BTreeSet::new();
    let start = Instant::now();
    println!("{}", json!({"listening":listener.local_addr()?}));
    let result = (|| -> Result<()> {
        while !stopped.load(Ordering::Relaxed)
            && options
                .duration_ms
                .is_none_or(|ms| start.elapsed() < Duration::from_millis(ms))
        {
            match listener.accept() {
                Ok((stream, std::net::SocketAddr::V4(addr))) => {
                    let peer = *addr.ip();
                    if let Some(&asn) = peers.get(&peer)
                        && active.insert(peer)
                    {
                        let tx = tx.clone();
                        let params = config(asn);
                        thread::Builder::new().spawn(move || {
                            let end = match session(stream, params, peer, prefix, &tx) {
                                Ok(s) => Some(s),
                                Err(e) => {
                                    eprintln!("peer {peer}: {e}");
                                    None
                                }
                            };
                            let _ = tx.send(Event::Closed(peer, end));
                        })?;
                    }
                }
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                Err(e) => return Err(e.into()),
            }
            match rx.recv_timeout(Duration::from_millis(20)) {
                Ok(Event::Update(peer, route)) => {
                    rib.routes.insert(peer, route);
                    rib.reconcile()?;
                }
                Ok(Event::Closed(peer, socket)) => {
                    active.remove(&peer);
                    rib.routes.remove(&peer);
                    rib.reconcile()?;
                    if let Some(mut s) = socket {
                        let _ = wire::write(&mut s, wire::NOTIFICATION, &[6, 0]);
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    })();
    rib.routes.clear();
    rib.reconcile()?;
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn failover_and_tie_break() -> Result<()> {
        let a = "192.0.2.1".parse()?;
        let b = "192.0.2.2".parse()?;
        let mut routes = Routes::from([
            (
                a,
                Route {
                    path: vec![1, 3],
                    hop: a,
                },
            ),
            (
                b,
                Route {
                    path: vec![2],
                    hop: b,
                },
            ),
        ]);
        assert_eq!(best(&routes).map(|p| p.0), Some(b));
        routes.insert(
            a,
            Route {
                path: vec![1],
                hop: a,
            },
        );
        assert_eq!(best(&routes).map(|p| p.0), Some(a));
        routes.remove(&a);
        assert_eq!(best(&routes).map(|p| p.0), Some(b));
        assert_eq!(
            route_args(100, "198.51.100.0/24".parse()?, "del", b),
            [
                "-4",
                "route",
                "del",
                "198.51.100.0/24",
                "via",
                "192.0.2.2",
                "proto",
                "bgp",
                "table",
                "100"
            ]
        );
        Ok(())
    }
}
