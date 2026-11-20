//! The `media` and `thumb` URI-scheme protocols, as plain functions (no Tauri runtime needed).
//!
//! - `http://media.localhost/<videoId>`: the file bytes with HTTP Range support, at most
//!   [`MAX_CHUNK`] per response.
//! - `http://thumb.localhost/<videoId>`: the JPEG sprite, made on demand.
//!
//! Both serve only the ids of the current session that are still active (403 otherwise).

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::RwLock;

use dvf_core::Session;
use dvf_model::MediaInfo;
use tauri::http::{Response, StatusCode, header};

use crate::thumbs::{SpriteSpec, ThumbService};

/// The most bytes one media response reads.
pub const MAX_CHUNK: u64 = 4 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RangeError {
    /// Not a single `bytes=` range.
    Invalid,
    /// A valid range that lies outside the file.
    Unsatisfiable,
}

/// The inclusive byte range to send for a `Range` header and a file length. An open or long
/// range is capped at [`MAX_CHUNK`] bytes; no header means the first chunk.
pub fn parse_range(header: Option<&str>, len: u64) -> Result<(u64, u64), RangeError> {
    let cap = |start: u64, end: u64| (start, end.min(start + MAX_CHUNK - 1).min(len - 1));
    let Some(h) = header else {
        if len == 0 {
            return Err(RangeError::Unsatisfiable);
        }
        return Ok(cap(0, len - 1));
    };
    let spec = h
        .trim()
        .strip_prefix("bytes=")
        .ok_or(RangeError::Invalid)?
        .trim();
    if spec.contains(',') {
        return Err(RangeError::Invalid);
    }
    let (a, b) = spec.split_once('-').ok_or(RangeError::Invalid)?;
    let (a, b) = (a.trim(), b.trim());
    let num = |s: &str| -> Result<u64, RangeError> {
        if s.is_empty() || !s.bytes().all(|c| c.is_ascii_digit()) {
            return Err(RangeError::Invalid);
        }
        s.parse::<u64>().map_err(|_| RangeError::Invalid)
    };
    match (a.is_empty(), b.is_empty()) {
        (true, true) => Err(RangeError::Invalid),
        // bytes=-n: the last n bytes.
        (true, false) => {
            let n = num(b)?;
            if n == 0 || len == 0 {
                return Err(RangeError::Unsatisfiable);
            }
            Ok(cap(len - n.min(len), len - 1))
        }
        // bytes=a-
        (false, true) => {
            let start = num(a)?;
            if start >= len {
                return Err(RangeError::Unsatisfiable);
            }
            Ok(cap(start, len - 1))
        }
        // bytes=a-b
        (false, false) => {
            let (start, end) = (num(a)?, num(b)?);
            if end < start {
                return Err(RangeError::Invalid);
            }
            if start >= len {
                return Err(RangeError::Unsatisfiable);
            }
            Ok(cap(start, end))
        }
    }
}

/// The MIME type of a video file, from its extension.
pub fn content_type(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "mp4" | "m4v" => "video/mp4",
        "mov" => "video/quicktime",
        "webm" => "video/webm",
        "mkv" => "video/x-matroska",
        "avi" => "video/x-msvideo",
        "ogv" => "video/ogg",
        _ => "application/octet-stream",
    }
}

/// A video of the current session, copied out so that no lock is held while serving it.
#[derive(Clone, Debug)]
pub struct VideoRef {
    pub id: u32,
    pub path: PathBuf,
    pub size: u64,
    pub mtime_ns: i64,
    pub media: MediaInfo,
    /// False for a file that ffprobe cannot read: it has no sprite.
    pub readable: bool,
}

