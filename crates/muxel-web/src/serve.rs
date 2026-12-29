//! What both servers share: answering HTTP on one connection, stopping, and how
//! two muxel windows recognise each other.

use axum::Router;
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper_util::rt::{TokioIo, TokioTimer};
use sha2::{Digest as _, Sha256};
use std::net::IpAddr;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::watch;
use tower_service::Service as _;

/// How long somebody may take over the start of a connection or a request.
pub(crate) const PATIENCE: Duration = Duration::from_secs(10);

/// Who is at the other end, as an extension of each request.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Peer {
    pub(crate) address: IpAddr,
    pub(crate) tls: bool,
}

/// Answer requests on `io` with `app` until either end closes it.
pub(crate) async fn serve<I>(io: I, app: Router, peer: Peer, mut stop: Stop)
where
    I: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let service = service_fn(move |mut request: hyper::Request<Incoming>| {
        request.extensions_mut().insert(peer);
        app.clone().call(request)
    });
    let connection = hyper::server::conn::http1::Builder::new()
        .timer(TokioTimer::new())
        .header_read_timeout(PATIENCE)
        .serve_connection(TokioIo::new(io), service)
        .with_upgrades();
    tokio::select! {
        served = connection => {
            if let Err(error) = served {
                log::debug!("web panel: {error}");
            }
        }
        () = stop.stopped() => {}
    }
}

/// Ends everything a server started when the server ends.
pub(crate) struct Stopper(
    #[expect(dead_code, reason = "dropping it is what counts")] watch::Sender<()>,
);

#[derive(Clone)]
pub(crate) struct Stop(watch::Receiver<()>);

pub(crate) fn stopper() -> (Stopper, Stop) {
    let (sender, receiver) = watch::channel(());
    (Stopper(sender), Stop(receiver))
}

impl Stop {
    pub(crate) async fn stopped(&mut self) {
        while self.0.changed().await.is_ok() {}
    }
}

/// Request headers with which the window that has the port shows another window
/// that it may ask, and the one with which the other shows that it is a muxel
/// window: after a crash, any program could be listening on the port it left.
pub(crate) const NONCE: &str = "x-muxel-nonce";
pub(crate) const REQUEST_PROOF: &str = "x-muxel-request";
pub(crate) const ANSWER_PROOF: &str = "x-muxel-answer";
/// The browser's address, which the other window can't see itself.
pub(crate) const PEER: &str = "x-muxel-peer";

pub(crate) fn proof(of: &str, token: &str, nonce: &str) -> String {
    let mut hash = Sha256::new();
    for part in [of, token, nonce] {
        hash.update((part.len() as u64).to_be_bytes());
        hash.update(part);
    }
    hex::encode(hash.finalize())
}
