pub mod events;
pub mod history;
pub mod model;

#[cfg(windows)]
pub mod collector;
#[cfg(windows)]
pub mod diagnostics;
#[cfg(windows)]
pub mod lifecycle;
#[cfg(windows)]
pub mod metadata;
#[cfg(windows)]
pub mod setup;
#[cfg(windows)]
pub mod startup;
#[cfg(windows)]
pub mod storage;
#[cfg(windows)]
pub mod ui;
#[cfg(windows)]
pub mod updates;
