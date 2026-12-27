//! Single-session and persistent eBGP prefix exchange for isolated test networks.
mod speaker;
mod wire;

use clap::{Args, Parser, Subcommand};
use ipnet::Ipv4Net;
use serde_json::json;
use std::{
    error::Error,
    io,
    net::{Ipv4Addr, SocketAddrV4, TcpListener, TcpStream},
    thread,
    time::{Duration, Instant},
};
use wire::{KEEPALIVE, NOTIFICATION, OPEN, UPDATE};

type Result<T> = std::result::Result<T, Box<dyn Error>>;
const TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    #[command(subcommand)]
    role: Role,
}
#[derive(Args)]
struct Session {
    #[arg(long)]
    local_as: std::num::NonZeroU16,
    #[arg(long)]
    peer_as: std::num::NonZeroU16,
    #[arg(long)]
    router_id: Ipv4Addr,
}
#[derive(Subcommand)]
enum Role {
    /// Listen across reconnects and select the best route for one prefix.
    Serve(speaker::Options),
    /// Import exactly one explicitly allowed prefix and wait for its withdrawal.
    Listen {
        address: SocketAddrV4,
        #[command(flatten)]
        session: Session,
        #[arg(long)]
        peer: Ipv4Addr,
        #[arg(long)]
        allow: Ipv4Net,
    },
    /// Originate one prefix to the peer and withdraw it after the specified interval.
    Announce {
        address: SocketAddrV4,
        #[command(flatten)]
        session: Session,
        #[arg(long)]
        prefix: Ipv4Net,
        #[arg(long)]
        next_hop: Ipv4Addr,
        #[arg(long,default_value_t=100,value_parser=clap::value_parser!(u64).range(0..=3600000))]
        hold_ms: u64,
    },
}

fn validate(session: &Session, prefix: Ipv4Net) -> Result<()> {
    if session.local_as == session.peer_as || !wire::unicast(session.router_id) {
        return Err("use distinct AS numbers and a unicast router ID".into());
    }
    if prefix.trunc() != prefix {
        return Err("prefix contains host bits".into());
    }
    Ok(())
}

fn establish(socket: &mut TcpStream, params: &Session) -> Result<()> {
    socket.set_read_timeout(Some(TIMEOUT))?;
    socket.set_write_timeout(Some(TIMEOUT))?;
    socket.set_nodelay(true)?;
    let id = params.router_id;
    wire::write(socket, OPEN, &wire::open(params.local_as.get(), id))?;
    let hello = wire::read(socket, OPEN)?;
    if let Err(e) = wire::check_open(&hello, params.peer_as.get(), id) {
        let _ = wire::write(socket, NOTIFICATION, &[2, 0]);
        return Err(e.into());
    }
    wire::write(socket, KEEPALIVE, &[])?;
    wire::read(socket, KEEPALIVE)?;
    println!(
        "{}",
        json!({"event":"established","peer_as":params.peer_as.get()})
    );
    Ok(())
}

fn accept(address: SocketAddrV4, peer: Ipv4Addr) -> Result<TcpStream> {
    let listener = TcpListener::bind(address)?;
    listener.set_nonblocking(true)?;
    println!("{}", json!({"listening":listener.local_addr()?}));
    let start = Instant::now();
    while start.elapsed() < TIMEOUT {
        match listener.accept() {
            Ok((socket, addr)) if addr.ip() == peer => {
                socket.set_nonblocking(false)?;
                return Ok(socket);
            }
            Ok(_) => continue,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(10))
            }
            Err(e) => return Err(e.into()),
        }
    }
    Err("peer did not connect within five seconds".into())
}

fn main() -> Result<()> {
    match Cli::parse().role {
        Role::Serve(options) => speaker::serve(options)?,
        Role::Listen {
            address,
            session,
            peer,
            allow,
        } => {
            validate(&session, allow)?;
            let mut socket = accept(address, peer)?;
            establish(&mut socket, &session)?;
            let body = wire::read(&mut socket, UPDATE)?;
            let route = wire::import(&body, allow, session.peer_as.get(), session.local_as.get())?;
            println!(
                "{}",
                json!({"event":"announced","prefix":allow.to_string(),"path":route.path,"next_hop":route.hop})
            );
            if wire::read(&mut socket, UPDATE)? != wire::withdraw(allow) {
                return Err("expected withdrawal of the learned prefix".into());
            }
            println!(
                "{}",
                json!({"event":"withdrawn","prefix":allow.to_string()})
            );
            wire::write(&mut socket, NOTIFICATION, &[6, 0])?;
        }
        Role::Announce {
            address,
            session,
            prefix,
            next_hop,
            hold_ms,
        } => {
            validate(&session, prefix)?;
            if !wire::unicast(next_hop) {
                return Err("invalid next hop".into());
            }
            let mut socket = TcpStream::connect_timeout(&address.into(), TIMEOUT)?;
            establish(&mut socket, &session)?;
            wire::write(
                &mut socket,
                UPDATE,
                &wire::announce(prefix, session.local_as.get(), next_hop),
            )?;
            thread::sleep(Duration::from_millis(hold_ms));
            wire::write(&mut socket, UPDATE, &wire::withdraw(prefix))?;
            if wire::read(&mut socket, NOTIFICATION)? != [6, 0] {
                return Err("expected Cease".into());
            }
            println!("{}", json!({"event":"closed","reason":"cease"}));
        }
    }
    Ok(())
}
