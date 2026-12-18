//! Commandeer v2 entry point. OWNER: app agent (phase 2).
#![windows_subsystem = "windows"]

fn main() {
    let config = commandeer_core::ConfigStore::load();
    let mut providers = Vec::new();
    providers.extend(commandeer_system::providers());
    providers.push(commandeer_scripts::provider());
    providers.push(commandeer_screenshot::provider());
    providers.extend(commandeer_usage::providers());
    let mut panels = commandeer_system::panels();
    panels.extend(commandeer_usage::panels());
    let _ = commandeer_windowdrag::set_enabled(config.get().window_drag);
    let _palette = commandeer_ui::Palette::create(commandeer_ui::PaletteOptions { config, providers, panels })
        .expect("create palette");
    std::process::exit(commandeer_ui::run_message_loop());
}
