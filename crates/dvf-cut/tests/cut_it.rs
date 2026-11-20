//! Integration tests of the cut finder on generated 90 s clips (ffmpeg needed).

mod support;

use std::sync::Mutex;

use dvf_cut::{AudioCutFinder, accept, candidates};
use dvf_model::{AudioFp, CancelToken, CutFinder, Edge, Relation, VideoRecord};

use support::{Clips, clips, record};

fn finder(cl: &Clips) -> AudioCutFinder {
    AudioCutFinder {
        tools: cl.tools.clone(),
    }
}

/// The edges among the given records, with a check of the progress calls.
fn edges(cl: &Clips, recs: &[VideoRecord]) -> Vec<Edge> {
    let calls = Mutex::new(Vec::new());
    let out = finder(cl).find_edges(recs, &CancelToken::new(), &|d, t| {
        calls.lock().unwrap().push((d, t));
    });
    let calls = calls.into_inner().unwrap();
    let (_, total) = *calls.last().expect("progress is reported");
    assert!(
        calls.iter().all(|&(d, t)| t == total && d <= t),
        "{calls:?}"
    );
    assert!(calls.iter().any(|&(d, _)| d == total), "{calls:?}");
    out
}

/// The audio accept() result of two records, through the index.
fn audio_match(a: &VideoRecord, b: &VideoRecord) -> Option<dvf_model::CutInfo> {
    let (fa, fb) = (a.audio.as_ref()?, b.audio.as_ref()?);
    let fps: Vec<(u32, &AudioFp)> = vec![(a.id, fa), (b.id, fb)];
    let c = candidates(&fps).into_iter().next()?;
    let (x, y, dx, dy) = if c.a == a.id {
        (fa, fb, a.media.duration, b.media.duration)
    } else {
        (fb, fa, b.media.duration, a.media.duration)
    };
    accept(x, y, dx, dy, &c)
}

#[test]
fn trimmed_start_and_end_found() {
    let Some(cl) = clips() else {
        println!("SKIP: ffmpeg not found");
        return;
    };
    let a = record(&cl.tools, 1, &cl.a);
    let t = record(&cl.tools, 2, &cl.trimmed);
    let e = edges(cl, &[a, t]);
    assert_eq!(e.len(), 1, "{e:?}");
    let e = &e[0];
    let cut = e.cut.as_ref().unwrap();
    assert_eq!((e.a, e.b, e.relation), (1, 2, Relation::Cut));
    assert_eq!(cut.shorter, 2);
    assert!((cut.offset_secs - 12.0).abs() <= 0.3, "{cut:?}");
    assert!(cut.coverage >= 0.85 && cut.overlap_secs >= 60.0, "{cut:?}");
    assert!(e.similarity >= 90.0, "{e:?}");
}

#[test]
fn truncated_download_found() {
    let Some(cl) = clips() else {
        println!("SKIP: ffmpeg not found");
        return;
    };
    let a = record(&cl.tools, 3, &cl.a);
    let t = record(&cl.tools, 4, &cl.truncated);
    let e = edges(cl, &[t, a]);
    assert_eq!(e.len(), 1, "{e:?}");
    let cut = e[0].cut.as_ref().unwrap();
    assert_eq!((e[0].a, e[0].b, cut.shorter), (3, 4, 4));
    assert!(cut.offset_secs.abs() <= 0.3, "{cut:?}");
    assert!(e[0].similarity >= 90.0, "{:?}", e[0]);
}

#[test]
fn same_audio_different_video_rejected() {
    let Some(cl) = clips() else {
        println!("SKIP: ffmpeg not found");
        return;
    };
    let a = record(&cl.tools, 5, &cl.a);
    let s = record(&cl.tools, 6, &cl.same_audio);
    // The soundtrack alone is a cut copy at 12 s ...
    let info = audio_match(&a, &s).expect("the audio matches");
    assert!((info.offset_secs - 12.0).abs() <= 0.3, "{info:?}");
    // ... and the visual check rejects it: no edge, or one far below the default threshold
    // (90). Unrelated frames have hash distances near 32 of 64, a similarity near 50, so an
    // edge at >= 50 can still come back; grouping drops it at any threshold above that.
    let e = edges(cl, &[a, s]);
    println!("same audio, other video: {e:?}");
    assert!(e.iter().all(|e| e.similarity < 70.0), "{e:?}");
}

