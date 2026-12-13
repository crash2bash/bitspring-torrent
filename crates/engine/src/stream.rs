//! Files of torrents over HTTP on this machine, for players that open addresses.
//!
//! `GET /<key>/<torrent id>/<file index>/<file name>`, with range requests: a player seeks by
//! asking for bytes from an offset, and the engine fetches the pieces there first.
//!
//! The endpoint listens on the loopback interface only and every address carries a key made
//! at start, so a web page open in a browser on the same machine cannot guess its way to a
//! file (it knows neither the port nor the key).

use std::{io::SeekFrom, net::SocketAddr, sync::Arc};

use anyhow::Context;
use axum::{
    Router,
    body::Body,
    extract::{Path, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio_util::io::ReaderStream;
use torrent_core::ids;

use crate::{session::Session, settings::random_u64};

pub(crate) struct StreamServer {
    addr: SocketAddr,
    key: String,
    task: tokio::task::JoinHandle<()>,
}

impl StreamServer {
    pub(crate) fn url(&self, id: &str, file: usize, name: &str) -> String {
        format!("http://{}/{}/{id}/{file}/{}", self.addr, self.key, encode_segment(name))
    }
}

impl Drop for StreamServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[derive(Clone)]
struct Shared {
    session: Arc<Session>,
    key: String,
}

pub(crate) async fn serve(session: Arc<Session>) -> anyhow::Result<StreamServer> {
    let key = format!("{:016x}{:016x}", random_u64(), random_u64());
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.context("binding the stream endpoint")?;
    let addr = listener.local_addr()?;
    let app = Router::new()
        .route("/{key}/{id}/{file}", get(stream_file))
        .route("/{key}/{id}/{file}/{name}", get(stream_file))
        .with_state(Shared { session, key: key.clone() });
    let task = tokio::spawn(async move {
        if let Err(e) = axum::serve(listener, app).await {
            tracing::error!("stream endpoint stopped: {e}");
        }
    });
    Ok(StreamServer { addr, key, task })
}

async fn stream_file(State(s): State<Shared>, Path(parts): Path<Vec<String>>, headers: HeaderMap) -> Response {
    let [key, id, file, ..] = parts.as_slice() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if *key != s.key {
        return StatusCode::NOT_FOUND.into_response();
    }
    let hash = (id.len() == 40).then(|| ids::from_hex::<20>(id)).flatten();
    let (Some(torrent), Ok(file)) = (hash.and_then(|hash| s.session.get(&hash)), file.parse::<usize>()) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let opened = torrent
        .asked(async |h| {
            let name = h.info().await.ok().and_then(|info| info.files.get(file)?.path.last().cloned());
            h.stream(file).await.map(|stream| (stream, name))
        })
        .await;
    let (mut stream, name) = match opened {
        Some(Ok(opened)) => opened,
        Some(Err(why)) => return (StatusCode::NOT_FOUND, why).into_response(),
        None => return (StatusCode::NOT_FOUND, "the torrent is not to be had as it stands").into_response(),
    };
    let len = stream.len();

    let mut out = HeaderMap::new();
    out.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    if let Some(mime) = name.as_deref().and_then(mime_of) {
        out.insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
    }

    let range = headers.get(header::RANGE).and_then(|v| v.to_str().ok()).map(|v| parse_range(v, len));
    let (status, start, count) = match range {
        None => (StatusCode::OK, 0, len),
        Some(Some((start, end))) => {
            out.insert(header::CONTENT_RANGE, HeaderValue::from_str(&format!("bytes {start}-{end}/{len}")).unwrap());
            (StatusCode::PARTIAL_CONTENT, start, end - start + 1)
        }
        Some(None) => {
            out.insert(header::CONTENT_RANGE, HeaderValue::from_str(&format!("bytes */{len}")).unwrap());
            return (StatusCode::RANGE_NOT_SATISFIABLE, out).into_response();
        }
    };
    out.insert(header::CONTENT_LENGTH, HeaderValue::from(count));

    if start > 0
        && let Err(e) = stream.seek(SeekFrom::Start(start)).await
    {
        return (StatusCode::INTERNAL_SERVER_ERROR, format!("seeking: {e}")).into_response();
    }
    let body = Body::from_stream(ReaderStream::with_capacity(stream.take(count), 64 * 1024));
    (status, out, body).into_response()
}

/// A `Range` header as the first and last byte to send (both inclusive), or `None` when it
/// asks for nothing this file has. The forms players send: `bytes=A-B`, `bytes=A-`, and
/// `bytes=-N` for the last N bytes (how the index at the end of an MP4 or MKV is found).
fn parse_range(header: &str, len: u64) -> Option<(u64, u64)> {
    let spec = header.trim().strip_prefix("bytes=")?;
    // Several ranges at once would need a multipart answer; no player we know sends them.
    if spec.contains(',') || len == 0 {
        return None;
    }
    let (first, last) = spec.split_once('-')?;
    let (first, last) = (first.trim(), last.trim());
    if first.is_empty() {
        let n: u64 = last.parse().ok()?;
        return (n > 0).then(|| (len.saturating_sub(n), len - 1));
    }
    let first: u64 = first.parse().ok()?;
    let last = if last.is_empty() { len - 1 } else { last.parse::<u64>().ok()?.min(len - 1) };
    (first <= last).then_some((first, last))
}

/// What a player is told a file is, by its name: of what is played, and of what goes
/// with it.
fn mime_of(name: &str) -> Option<&'static str> {
    let (_, extension) = name.rsplit_once('.')?;
    Some(match extension.to_ascii_lowercase().as_str() {
        "mp4" | "m4v" => "video/mp4",
        "mkv" => "video/x-matroska",
        "webm" => "video/webm",
        "avi" => "video/x-msvideo",
        "mov" => "video/quicktime",
        "ts" | "m2ts" => "video/mp2t",
        "mpg" | "mpeg" => "video/mpeg",
        "wmv" => "video/x-ms-wmv",
        "flv" => "video/x-flv",
        "ogv" => "video/ogg",
        "mp3" => "audio/mpeg",
        "m4a" | "m4b" => "audio/mp4",
        "aac" => "audio/aac",
        "flac" => "audio/flac",
        "ogg" | "oga" => "audio/ogg",
        "opus" => "audio/opus",
        "wav" => "audio/wav",
        "srt" => "application/x-subrip",
        "vtt" => "text/vtt",
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "txt" | "nfo" => "text/plain",
        _ => return None,
    })
}

/// A file name as one path segment of a URL.
fn encode_segment(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for b in name.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_players_send() {
        assert_eq!(parse_range("bytes=0-", 1000), Some((0, 999)));
        assert_eq!(parse_range("bytes=100-199", 1000), Some((100, 199)));
        assert_eq!(parse_range("bytes=-100", 1000), Some((900, 999)));
        // Past the end is cut to the end; starting past it is not satisfiable.
        assert_eq!(parse_range("bytes=900-5000", 1000), Some((900, 999)));
        assert_eq!(parse_range("bytes=1000-", 1000), None);
        assert_eq!(parse_range("bytes=5-2", 1000), None);
        assert_eq!(parse_range("bytes=-0", 1000), None);
        assert_eq!(parse_range("bytes=0-1,5-9", 1000), None);
        assert_eq!(parse_range("items=0-1", 1000), None);
        assert_eq!(parse_range("bytes=0-", 0), None);
    }

    #[test]
    fn what_players_are_told_a_file_is() {
        assert_eq!(mime_of("Film.MKV"), Some("video/x-matroska"));
        assert_eq!(mime_of("song.flac"), Some("audio/flac"));
        assert_eq!(mime_of("README"), None);
        assert_eq!(mime_of("archive.rar"), None);
    }

    #[test]
    fn names_in_addresses() {
        assert_eq!(encode_segment("Film (2019) [4K].mkv"), "Film%20%282019%29%20%5B4K%5D.mkv");
        assert_eq!(encode_segment("Фильм.mkv"), "%D0%A4%D0%B8%D0%BB%D1%8C%D0%BC.mkv");
    }
}
