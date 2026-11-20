//! The audio fingerprint: ffmpeg decodes mono s16le at 11025 Hz, and the PCM goes straight
//! into a Chromaprint fingerprinter, chunk by chunk (spec §6.6 step 1).

use std::ffi::OsString;
use std::path::Path;
use std::time::Duration;

use dvf_media::FfmpegTools;
use dvf_media::runner::run_streaming;
use dvf_model::{AudioFp, CancelToken, ErrorKind, MediaError, MediaInfo};
use rusty_chromaprint::{Configuration, Fingerprinter};

use crate::CUT_AUDIO_CAP_SECS;

/// The sample rate that ffmpeg decodes to (Chromaprint's own rate, so it never resamples).
pub const AUDIO_RATE: u32 = 11025;
/// The time limit of one audio decode.
pub const AUDIO_TIMEOUT: Duration = Duration::from_secs(300);
/// A fingerprint whose items cover less than this is too short to judge.
pub const MIN_AUDIO_SECS: f64 = 15.0;

/// The ffmpeg arguments of the decode.
pub fn decode_args(path: &Path) -> Vec<OsString> {
    let mut a: Vec<OsString> = ["-hide_banner", "-nostdin", "-v", "error", "-i"]
        .iter()
        .map(OsString::from)
        .collect();
    a.push(path.as_os_str().to_owned());
    let cap = CUT_AUDIO_CAP_SECS.to_string();
    a.extend(
        [
            "-map", "0:a:0", "-vn", "-ac", "1", "-ar", "11025", "-t", &cap, "-f", "s16le", "pipe:1",
        ]
        .iter()
        .map(OsString::from),
    );
    a
}

/// Feeds little-endian s16 bytes to a fingerprinter, in chunks of any length. An odd byte at
/// the end of a chunk is kept for the next one, so a sample split across two chunks survives.
pub struct PcmFeeder {
    printer: Fingerprinter,
    config: Configuration,
    carry: Option<u8>,
    buf: Vec<i16>,
    samples: u64,
}

impl PcmFeeder {
    pub fn new() -> Result<Self, MediaError> {
        let config = Configuration::default();
        let mut printer = Fingerprinter::new(&config);
        printer
            .start(AUDIO_RATE, 1)
            .map_err(|e| MediaError::new(ErrorKind::Other, format!("chromaprint: {e:?}")))?;
        Ok(PcmFeeder {
            printer,
            config,
            carry: None,
            buf: Vec::new(),
            samples: 0,
        })
    }

    pub fn feed(&mut self, mut bytes: &[u8]) {
        self.buf.clear();
        if let Some(lo) = self.carry.take() {
            match bytes.split_first() {
                Some((&hi, rest)) => {
                    self.buf.push(i16::from_le_bytes([lo, hi]));
                    bytes = rest;
                }
                None => {
                    self.carry = Some(lo);
                    return;
                }
            }
        }
        let (pairs, rest) = bytes.as_chunks::<2>();
        if let [odd] = rest {
            self.carry = Some(*odd);
        }
        self.buf
            .extend(pairs.iter().map(|&p| i16::from_le_bytes(p)));
        self.samples += self.buf.len() as u64;
        self.printer.consume(&self.buf);
    }

    /// The number of whole samples fed so far.
    pub fn samples(&self) -> u64 {
        self.samples
    }

    /// Flushes the fingerprinter and returns the fingerprint. `span_secs` is the length of
    /// the PCM that was fed.
    pub fn finish(mut self) -> AudioFp {
        self.printer.finish();
        AudioFp {
            items: self.printer.fingerprint().to_vec(),
            item_secs: self.config.item_duration_in_seconds() as f64,
            span_secs: self.samples as f64 / AUDIO_RATE as f64,
        }
    }
}

/// True when the items cover at least [`MIN_AUDIO_SECS`].
pub fn long_enough(fp: &AudioFp) -> bool {
    fp.items.len() as f64 * fp.item_secs >= MIN_AUDIO_SECS
}

/// The audio fingerprint of the first 30 min of the first audio stream.
/// `Ok(None)` when the file has no audio, or less than 15 s of fingerprint items.
pub fn audio_fingerprint(
    t: &FfmpegTools,
    path: &Path,
    media: &MediaInfo,
    cancel: &CancelToken,
) -> Result<Option<AudioFp>, MediaError> {
    if !media.has_audio {
        return Ok(None);
    }
    let mut feeder = PcmFeeder::new()?;
    run_streaming(
        &t.ffmpeg,
        &decode_args(path),
        AUDIO_TIMEOUT,
        cancel,
        &mut |chunk| {
            feeder.feed(chunk);
            true
        },
    )
    .map_err(|e| match e.kind {
        ErrorKind::Other => MediaError::new(ErrorKind::Unreadable, e.message),
        _ => e,
    })?;
    let fp = feeder.finish();
    Ok(long_enough(&fp).then_some(fp))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A seeded tone sequence, as s16le bytes.
    fn pcm(secs: f64) -> Vec<u8> {
        let n = (secs * AUDIO_RATE as f64) as usize;
        let mut out = Vec::with_capacity(n * 2);
        for i in 0..n {
            let t = i as f64 / AUDIO_RATE as f64;
            let note = ((t * 4.0).floor() as u64 * 7919 % 24) as f64;
            let f = 220.0 * 2f64.powf(note / 12.0);
            let v = (0.3 * (2.0 * std::f64::consts::PI * f * t).sin() * 32767.0) as i16;
            out.extend_from_slice(&v.to_le_bytes());
        }
        out
    }

    fn print(chunks: &[&[u8]]) -> AudioFp {
        let mut f = PcmFeeder::new().unwrap();
        for c in chunks {
            f.feed(c);
        }
        f.finish()
    }

    #[test]
    fn odd_chunk_borders_give_the_same_fingerprint() {
        let bytes = pcm(20.0);
        let whole = print(&[&bytes]);
        let mut parts: Vec<&[u8]> = Vec::new();
        let mut rest = &bytes[..];
        let mut k = 1usize;
        while !rest.is_empty() {
            let n = (k * 997 % 4093).min(rest.len());
            let (a, b) = rest.split_at(n);
            parts.push(a);
            rest = b;
            k += 1;
        }
        parts.insert(3, &[]);
        let split = print(&parts);
        assert_eq!(whole, split);
        assert!(!whole.items.is_empty());
        assert!((whole.span_secs - 20.0).abs() < 1e-3);
        assert!((whole.item_secs - 1365.0 / 11025.0).abs() < 1e-6);
    }

    #[test]
    fn short_audio_is_not_long_enough() {
        assert!(!long_enough(&print(&[&pcm(10.0)])));
        assert!(long_enough(&print(&[&pcm(30.0)])));
    }

    #[test]
    fn decode_args_follow_the_spec() {
        let a: Vec<String> = decode_args(Path::new(r"C:\x y.mp4"))
            .iter()
            .map(|s| s.to_string_lossy().into_owned())
            .collect();
        let s = a.join(" ");
        assert!(
            s.contains(r"-i C:\x y.mp4 -map 0:a:0 -vn -ac 1 -ar 11025 -t 1800 -f s16le pipe:1")
        );
    }
}
