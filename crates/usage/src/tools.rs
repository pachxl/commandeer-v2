//! Tools provider: the Time Zone Converter (v1 `src/providers/tools.ts`;
//! the Calculator is removed in v2).

use std::sync::Arc;

use commandeer_core::{Ctx, Icon, Item, Preview, Provider, Step, StepKind, StepResult};

use crate::timezones::{try_time_conversion, warm};

const SECTION: &str = "Tools";

fn copy_result(ctx: &Ctx, query: &str) -> StepResult {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return StepResult::Pop;
    }
    let Some(result) = try_time_conversion(trimmed) else {
        ctx.error(format!("Could not parse '{trimmed}' — try '4pm bst to est'"));
        return StepResult::Stay;
    };
    match commandeer_core::shell::set_clipboard_text(&result.copy) {
        Ok(()) => ctx.success(format!("{} — copied", result.sublabel)),
        Err(e) => ctx.error(format!("Copy failed: {e}")),
    }
    // Stay open so the user can keep converting (v1 behaviour).
    StepResult::Stay
}

pub fn timezones_step() -> Step {
    // Opening runs on a worker thread: enumerate Windows zones now so the
    // UI-thread previews only hit the cache.
    warm();
    Step::new(
        "timezones:input",
        "Time Zone Converter",
        StepKind::Input {
            initial: String::new(),
            preview: Some(Arc::new(|query: &str| {
                let trimmed = query.trim();
                if trimmed.is_empty() {
                    return None;
                }
                try_time_conversion(trimmed).map(|r| Preview {
                    label: r.label,
                    sublabel: Some(r.sublabel),
                })
            })),
            on_commit: Arc::new(copy_result),
        },
    )
    .placeholder("e.g. 4pm bst to est, 16:30 to tokyo, now in new york...")
    .icon(Icon::named("clock"))
}

pub fn timezones_command() -> Item {
    Item::new("builtin:timezones", "Time Zone Converter")
        .sublabel("Convert times between zones (4pm bst to est)")
        .named_icon("clock")
        .section(SECTION)
        .search_only()
        .keywords(["time", "timezone", "zone", "convert", "clock", "utc"])
        .opens(|_| timezones_step())
}

pub struct ToolsProvider;

impl Provider for ToolsProvider {
    fn id(&self) -> &str {
        "tools"
    }
    fn commands(&self, _ctx: &Ctx) -> Vec<Item> {
        warm();
        vec![timezones_command()]
    }
    /// v1's `@time` root prefix: `@time 4pm bst to est` shows the result inline.
    fn search(&self, _ctx: &Ctx, query: &str) -> Vec<Item> {
        let Some(rest) = query.trim_start().strip_prefix("@time") else {
            return Vec::new();
        };
        let rest = rest.trim().to_string();
        let Some(result) = try_time_conversion(&rest) else {
            return Vec::new();
        };
        let mut item = Item::new("timezones:result", result.label.clone())
            .sublabel(result.sublabel.clone())
            .named_icon("clock")
            .section(SECTION)
            .keywords(["@time".to_string(), rest.clone()])
            .action_label("Copy")
            .action(move |ctx| copy_result(ctx, &rest));
        item.search_only = true;
        vec![item]
    }
}
