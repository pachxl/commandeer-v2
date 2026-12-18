//! Smoke test: enable/disable the Alt-drag hooks twice and make sure every
//! call returns Ok and the process exits cleanly. Synthesizes no input.

use std::time::Duration;

fn main() {
    for round in 1..=2 {
        commandeer_windowdrag::set_enabled(true).expect("enable");
        // Idempotent: a second enable is a no-op.
        commandeer_windowdrag::set_enabled(true).expect("enable again");
        println!("round {round}: enabled");
        std::thread::sleep(Duration::from_millis(1500));
        commandeer_windowdrag::set_enabled(false).expect("disable");
        // Idempotent: a second disable is a no-op.
        commandeer_windowdrag::set_enabled(false).expect("disable again");
        println!("round {round}: disabled");
    }
    println!("ok");
}
