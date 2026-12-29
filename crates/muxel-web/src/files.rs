//! What a page asks for over plain requests: whatever is too large for the live
//! connection, or is only wanted now and then.

use crate::proto::{Ask, Refusal, Repo, Told};
use crate::window::{FromBrowser, Here};
use axum::body::{Body, Bytes};
use axum::extract::{DefaultBodyLimit, Query, State as Shared};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse as _, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use sha2::{Digest as _, Sha256};
use std::path::PathBuf;
use tokio::io::AsyncReadExt as _;
use tokio::sync::oneshot;
use uuid::Uuid;

/// A file in an editor is at most 8 MB, which JSON can make twice as long.
const LARGEST_ASK: usize = 32 * 1024 * 1024;
/// What is uploaded is in memory for a moment.
const LARGEST_UPLOAD: usize = 64 * 1024 * 1024;
const PIECE: usize = 64 * 1024;

/// Which file a page wants.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileOf {
    /// `path` is from the folder of `at`, or an absolute one.
    Path { at: Repo, path: String },
    /// The one in an editor pane.
    Pane(Uuid),
    /// One that went with a message of a chat, by the name it is kept under.
    Chat { chat: Uuid, file: String },
}

/// What a file holds.
pub enum Contents {
    /// Whatever is in this file here.
    Here(PathBuf),
    /// From another computer.
    Fetched(Vec<u8>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UploadTo {
    /// A new file in `folder`, which is one below the project's.
    Folder { project: Uuid, folder: String },
    /// Somewhere its agent can read it, and type the path there.
    Pane(Uuid),
    /// Kept for the next message to a chat, under this name.
    Chat(Uuid),
}

/// Tells a text from any other.
pub fn version(text: &str) -> String {
    hash(text.as_bytes())
}

fn hash(bytes: &[u8]) -> String {
    hex::encode(&Sha256::digest(bytes)[..16])
}

pub(crate) fn routes() -> Router<Here> {
    let limited =
        |route: axum::routing::MethodRouter<Here>, most| route.layer(DefaultBodyLimit::max(most));
    Router::new()
        .route("/ask", limited(post(ask), LARGEST_ASK))
        .route("/file", get(file))
        .route("/upload", limited(post(upload), LARGEST_UPLOAD))
}

pub(crate) fn refused(why: String) -> Response {
    (StatusCode::UNPROCESSABLE_ENTITY, Json(Refusal { why })).into_response()
}

/// The app is gone, or dropped the question.
pub(crate) fn no_answer() -> Response {
    StatusCode::SERVICE_UNAVAILABLE.into_response()
}

#[derive(Deserialize)]
struct Asker {
    browser: Option<Uuid>,
}

/// A page that shows the answer already says so with its tag, and isn't sent it again.
async fn ask(
    Shared((window, _)): Shared<Here>,
    Query(Asker { browser }): Query<Asker>,
    headers: HeaderMap,
    Json(ask): Json<Ask>,
) -> Response {
    let (answer, answered) = oneshot::channel();
    let asked = FromBrowser::Ask {
        browser,
        ask,
        answer,
    };
    if window.app.send(asked).await.is_err() {
        return no_answer();
    }
    let told: Told = match answered.await {
        Ok(Ok(told)) => told,
        Ok(Err(why)) => return refused(why),
        Err(_) => return no_answer(),
    };
    let Ok(text) = serde_json::to_vec(&told) else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let tag = format!("\"{}\"", hash(&text));
    let seen = headers.get(header::IF_NONE_MATCH);
    if seen.is_some_and(|seen| seen.as_bytes() == tag.as_bytes()) {
        return (StatusCode::NOT_MODIFIED, [(header::ETAG, tag)]).into_response();
    }
    let kind = [(header::CONTENT_TYPE, "application/json")];
    ([(header::ETAG, tag)], kind, text).into_response()
}

#[derive(Deserialize)]
struct FileQuery {
    pane: Option<Uuid>,
    project: Option<Uuid>,
    worktree: Option<Uuid>,
    chat: Option<Uuid>,
    path: Option<String>,
}

impl FileQuery {
    fn file(self) -> Option<FileOf> {
        if let Some(pane) = self.pane {
            return Some(FileOf::Pane(pane));
        }
        if let Some(chat) = self.chat {
            let file = self.path?;
            return Some(FileOf::Chat { chat, file });
        }
        let at = match (self.project, self.worktree) {
            (Some(project), None) => Repo::Project(project),
            (None, Some(worktree)) => Repo::Worktree(worktree),
            _ => return None,
        };
        let path = self.path?;
        Some(FileOf::Path { at, path })
    }
}

/// A project's file is never served as something a browser would show by itself: as a
/// page of the panel's own address, it could do all that the panel can.
async fn file(Shared((window, _)): Shared<Here>, Query(query): Query<FileQuery>) -> Response {
    let Some(file) = query.file() else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let (answer, answered) = oneshot::channel();
    if window
        .app
        .send(FromBrowser::Read { file, answer })
        .await
        .is_err()
    {
        return no_answer();
    }
    let (body, length) = match answered.await {
        Ok(Ok(Contents::Fetched(bytes))) => {
            let length = bytes.len() as u64;
            (Body::from(bytes), Some(length))
        }
        Ok(Ok(Contents::Here(path))) => match local(&path).await {
            Ok(found) => found,
            Err(error) => return refused(error.to_string()),
        },
        Ok(Err(why)) => return refused(why),
        Err(_) => return no_answer(),
    };
    let mut response = Response::new(body);
    let headers = response.headers_mut();
    for (name, value) in [
        (header::CONTENT_TYPE, "application/octet-stream"),
        (header::CONTENT_DISPOSITION, "attachment"),
    ] {
        headers.insert(name, HeaderValue::from_static(value));
    }
    if let Some(length) = length {
        headers.insert(header::CONTENT_LENGTH, HeaderValue::from(length));
    }
    response
}

/// The file at `path` in pieces, and how long it is if that is known: one that a
/// program is still writing can have more by the end.
async fn local(path: &std::path::Path) -> std::io::Result<(Body, Option<u64>)> {
    let meta = tokio::fs::metadata(path).await?;
    if !meta.is_file() {
        // Opening a pipe would wait for someone to write to it.
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    let length = meta.len();
    let file = tokio::fs::File::open(path).await?.take(length);
    let pieces = futures::stream::try_unfold(file, |mut file| async move {
        let mut piece = Vec::with_capacity(PIECE);
        let read = (&mut file)
            .take(PIECE as u64)
            .read_to_end(&mut piece)
            .await?;
        std::io::Result::Ok((read > 0).then(|| (Bytes::from(piece), file)))
    });
    Ok((Body::from_stream(pieces), Some(length)))
}

#[derive(Deserialize)]
struct UploadQuery {
    browser: Option<Uuid>,
    pane: Option<Uuid>,
    project: Option<Uuid>,
    chat: Option<Uuid>,
    #[serde(default)]
    folder: String,
    name: String,
}

async fn upload(
    Shared((window, _)): Shared<Here>,
    Query(query): Query<UploadQuery>,
    body: Bytes,
) -> Response {
    let to = match (query.pane, query.project, query.chat) {
        (Some(pane), None, None) => UploadTo::Pane(pane),
        (None, Some(project), None) => UploadTo::Folder {
            project,
            folder: query.folder,
        },
        (None, None, Some(file)) => UploadTo::Chat(file),
        _ => return StatusCode::BAD_REQUEST.into_response(),
    };
    let (answer, answered) = oneshot::channel();
    let asked = FromBrowser::Upload {
        browser: query.browser,
        to,
        name: query.name,
        bytes: body.into(),
        answer,
    };
    if window.app.send(asked).await.is_err() {
        return no_answer();
    }
    match answered.await {
        Ok(Ok(())) => StatusCode::NO_CONTENT.into_response(),
        Ok(Err(why)) => refused(why),
        Err(_) => no_answer(),
    }
}
