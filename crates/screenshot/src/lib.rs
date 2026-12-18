//! Region screenshot + annotation overlay. OWNER: screenshot agent.

use std::sync::Arc;

use commandeer_core::{Ctx, Provider};

/// Start a capture. Non-blocking, callable from any thread; ignored if a
/// capture is already in progress. The caller hides the palette first.
pub fn start(ctx: &Ctx) {
    let _ = ctx;
}

/// Root command(s): "Take Screenshot".
pub fn provider() -> Arc<dyn Provider> {
    struct P;
    impl Provider for P {
        fn id(&self) -> &str {
            "screenshot"
        }
        fn commands(&self, _ctx: &Ctx) -> Vec<commandeer_core::Item> {
            Vec::new()
        }
    }
    Arc::new(P)
}
