//! How fast a connection sends.

use std::sync::Arc;

use quinn::congestion::{BbrConfig, ControllerFactory};

/// By what arrives, not by what is lost: a line that loses a packet now and then isn't full. Measured on simulated
/// lines (`testbed/run`): at 2% lost on 12 Mbit/s, 10 Mbit/s instead of under one.
pub(crate) fn factory() -> Arc<dyn ControllerFactory + Send + Sync> {
    Arc::new(BbrConfig::default())
}
