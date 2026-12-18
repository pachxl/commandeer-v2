//! Read-only probe of everything the system crate touches. Changes nothing.
//!
//! `cargo run -p commandeer-system --example probe`

use std::sync::Arc;

use commandeer_core::{ConfigStore, Ctx, NullUi};
use commandeer_system::{audio, process, stats};

fn main() {
    let ctx = Ctx::new(ConfigStore::in_memory(Default::default()), Arc::new(NullUi));

    println!("== Output devices");
    match audio::list_devices() {
        Ok(devices) => {
            for d in devices {
                let state = audio::get_state(Some(&d.id))
                    .map(|(v, m)| format!("{:.0}%{}", v * 100.0, if m { " (muted)" } else { "" }))
                    .unwrap_or_else(|e| format!("error: {e}"));
                println!("  {}{}  {state}", if d.is_default { "* " } else { "  " }, d.name);
            }
        }
        Err(e) => println!("  error: {e}"),
    }

    println!("== Audio sessions (default device)");
    match audio::list_sessions() {
        Ok(sessions) => {
            for s in sessions {
                println!(
                    "  {:<24} {:>4.0}%{} {:<7} pid {:<6} {}",
                    s.name,
                    s.volume * 100.0,
                    if s.muted { " M" } else { "  " },
                    if s.active { "Playing" } else { "Ready" },
                    s.pid,
                    s.exe_path.as_deref().unwrap_or("-")
                );
            }
        }
        Err(e) => println!("  error: {e}"),
    }

    println!("== Top processes (grouped)");
    let procs = process::snapshot();
    let total = procs.len();
    let groups = process::group(procs);
    println!("  {total} processes in {} groups", groups.len());
    for g in groups.iter().take(10) {
        println!(
            "  {:<28} {:>9}  {} pid(s)  icon: {}",
            g.name,
            process::format_memory(g.memory_bytes),
            g.pids.len(),
            if g.exe_path.is_some() { "exe" } else { "none" }
        );
    }

    println!("== `kill explorer` search");
    for p in commandeer_system::providers() {
        for item in p.search(&ctx, "kill explorer") {
            println!("  {} | {} | {:?}", item.id, item.label, item.sublabel);
        }
    }

    println!("== Appearance");
    let (apps, system) = commandeer_system::appearance::current();
    println!(
        "  apps dark: {apps}, shell dark: {system}, is_dark_mode(): {}",
        commandeer_system::is_dark_mode()
    );

    println!("== Root items");
    for p in commandeer_system::providers() {
        for item in p.commands(&ctx) {
            let acc: Vec<_> = item.accessories.iter().filter_map(|a| a.text.clone()).collect();
            println!("  [{}] {} {:?}", item.id, item.label, acc);
        }
    }

    println!("== Stats (two samples, 2 s apart)");
    let mut sampler = stats::StatsSampler::new();
    for i in 0..2 {
        if i > 0 {
            std::thread::sleep(stats::INTERVAL);
        }
        let t = std::time::Instant::now();
        let s = sampler.sample();
        let rows: Vec<String> = stats::rows(&s)
            .iter()
            .map(|r| format!("{} {}", r.label, r.value))
            .collect();
        println!(
            "  sample {}: {}  ({} ms)",
            i + 1,
            rows.join(" | "),
            t.elapsed().as_millis()
        );
    }
}
