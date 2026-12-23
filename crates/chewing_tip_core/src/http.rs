//! HTTPS for the update check and the sync, with the TLS of Windows itself.
//!
//! The input method lives inside other people's programs, so nothing it brings along may do
//! anything when those end. aws-lc, the default of ureq, wipes its random state then, asks
//! Windows for random numbers to do so, and aborts the program as Windows no longer has any.

use std::time::Duration;

use ureq::Agent;
use ureq::config::ConfigBuilder;
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
use ureq::typestate::AgentScope;

pub(crate) fn agent(
    settings: impl FnOnce(ConfigBuilder<AgentScope>) -> ConfigBuilder<AgentScope>,
) -> Agent {
    let tls = TlsConfig::builder()
        .provider(TlsProvider::NativeTls)
        .root_certs(RootCerts::PlatformVerifier)
        .build();
    let config = Agent::config_builder()
        .tls_config(tls)
        .timeout_global(Some(Duration::from_secs(30)));
    settings(config).build().into()
}
