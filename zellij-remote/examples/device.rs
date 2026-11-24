//! A device on the command line, for testing the link end to end (what the mobile app does
//! through its native library):
//!
//!   device pair <server> <code> <pairing.json>   pairs, and saves the pairing
//!   device connect <pairing.json>                connects; JSON lines on stdin go to the bridge,
//!                                                events come out as JSON lines on stdout;
//!                                                `forward 3000:localhost:3000 ...` sets the
//!                                                forwarded ports (`forward` alone: none)

use std::io::BufRead;

use zellij_remote::device::{self, Command, DevicePairing};
use zellij_remote::forward::Forward;

fn forwards(specs: &str) -> Option<Vec<Forward>> {
    specs
        .split_whitespace()
        .map(|spec| match spec.split(':').collect::<Vec<_>>()[..] {
            [local, host, port] => Some(Forward {
                local_port: local.parse().ok()?,
                host: host.into(),
                port: port.parse().ok()?,
            }),
            _ => None,
        })
        .collect()
}

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("pair") if args.len() == 4 => {
            let pairing = device::pair(&args[1], &args[2], "test device", "android", None)?;
            std::fs::write(&args[3], serde_json::to_string_pretty(&pairing)?)?;
            println!("paired with {} as {}", pairing.host_name, pairing.device_id);
            Ok(())
        },
        Some("connect") if args.len() == 2 => {
            let pairing: DevicePairing = serde_json::from_str(&std::fs::read_to_string(&args[1])?)?;
            let runtime = tokio::runtime::Runtime::new()?;
            runtime.block_on(async {
                let mut client = device::start(pairing)?;
                let commands = client.commands.clone();
                std::thread::spawn(move || {
                    for line in std::io::stdin().lock().lines().map_while(Result::ok) {
                        let command = match line.trim() {
                            "" => continue,
                            "retry" => Command::RetryDirect,
                            line if line.starts_with("forward") => {
                                match forwards(&line["forward".len()..]) {
                                    Some(forwards) => Command::Forwards(forwards),
                                    None => {
                                        eprintln!("forward <local port>:<host>:<port> ...");
                                        continue;
                                    },
                                }
                            },
                            line => match serde_json::from_str(line) {
                                Ok(message) => Command::Send(message),
                                Err(e) => {
                                    eprintln!("not JSON: {}", e);
                                    continue;
                                },
                            },
                        };
                        if commands.send(command).is_err() {
                            break;
                        }
                    }
                    let _ = commands.send(Command::Stop);
                });
                while let Some(event) = client.events.recv().await {
                    println!("{}", event);
                }
                anyhow::Ok(())
            })
        },
        _ => {
            eprintln!(
                "usage: device pair <server> <code> <pairing.json> | device connect <pairing.json>"
            );
            std::process::exit(2);
        },
    }
}
