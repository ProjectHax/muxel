//! Sound, both ways: alerts and speech to a browser as WAV files, and what somebody said
//! there as plain samples.

use crate::files::{no_answer, refused};
use crate::proto::Sound;
use crate::window::{FromBrowser, Here, Reply, reply};
use axum::Router;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path, Query, State as Shared};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse as _, Response};
use axum::routing::{get, post};
use serde::Deserialize;
use uuid::Uuid;

/// A few sentences.
const LONGEST_PIECE: usize = 16 * 1024;
/// Ten minutes, at 16,000 samples a second of two bytes each.
const LONGEST_SPEECH: usize = 10 * 60 * 16_000 * 2;

pub(crate) fn routes() -> Router<Here> {
    Router::new()
        .route("/sound/{sound}", get(sound))
        .route(
            "/speech",
            post(speech).layer(DefaultBodyLimit::max(LONGEST_PIECE)),
        )
        .route(
            "/dictate",
            // Some browsers end a recording a little later than they are told to.
            post(dictate).layer(DefaultBodyLimit::max(LONGEST_SPEECH + 1024 * 1024)),
        )
}

/// Ask the app something, and answer with what comes of it.
async fn told<T>(
    here: &Here,
    ask: impl FnOnce(Reply<T>) -> FromBrowser,
    shown: impl FnOnce(T) -> Response,
) -> Response {
    let (answer, answered) = reply();
    if here.0.app.send(ask(answer)).await.is_err() {
        return no_answer();
    }
    match answered.await {
        Ok(Ok(told)) => shown(told),
        Ok(Err(why)) => refused(why),
        Err(_) => no_answer(),
    }
}

fn wav(bytes: Vec<u8>) -> Response {
    ([(header::CONTENT_TYPE, "audio/wav")], bytes).into_response()
}

async fn sound(Shared(here): Shared<Here>, Path(sound): Path<Sound>) -> Response {
    told(&here, |answer| FromBrowser::Sound { sound, answer }, wav).await
}

async fn speech(Shared(here): Shared<Here>, text: String) -> Response {
    told(&here, |answer| FromBrowser::Speak { text, answer }, wav).await
}

#[derive(Deserialize)]
struct Dictated {
    browser: Option<Uuid>,
    pane: Option<Uuid>,
}

async fn dictate(
    Shared(here): Shared<Here>,
    Query(Dictated { browser, pane }): Query<Dictated>,
    said: Bytes,
) -> Response {
    if said.is_empty() {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let ask = |answer| FromBrowser::Dictated {
        browser,
        pane,
        said: said.into(),
        answer,
    };
    told(&here, ask, |words| words.into_response()).await
}
