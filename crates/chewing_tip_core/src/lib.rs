pub mod config;
pub mod english_words;
pub mod ipc;
pub mod sandbox;
pub mod shell;
// There is no ureq on i686, and no program of ours there that syncs.
#[cfg(not(target_arch = "x86"))]
pub mod sync;
pub mod update;