/// The id in a request path such as `/12` (a query or a trailing part is ignored).
pub fn id_of(uri_path: &str) -> Option<u32> {
    let p = uri_path.trim_start_matches('/');
    let end = p.find(['/', '?', '#']).unwrap_or(p.len());
    let s = &p[..end];
    if s.is_empty() || !s.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

/// The active video for a request path; `FORBIDDEN` for any other id.
pub fn lookup(session: Option<&Session>, uri_path: &str) -> Result<VideoRef, StatusCode> {
    let id = id_of(uri_path).ok_or(StatusCode::FORBIDDEN)?;
    let s = session.ok_or(StatusCode::FORBIDDEN)?;
    if !s.is_video_active(id) {
        return Err(StatusCode::FORBIDDEN);
    }
    let v = s.videos.get(id as usize).ok_or(StatusCode::FORBIDDEN)?;
    Ok(VideoRef {
        id,
        path: v.file.path.clone(),
        size: v.file.size,
        mtime_ns: v.file.mtime_ns,
        media: v.media.clone(),
        readable: s.is_readable(id),
    })
}

fn lookup_locked(
    session: &RwLock<Option<Session>>,
    uri_path: &str,
) -> Result<VideoRef, StatusCode> {
    let guard = session.read().unwrap_or_else(|e| e.into_inner());
    lookup(guard.as_ref(), uri_path)
}

pub fn status(code: StatusCode) -> Response<Vec<u8>> {
    Response::builder()
        .status(code)
        .header(header::CACHE_CONTROL, "no-store")
        .body(Vec::new())
        .unwrap_or_default()
}

/// The bytes of `path` for a `Range` header: 206 with `Content-Range`, 416 for a bad range,
/// 404 for a missing file.
pub fn media_response(path: &Path, range: Option<&str>) -> Response<Vec<u8>> {
    let mut f = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return status(StatusCode::NOT_FOUND),
        Err(_) => return status(StatusCode::NOT_FOUND),
    };
    let len = match f.metadata() {
        Ok(m) if m.is_file() => m.len(),
        _ => return status(StatusCode::NOT_FOUND),
    };
    let ctype = content_type(path);
    if len == 0 && range.is_none() {
        return Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, ctype)
            .header(header::ACCEPT_RANGES, "bytes")
            .header(header::CACHE_CONTROL, "no-store")
            .body(Vec::new())
            .unwrap_or_default();
    }
    let (start, end) = match parse_range(range, len) {
        Ok(r) => r,
        Err(_) => {
            return Response::builder()
                .status(StatusCode::RANGE_NOT_SATISFIABLE)
                .header(header::CONTENT_RANGE, format!("bytes */{len}"))
                .header(header::ACCEPT_RANGES, "bytes")
                .header(header::CACHE_CONTROL, "no-store")
                .body(Vec::new())
                .unwrap_or_default();
        }
    };
    let n = (end - start + 1) as usize;
    let mut buf = vec![0u8; n];
    if f.seek(SeekFrom::Start(start)).is_err() || f.read_exact(&mut buf).is_err() {
        return status(StatusCode::INTERNAL_SERVER_ERROR);
    }
    Response::builder()
        .status(StatusCode::PARTIAL_CONTENT)
        .header(header::CONTENT_TYPE, ctype)
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CONTENT_RANGE, format!("bytes {start}-{end}/{len}"))
        .header(header::CONTENT_LENGTH, n.to_string())
        .header(header::CACHE_CONTROL, "no-store")
        .body(buf)
        .unwrap_or_default()
}

/// The whole `media` request.
pub fn media_request(
    session: &RwLock<Option<Session>>,
    uri_path: &str,
    range: Option<&str>,
) -> Response<Vec<u8>> {
    match lookup_locked(session, uri_path) {
        Ok(v) => media_response(&v.path, range),
        Err(code) => status(code),
    }
}

/// The size and mtime (ns) of a file now, as dvf-core's discovery reads them.
pub fn file_stamp(path: &Path) -> std::io::Result<(u64, i64)> {
    let md = std::fs::metadata(path)?;
    if !md.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "not a file",
        ));
    }
    let mtime = match md.modified() {
        Ok(t) => match t.duration_since(std::time::UNIX_EPOCH) {
            Ok(d) => i64::try_from(d.as_nanos()).unwrap_or(i64::MAX),
            Err(e) => -i64::try_from(e.duration().as_nanos()).unwrap_or(i64::MAX),
        },
        Err(_) => 0,
    };
    Ok((md.len(), mtime))
}

