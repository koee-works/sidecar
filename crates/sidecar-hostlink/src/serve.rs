//! Sending a stored file to the browser, whole or in part.
//!
//! Players ask for parts of a file (`Range: bytes=...`) to skip ahead in it. One range per
//! request is answered; anything else gets the whole file, which the standard allows.

use std::io;

use axum::body::{Body, Bytes};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::BoxError;
use futures_util::TryStream;
use tokio::io::{AsyncReadExt, AsyncSeekExt};

use crate::{encode_filename, transfer};

/// `len` bytes of a file, from `start`. Never empty, never past the end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Part {
    pub start: u64,
    pub len: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Wanted {
    Whole,
    Part(Part),
    /// The range starts after the end of the file: answer with [`beyond`].
    Beyond,
}

/// What a request for a file of `size` bytes asks for.
pub fn wanted(headers: &HeaderMap, size: u64) -> Wanted {
    // Files are sent without a version to compare, so a conditional range can't match.
    if headers.contains_key(header::IF_RANGE) {
        return Wanted::Whole;
    }
    let range = headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().strip_prefix("bytes="))
        .and_then(|v| v.split_once('-'));
    let Some((from, to)) = range else {
        return Wanted::Whole;
    };
    let number = |s: &str| {
        let digits = !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
        digits.then(|| s.parse::<u64>().unwrap_or(u64::MAX))
    };
    let (start, end) = match (number(from.trim()), number(to.trim())) {
        (Some(a), Some(b)) if a <= b => (a, b.saturating_add(1).min(size)),
        (Some(a), None) if to.trim().is_empty() => (a, size),
        // "-500": the last 500 bytes.
        (None, Some(n)) if from.trim().is_empty() => {
            (if n == 0 { size } else { size.saturating_sub(n) }, size)
        }
        _ => return Wanted::Whole,
    };
    if start >= size {
        return Wanted::Beyond;
    }
    Wanted::Part(Part {
        start,
        len: end - start,
    })
}

/// The answer to a range that starts after the end.
pub fn beyond(size: u64) -> Response {
    let mut res = StatusCode::RANGE_NOT_SATISFIABLE.into_response();
    if let Ok(v) = HeaderValue::from_str(&format!("bytes */{size}")) {
        res.headers_mut().insert(header::CONTENT_RANGE, v);
    }
    res
}

/// The part of an open file, ready to stream.
pub async fn read_part(
    mut file: tokio::fs::File,
    part: Option<Part>,
    size: u64,
) -> io::Result<tokio::io::Take<tokio::fs::File>> {
    if let Some(p) = part {
        file.seek(io::SeekFrom::Start(p.start)).await?;
    }
    Ok(file.take(part.map_or(size, |p| p.len)))
}

/// Sends a file, or the `part` of it that `content` holds. With `inline`, shows it in the
/// browser if it's safe to: only types that can't run script; everything else downloads, so a
/// file can never act as a page on Sidecar's origin.
pub fn file_response<S>(
    name: &str,
    size: u64,
    inline: bool,
    part: Option<Part>,
    content: S,
) -> Response
where
    S: TryStream + Send + 'static,
    S::Ok: Into<Bytes>,
    S::Error: Into<BoxError>,
{
    let inline = inline.then(|| transfer::inline_type(name)).flatten();
    let kind = if inline.is_some() {
        "inline"
    } else {
        "attachment"
    };
    let mut res = Body::from_stream(content).into_response();
    if let Some(p) = part {
        *res.status_mut() = StatusCode::PARTIAL_CONTENT;
        let range = format!("bytes {}-{}/{size}", p.start, p.start + p.len - 1);
        if let Ok(v) = HeaderValue::from_str(&range) {
            res.headers_mut().insert(header::CONTENT_RANGE, v);
        }
    }
    let h = res.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(inline.unwrap_or("application/octet-stream")),
    );
    let disposition = format!("{kind}; filename*={}", encode_filename(name));
    if let Ok(v) = HeaderValue::from_str(&disposition) {
        h.insert(header::CONTENT_DISPOSITION, v);
    }
    h.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    h.insert(
        header::CONTENT_LENGTH,
        HeaderValue::from(part.map_or(size, |p| p.len)),
    );
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ask(range: &str, size: u64) -> Wanted {
        let mut h = HeaderMap::new();
        h.insert(header::RANGE, HeaderValue::from_str(range).unwrap());
        wanted(&h, size)
    }

    fn part(start: u64, len: u64) -> Wanted {
        Wanted::Part(Part { start, len })
    }

    #[test]
    fn ranges() {
        assert_eq!(wanted(&HeaderMap::new(), 100), Wanted::Whole);
        assert_eq!(ask("bytes=0-", 100), part(0, 100));
        assert_eq!(ask("bytes=10-19", 100), part(10, 10));
        assert_eq!(ask("bytes=90-500", 100), part(90, 10));
        assert_eq!(ask("bytes=-30", 100), part(70, 30));
        assert_eq!(ask("bytes=-300", 100), part(0, 100));
        assert_eq!(ask("bytes=0-99999999999999999999999", 100), part(0, 100));
        for r in ["bytes=100-", "bytes=-0", "bytes=99999999999999999999999-"] {
            assert_eq!(ask(r, 100), Wanted::Beyond, "{r}");
        }
        assert_eq!(ask("bytes=0-", 0), Wanted::Beyond);
        for r in [
            "bytes=5-2",
            "bytes=0-1,5-6",
            "bytes=-",
            "bytes=a-b",
            "items=0-1",
            "bytes=+1-2",
        ] {
            assert_eq!(ask(r, 100), Wanted::Whole, "{r}");
        }
        let mut h = HeaderMap::new();
        h.insert(header::RANGE, HeaderValue::from_static("bytes=0-1"));
        h.insert(header::IF_RANGE, HeaderValue::from_static("\"x\""));
        assert_eq!(wanted(&h, 100), Wanted::Whole);
    }
}
