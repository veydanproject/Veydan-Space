// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! messenger-stand: `all`, `run <probe>…`, `list`; `--report <path>`
//! (target/stand-report.json by default), `--keep-data`. Exits 1 when a
//! probe failed, 2 on a wrong command line.

use messenger_stand::{probes, run_probes, select};
use std::path::PathBuf;

fn usage() -> ! {
    eprintln!("usage: messenger-stand <all | run <probe>… | list> [--report <path>] [--keep-data]");
    std::process::exit(2)
}

#[tokio::main(flavor = "multi_thread")]
async fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let mut report_path = PathBuf::from("target/stand-report.json");
    if let Some(i) = args.iter().position(|a| a == "--report") {
        let Some(path) = args.get(i + 1).cloned() else {
            usage()
        };
        report_path = PathBuf::from(path);
        args.drain(i..=i + 1);
    }
    let keep_data = match args.iter().position(|a| a == "--keep-data") {
        Some(i) => {
            args.remove(i);
            true
        }
        None => false,
    };
    if args.is_empty() {
        usage();
    }
    let chosen = match args.remove(0).as_str() {
        "list" => {
            for p in probes::all() {
                println!("{:<28} {:<10} {}", p.name(), p.audit_ref(), p.about());
            }
            return;
        }
        "all" if args.is_empty() => probes::all(),
        "run" if !args.is_empty() => select(&args).unwrap_or_else(|e| {
            eprintln!("{e} (messenger-stand list)");
            std::process::exit(2)
        }),
        _ => usage(),
    };
    let mut report = run_probes(&chosen, keep_data).await;
    print!("{}", report.table());
    for p in report
        .probes
        .iter()
        .filter_map(|p| p.data_dir.as_ref().map(|d| (&p.name, d)))
    {
        println!("data of {}: {}", p.0, p.1);
    }
    match report.write(&report_path) {
        Ok(()) => println!("report: {}", report_path.display()),
        Err(e) => eprintln!(
            "the report was not written to {}: {e}",
            report_path.display()
        ),
    }
    std::process::exit(if report.has_failures() { 1 } else { 0 });
}