#[test]
fn episodes_with_shared_intro_rejected() {
    let Some(cl) = clips() else {
        println!("SKIP: ffmpeg not found");
        return;
    };
    let e1 = record(&cl.tools, 7, &cl.ep1);
    let e2 = record(&cl.tools, 8, &cl.ep2);
    let a = record(&cl.tools, 9, &cl.a);
    // The 20 s intro gives a candidate, which the coverage rule rejects.
    let fps: Vec<(u32, &AudioFp)> = vec![
        (7, e1.audio.as_ref().unwrap()),
        (8, e2.audio.as_ref().unwrap()),
    ];
    assert_eq!(candidates(&fps).len(), 1);
    assert_eq!(audio_match(&e1, &e2), None);
    assert_eq!(audio_match(&e1, &a), None);
    assert!(edges(cl, &[e1, e2, a]).is_empty());
}

#[test]
fn silent_file_skipped() {
    let Some(cl) = clips() else {
        println!("SKIP: ffmpeg not found");
        return;
    };
    let s = record(&cl.tools, 10, &cl.silent);
    assert!(!s.media.has_audio);
    assert_eq!(s.audio, None);
    // Even when the media info claims audio, a file without an audio stream is an error,
    // not a fingerprint.
    let mut media = s.media.clone();
    media.has_audio = true;
    let r = finder(cl).audio_fingerprint(&cl.silent, &media, &CancelToken::new());
    assert!(r.is_err(), "{r:?}");
    let a = record(&cl.tools, 11, &cl.a);
    assert!(edges(cl, &[a, s]).is_empty());
}

#[test]
fn unrelated_not_matched() {
    let Some(cl) = clips() else {
        println!("SKIP: ffmpeg not found");
        return;
    };
    let a = record(&cl.tools, 12, &cl.a);
    let b = record(&cl.tools, 13, &cl.b);
    let c = record(&cl.tools, 14, &cl.c);
    let fps: Vec<(u32, &AudioFp)> = [&a, &b, &c]
        .iter()
        .map(|r| (r.id, r.audio.as_ref().unwrap()))
        .collect();
    assert!(candidates(&fps).is_empty());
    assert!(edges(cl, &[a, b, c]).is_empty());
}

#[test]
fn reencodes_match_their_source_audio() {
    let Some(cl) = clips() else {
        println!("SKIP: ffmpeg not found");
        return;
    };
    let a = record(&cl.tools, 20, &cl.a);
    for (id, p) in [(21, &cl.mp3), (22, &cl.r48), (23, &cl.remux)] {
        let r = record(&cl.tools, id, p);
        let info = audio_match(&a, &r).unwrap_or_else(|| panic!("{}", p.display()));
        assert!(
            info.offset_secs.abs() <= 0.3 && info.coverage >= 0.85,
            "{info:?}"
        );
        // A whole copy: the whole-copy comparison handles it, not the cut finder.
        assert!(edges(cl, &[a.clone(), r]).is_empty());
    }
}

#[test]
fn cancel_returns_no_new_edges() {
    let Some(cl) = clips() else {
        println!("SKIP: ffmpeg not found");
        return;
    };
    let a = record(&cl.tools, 30, &cl.a);
    let t = record(&cl.tools, 31, &cl.trimmed);
    let cancel = CancelToken::new();
    cancel.cancel();
    assert!(
        finder(cl)
            .find_edges(&[a, t], &cancel, &|_, _| {})
            .is_empty()
    );
}
