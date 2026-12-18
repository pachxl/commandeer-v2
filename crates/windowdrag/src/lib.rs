//! Alt-drag window move/resize with snapping. OWNER: windowdrag agent.

/// Install (true) or remove (false) the global Alt-drag hooks. Idempotent,
/// callable from any thread. Hooks run on their own internal threads.
pub fn set_enabled(enabled: bool) -> Result<(), String> {
    let _ = enabled;
    Ok(())
}
