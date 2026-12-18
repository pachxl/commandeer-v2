//! User scripts directory → commands. OWNER: scripts agent.

use std::sync::Arc;

use commandeer_core::{Ctx, Item, Provider};

/// Root provider listing the scripts in `config.scripts_dir`.
pub fn provider() -> Arc<dyn Provider> {
    struct P;
    impl Provider for P {
        fn id(&self) -> &str {
            "scripts"
        }
        fn commands(&self, _ctx: &Ctx) -> Vec<Item> {
            Vec::new()
        }
    }
    Arc::new(P)
}
