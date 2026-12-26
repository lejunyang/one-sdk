//! One-shot CLI source preferences and diagnostics.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

use crate::backend::Ctx;

#[derive(Default)]
struct Overrides {
    applied: BTreeMap<String, String>,
    warned: BTreeSet<String>,
}

tokio::task_local! {
    static OVERRIDES: RefCell<Overrides>;
}

/// Resolution and installation can rank the same tool on different copies of
/// the configuration. The install queue polls its concurrent futures in this
/// task. Moving ranking to a spawned task would require passing this state
/// explicitly because `tokio::spawn` does not inherit task locals.
pub async fn scope<F: std::future::Future>(command: F) -> F::Output {
    OVERRIDES.scope(RefCell::default(), command).await
}

/// Apply the CLI preference exactly where the command sets a pin. A persisted
/// pin alone never qualifies for a warning about the CLI option.
pub fn apply(ctx: &mut Ctx, tool: &str, id: &str) {
    ctx.config
        .sources
        .per_tool
        .entry(tool.to_owned())
        .or_default()
        .pin = Some(id.to_owned());
    let _ = OVERRIDES.try_with(|state| {
        state
            .borrow_mut()
            .applied
            .insert(tool.to_owned(), id.to_owned());
    });
}

pub(super) fn warn_if_unmatched(tool: &str, pin: &str) {
    let _ = OVERRIDES.try_with(|state| {
        let mut state = state.borrow_mut();
        if state.applied.get(tool).map(String::as_str) != Some(pin) {
            return;
        }
        // Neither the supplied id nor a dynamic package name belongs in logs.
        let label = match tool.split_once(':') {
            Some((namespace, _)) => format!("{namespace}:…"),
            None => tool.to_owned(),
        };
        if state.warned.insert(label.clone()) {
            tracing::warn!(
                "{}",
                crate::t!("log.source_override_unmatched", tool = label)
            );
        }
    });
}
