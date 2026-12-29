//! What both servers share: answering HTTP on one connection, stopping, and how
//! two muxel windows recognise each other.

use axum::Router;
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper_util::rt::{TokioIo, TokioTimer};
use sha2::{Digest as _, Sha256};
use std::io;
use std::net::IpAddr;
use std::pin::Pin;
use std::task::{Context, Poll, ready};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::watch;
use tower_service::Service as _;

/// How long somebody may take over the start of a connection or a request.
pub(crate) const PATIENCE: Duration = Duration::from_secs(10);
/// How long somebody may take none of what is sent to them.
const STALLED: Duration = Duration::from_secs(60);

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
        .serve_connection(TokioIo::new(Taking::new(io, STALLED)), service)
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

/// A connection that ends when the other end takes nothing for `patience`. It would keep
/// its place for good otherwise.
struct Taking<I> {
    io: I,
    patience: Duration,
    /// Runs while there is something that it doesn't take.
    waits: Option<Pin<Box<tokio::time::Sleep>>>,
}

impl<I> Taking<I> {
    fn new(io: I, patience: Duration) -> Self {
        Self {
            io,
            patience,
            waits: None,
        }
    }

    fn watch<T>(&mut self, cx: &mut Context<'_>, did: Poll<io::Result<T>>) -> Poll<io::Result<T>> {
        if did.is_ready() {
            self.waits = None;
            return did;
        }
        let patience = self.patience;
        let waits = self
            .waits
            .get_or_insert_with(|| Box::pin(tokio::time::sleep(patience)));
        ready!(waits.as_mut().poll(cx));
        Poll::Ready(Err(io::ErrorKind::TimedOut.into()))
    }
}

impl<I: AsyncRead + Unpin> AsyncRead for Taking<I> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        to: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.io).poll_read(cx, to)
    }
}

impl<I: AsyncWrite + Unpin> AsyncWrite for Taking<I> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        let did = Pin::new(&mut self.io).poll_write(cx, bytes);
        self.watch(cx, did)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let did = Pin::new(&mut self.io).poll_flush(cx);
        self.watch(cx, did)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let did = Pin::new(&mut self.io).poll_shutdown(cx);
        self.watch(cx, did)
    }
}

/// Ends everything a server started when the server ends.
pub(crate) struct Stopper(
    #[expect(dead_code, reason = "dropping it is what counts")] watch::Sender<()>,
);

/// Says when to stop: as soon as one of these is dropped.
#[derive(Clone)]
pub(crate) struct Stop(Vec<watch::Receiver<()>>);

pub(crate) fn stopper() -> (Stopper, Stop) {
    let (sender, receiver) = watch::channel(());
    (Stopper(sender), Stop(vec![receiver]))
}

impl Stop {
    /// Also for whatever stops `other`.
    pub(crate) fn or(mut self, other: &Self) -> Self {
        self.0.extend(other.0.iter().cloned());
        self
    }

    pub(crate) async fn stopped(&mut self) {
        let ends = self
            .0
            .iter_mut()
            .map(|one| Box::pin(async move { while one.changed().await.is_ok() {} }));
        futures::future::select_all(ends).await;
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

#[cfg(test)]
mod tests {
    use super::Taking;
    use std::io::ErrorKind;
    use std::time::Duration;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    #[test]
    fn who_takes_nothing_is_given_up_on_and_who_is_slow_is_not() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build();
        runtime.unwrap().block_on(async {
            let patience = Duration::from_millis(200);
            let (here, mut there) = tokio::io::duplex(8);
            let mut here = Taking::new(here, patience);
            let slow = async {
                let mut byte = [0];
                for _ in 0..16 {
                    tokio::time::sleep(patience / 5).await;
                    there.read_exact(&mut byte).await.unwrap();
                }
            };
            let (sent, ()) = tokio::join!(here.write_all(&[1; 16]), slow);
            sent.unwrap();
            let stalled = here.write_all(&[1; 16]).await.unwrap_err();
            assert_eq!(stalled.kind(), ErrorKind::TimedOut);
        });
    }
}
