//! Loopback TCP forwarder for benchmark containers.
//!
//! xgen sends plain HTTP only to a literal loopback address, so a task container
//! reaches the host model bridge through `127.0.0.1:<listen>` and this process
//! relays each connection to `<target>`. A target host of `gateway` resolves to
//! the container's default IPv4 gateway (the Docker host) from /proc/net/route.
use std::io::copy;
use std::net::{Ipv4Addr, Shutdown, TcpListener, TcpStream};
use std::thread;

fn gateway() -> Option<Ipv4Addr> {
    let table = std::fs::read_to_string("/proc/net/route").ok()?;
    table.lines().skip(1).find_map(|line| {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() > 2 && fields[1] == "00000000" {
            let raw = u32::from_str_radix(fields[2], 16).ok()?;
            Some(Ipv4Addr::from(raw.to_le_bytes()))
        } else {
            None
        }
    })
}

fn pipe(mut from: TcpStream, mut to: TcpStream) {
    let _ = copy(&mut from, &mut to);
    let _ = to.shutdown(Shutdown::Write);
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() != 3 {
        eprintln!("usage: xgen-bench-forward <listen-port> <host:port|gateway:port>");
        std::process::exit(2);
    }
    let (host, port) = args[2].rsplit_once(':').expect("target must be host:port");
    let host = if host == "gateway" {
        gateway().expect("no default gateway").to_string()
    } else {
        host.to_owned()
    };
    let target = format!("{host}:{port}");
    let listener = TcpListener::bind(("127.0.0.1", args[1].parse::<u16>().expect("port")))
        .expect("bind loopback");
    eprintln!("forward 127.0.0.1:{} -> {target}", args[1]);
    for client in listener.incoming().flatten() {
        let target = target.clone();
        thread::spawn(move || {
            if let Ok(upstream) = TcpStream::connect(&target) {
                if let (Ok(c2), Ok(u2)) = (client.try_clone(), upstream.try_clone()) {
                    thread::spawn(move || pipe(c2, u2));
                    pipe(upstream, client);
                }
            }
        });
    }
}