/// The whole `thumb` request: 403 for an unknown id; 404 for an unreadable file, when the
/// file is missing or changed since the scan, or the sprite fails. The request waits while
/// the sprite is made.
pub fn thumb_request(
    session: &RwLock<Option<Session>>,
    thumbs: &ThumbService,
    uri_path: &str,
) -> Response<Vec<u8>> {
    let v = match lookup_locked(session, uri_path) {
        Ok(v) => v,
        Err(code) => return status(code),
    };
    if !v.readable {
        return status(StatusCode::NOT_FOUND);
    }
    match file_stamp(&v.path) {
        Ok((size, mtime)) if size == v.size && mtime == v.mtime_ns => {}
        _ => return status(StatusCode::NOT_FOUND),
    }
    let spec = SpriteSpec {
        src: v.path,
        size: v.size,
        mtime_ns: v.mtime_ns,
        media: v.media,
    };
    let jpg = match thumbs.request(spec).wait() {
        Ok(p) => p,
        Err(_) => return status(StatusCode::NOT_FOUND),
    };
    match std::fs::read(&jpg) {
        Ok(bytes) => Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "image/jpeg")
            .header(header::CACHE_CONTROL, "no-store")
            .body(bytes)
            .unwrap_or_default(),
        Err(_) => status(StatusCode::NOT_FOUND),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{TempDir, session_with};

    #[test]
    fn media_range_header_parsing() {
        let len = 10_000;
        assert_eq!(parse_range(Some("bytes=0-"), len), Ok((0, 9_999)));
        assert_eq!(parse_range(Some("bytes=100-199"), len), Ok((100, 199)));
        assert_eq!(parse_range(Some("bytes=-500"), len), Ok((9_500, 9_999)));
        assert_eq!(parse_range(Some("bytes=-50000"), len), Ok((0, 9_999)));
        assert_eq!(
            parse_range(Some("bytes=9000-20000"), len),
            Ok((9_000, 9_999))
        );
        assert_eq!(parse_range(None, len), Ok((0, 9_999)));
        for bad in [
            "",
            "bytes=",
            "bytes=-",
            "items=0-1",
            "bytes=a-b",
            "bytes=5-1",
            "bytes=0-1,5-6",
            "bytes=+1-2",
        ] {
            assert_eq!(
                parse_range(Some(bad), len),
                Err(RangeError::Invalid),
                "{bad}"
            );
        }
        assert_eq!(
            parse_range(Some("bytes=10000-"), len),
            Err(RangeError::Unsatisfiable)
        );
        assert_eq!(
            parse_range(Some("bytes=20000-30000"), len),
            Err(RangeError::Unsatisfiable)
        );
        assert_eq!(
            parse_range(Some("bytes=-0"), len),
            Err(RangeError::Unsatisfiable)
        );

        // The 4 MiB cap.
        let big = 100 * 1024 * 1024;
        assert_eq!(parse_range(Some("bytes=0-"), big), Ok((0, MAX_CHUNK - 1)));
        assert_eq!(parse_range(None, big), Ok((0, MAX_CHUNK - 1)));
        assert_eq!(
            parse_range(Some("bytes=10-"), big),
            Ok((10, 10 + MAX_CHUNK - 1))
        );
        assert_eq!(
            parse_range(Some(&format!("bytes=0-{}", big - 1)), big),
            Ok((0, MAX_CHUNK - 1))
        );
        assert_eq!(
            parse_range(Some("bytes=-104857600"), big),
            Ok((0, MAX_CHUNK - 1))
        );

        // The responses.
        let d = TempDir::new("range");
        let p = d.path().join("v.mp4");
        let data: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
        std::fs::write(&p, &data).unwrap();
        let r = media_response(&p, Some("bytes=100-199"));
        assert_eq!(r.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(r.headers()[header::CONTENT_RANGE], "bytes 100-199/10000");
        assert_eq!(r.headers()[header::ACCEPT_RANGES], "bytes");
        assert_eq!(r.headers()[header::CONTENT_TYPE], "video/mp4");
        assert_eq!(r.body().as_slice(), &data[100..200]);
        let r = media_response(&p, Some("bytes=-500"));
        assert_eq!(r.body().as_slice(), &data[9_500..]);
        let r = media_response(&p, None);
        assert_eq!(r.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(r.body().len(), len as usize);
        let r = media_response(&p, Some("bytes=oops"));
        assert_eq!(r.status(), StatusCode::RANGE_NOT_SATISFIABLE);
        assert_eq!(r.headers()[header::CONTENT_RANGE], "bytes */10000");
        let r = media_response(&p, Some("bytes=10000-"));
        assert_eq!(r.status(), StatusCode::RANGE_NOT_SATISFIABLE);
        assert_eq!(
            media_response(&d.path().join("gone.mp4"), None).status(),
            StatusCode::NOT_FOUND
        );
    }

    #[test]
    fn unknown_id_forbidden() {
        let d = TempDir::new("forbid");
        let p = d.path().join("v.mp4");
        std::fs::write(&p, b"0123456789").unwrap();
        let (session, _) = session_with(&[&p, &p]);
        let lock = RwLock::new(Some(session));
        let thumbs = ThumbService::new(d.path().join("thumbs"), None);
        for path in ["/7", "/abc", "/", "/-1", "/99999999999"] {
            assert_eq!(
                media_request(&lock, path, None).status(),
                StatusCode::FORBIDDEN,
                "{path}"
            );
            assert_eq!(
                thumb_request(&lock, &thumbs, path).status(),
                StatusCode::FORBIDDEN,
                "{path}"
            );
        }
        // A known id is served; an inactive (recycled) one is forbidden.
        assert_eq!(
            media_request(&lock, "/1", None).status(),
            StatusCode::PARTIAL_CONTENT
        );
        lock.write().unwrap().as_mut().unwrap().take_videos(&[1]);
        assert_eq!(
            media_request(&lock, "/1", None).status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            thumb_request(&lock, &thumbs, "/1").status(),
            StatusCode::FORBIDDEN
        );
        // No session: every id is forbidden.
        let empty = RwLock::new(None);
        assert_eq!(
            media_request(&empty, "/0", None).status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            thumb_request(&empty, &thumbs, "/0").status(),
            StatusCode::FORBIDDEN
        );
    }

    #[test]
    fn thumb_missing_file_is_404() {
        let d = TempDir::new("thumb404");
        let p = d.path().join("v.mp4");
        let q = d.path().join("w.mp4");
        std::fs::write(&p, b"0123456789").unwrap();
        std::fs::write(&q, b"0123456789").unwrap();
        let (session, _) = session_with(&[&p, &q]);
        let lock = RwLock::new(Some(session));
        let thumbs = ThumbService::new(d.path().join("thumbs"), None);
        std::fs::remove_file(&p).unwrap();
        assert_eq!(
            thumb_request(&lock, &thumbs, "/0").status(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            media_request(&lock, "/0", None).status(),
            StatusCode::NOT_FOUND
        );
        // A file that changed since the scan is 404 too.
        std::fs::write(&q, b"0123456789 and more").unwrap();
        assert_eq!(
            thumb_request(&lock, &thumbs, "/1").status(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(thumbs.queued(), 0);
    }

    #[test]
    fn thumb_of_unreadable_member_is_404_and_media_is_served() {
        let d = TempDir::new("thumbunread");
        let p = d.path().join("v.mp4");
        let q = d.path().join("w.mp4");
        std::fs::write(&p, b"0123456789").unwrap();
        std::fs::write(&q, b"0123456789").unwrap();
        let (mut session, _) = session_with(&[&p, &q]);
        session.set_unreadable(&[0, 1]);
        let lock = RwLock::new(Some(session));
        let thumbs = ThumbService::new(d.path().join("thumbs"), None);
        assert_eq!(
            thumb_request(&lock, &thumbs, "/0").status(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(thumbs.queued(), 0);
        // The bytes may still be served.
        assert!(media_request(&lock, "/1", None).status().is_success());
    }

    #[test]
    fn id_parsing() {
        assert_eq!(id_of("/12"), Some(12));
        assert_eq!(id_of("12"), Some(12));
        assert_eq!(id_of("/12?x=1"), Some(12));
        assert_eq!(id_of("/12/"), Some(12));
        assert_eq!(id_of("/1a"), None);
        assert_eq!(id_of("/"), None);
    }
}
