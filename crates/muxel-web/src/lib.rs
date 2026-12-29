//! muxel's web panel: the same workspace in a browser.
//!
//! Every muxel window is a process of its own, and they share one port. So a
//! window has two servers. [`window`] answers for the workspace it has open, on a
//! loopback port of its own that only another muxel window knows how to use.
//! [`gate`] listens on the port from Settings, in whichever window got it first:
//! it speaks TLS, asks for the password, serves the page, and passes everything
//! about a workspace on to the window that has it open. [`panel`] keeps the two
//! running. When the window with the port closes, another one takes it over.
//!
//! Nothing here knows GPUI. The app hears what browsers ask for as
//! [`FromBrowser`] and shows them its state with [`Panel::publish`].

mod files;
mod gate;
mod host;
mod panel;
mod ports;
mod proto;
mod relay;
mod room;
mod secrets;
mod serve;
mod spoken;
mod tls;
#[cfg(test)]
mod widths;
mod window;

pub use files::{Contents, FileOf, UploadTo, version};
pub use gate::page_licenses;
pub use host::{addresses, hostname};
pub use panel::{Panel, PanelStatus, Problem, Role, Words, urls};
pub use proto::*;
pub use secrets::{
    SessionInfo, has_password, remove_password, sessions, set_password, sign_out_all,
};
pub use tls::{authority_certificate, authority_fingerprint, reset_authority};
pub use window::{
    Answer, Assets, Browser, FromBrowser, Overheard, PaneEvent, PaneFeed, Reply, Teller, reply,
};
