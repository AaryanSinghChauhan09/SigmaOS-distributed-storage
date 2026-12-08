#![forbid(unsafe_code)]
// SPDX-License-Identifier: GPL-3.0-or-later
//! sigmaos-netfs — network filesystem inventory CLI.
//!
//! Usage:
//!   sigmaos-netfs list           # live /proc/mounts network mounts
//!   sigmaos-netfs audit          # list + health findings (+ ping check)
//!   sigmaos-netfs findmnt        # via findmnt backend
//!   sigmaos-netfs parse <file>   # parse a mounts-format file

use distributed_storage as lib;
use std::process::ExitCode;

fn print_mounts(ms: &[lib::NetMount]) {
    for m in ms {
        let hard = match m.hard {
            Some(true) => "hard",
            Some(false) => "SOFT",
            None => "-",
        };
        println!(
            "{:<10} {:<30} {:<25} {} {}",
            m.fstype.label(),
            m.mount_point,
            m.device,
            hard,
            if m.stale { "[STALE]" } else { "" }
        );
    }
    println!("# {} network mount(s)", ms.len());
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    let cmd = args.get(1).map(String::as_str).unwrap_or("list");
    match cmd {
        "list" | "audit" | "check" => {
            let mut ms = lib::live_mounts();
            if cmd != "list" {
                lib::mark_stale(&mut ms);
            }
            print_mounts(&ms);
            if cmd != "list" {
                let findings = lib::audit(&ms);
                if findings.is_empty() {
                    println!("# audit: no findings");
                } else {
                    for f in &findings {
                        println!("FINDING {f}");
                    }
                    return ExitCode::FAILURE;
                }
            }
            ExitCode::SUCCESS
        }
        "findmnt" => {
            let ms = lib::findmnt_mounts();
            print_mounts(&ms);
            ExitCode::SUCCESS
        }
        "parse" => {
            if args.len() < 3 {
                return ExitCode::from(2);
            }
            match std::fs::read_to_string(&args[2]) {
                Ok(t) => {
                    let ms = lib::parse_mounts(&t);
                    print_mounts(&ms);
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("{}: {e}", args[2]);
                    ExitCode::FAILURE
                }
            }
        }
        _ => {
            eprintln!("usage: sigmaos-netfs <list|audit|check|findmnt|parse FILE>");
            ExitCode::from(2)
        }
    }
}
