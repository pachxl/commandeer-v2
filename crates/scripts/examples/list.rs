//! Print the palette items produced for a scripts folder, without running any script.
//!
//! `cargo run -p commandeer-scripts --example list [DIR]` (default: v1's `C:\dev\commandeer\commands`).

use std::sync::Arc;
use std::time::Instant;

use commandeer_core::{Config, ConfigStore, Ctx, Icon, Item, NullUi, Provider, StepKind, StepResult};
use commandeer_scripts::ScriptsProvider;

fn icon(i: &Icon) -> String {
    match i {
        Icon::None => "none".into(),
        Icon::Named(n) => format!("named:{n}"),
        Icon::File(p) => format!("file:{}", p.display()),
        Icon::Swatch(c) => format!("swatch:{}", c.to_hex()),
    }
}

fn print_item(ctx: &Ctx, item: &Item, indent: usize) {
    let pad = " ".repeat(indent);
    let mut flags = Vec::new();
    if item.is_folder {
        flags.push("folder".to_string());
    }
    if item.search_only {
        flags.push("search-only".into());
    }
    if let Some(s) = &item.section {
        flags.push(format!("section={s}"));
    }
    if let Some(c) = &item.confirm {
        flags.push(format!("confirm=\"{}\"", c.title));
    }
    if let Some(l) = &item.live {
        flags.push(format!("live every {:?}", l.interval));
    }
    println!("{pad}{}  \"{}\"  [{}]", item.id, item.label, flags.join(", "));
    println!("{pad}    icon: {}", icon(&item.icon));
    if let Some(s) = &item.sublabel {
        println!("{pad}    sublabel: {s}");
    }
    if !item.keywords.is_empty() {
        println!("{pad}    keywords: {:?}", item.keywords);
    }
    for a in &item.accessories {
        println!("{pad}    accessory: {}", a.text.as_deref().unwrap_or(""));
    }
    for (k, v) in &item.metadata {
        println!("{pad}    {k}: {v}");
    }
    println!(
        "{pad}    enter: {}",
        item.action_label.as_deref().unwrap_or("(default)")
    );
    // Folders only push a list step — safe to open. Script actions are never called.
    if item.is_folder {
        if let Some(StepResult::Push(step)) = item.action.as_ref().map(|a| a(ctx)) {
            if let StepKind::List { load, .. } = &step.kind {
                for child in load(ctx).unwrap_or_default() {
                    print_item(ctx, &child, indent + 4);
                }
            }
        }
    }
}

fn main() {
    let dir = std::env::args()
        .nth(1)
        .unwrap_or_else(|| r"C:\dev\commandeer\commands".into());
    let cfg = Config {
        scripts_dir: dir.clone(),
        ..Config::default()
    };
    let ctx = Ctx::new(ConfigStore::in_memory(cfg), Arc::new(NullUi));
    let provider = ScriptsProvider::without_seeding();

    let t = Instant::now();
    let items = provider.commands(&ctx);
    let cold = t.elapsed();
    let t = Instant::now();
    let again = provider.commands(&ctx);
    let warm = t.elapsed();
    assert_eq!(items.len(), again.len());

    println!(
        "{} items from {dir}  (cold scan {cold:?}, cached {warm:?})\n",
        items.len()
    );
    for item in &items {
        print_item(&ctx, item, 0);
    }
}
