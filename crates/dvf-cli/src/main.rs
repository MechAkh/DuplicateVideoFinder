//! dvf-cli: a command-line front end of dvf-core, for tests and timing.
//!
//! ```text
//! dvf-cli scan [--threshold N] [--no-cache] [--cache-dir DIR] [--json FILE] [--sort KEY]
//!              [--no-recursive] [--ffmpeg-dir DIR] [--cut] <folders...>
//! dvf-cli fingerprint [--ffmpeg-dir DIR] <file>
//! ```

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use dvf_core::cache::Cache;
use dvf_core::{ScanEnv, ScanOptions, Session, scan};
use dvf_cut::AudioCutFinder;
use dvf_logic::KeepRule;
use dvf_logic::settings::{SortKey, THRESHOLD_DEFAULT, THRESHOLD_MAX, THRESHOLD_MIN};
use dvf_media::{FfmpegTools, locate, probe, visual_fingerprint};
use dvf_model::{CancelToken, CutFinder, Group, MemberRelation, Phase};
use serde_json::{Value, json};

const USAGE: &str = "\
usage:
  dvf-cli scan [options] <folders...>
      --threshold N      the minimum match, 60..100 (default 90)
      --no-cache         neither read nor write the cache
      --cache-dir DIR    the cache folder (default %TEMP%\\dvf-cli-cache)
      --json FILE        write the groups and the errors as JSON
      --sort KEY         space | files | match | path (default space)
      --no-recursive     only the files directly in each folder
      --ffmpeg-dir DIR   the folder of ffmpeg.exe and ffprobe.exe (default: search)
      --cut              find cut copies (audio fingerprints and a visual check)
  dvf-cli fingerprint [--ffmpeg-dir DIR] <file>";

struct ScanArgs {
    threshold: f32,
    use_cache: bool,
    cache_dir: PathBuf,
    json: Option<PathBuf>,
    sort: SortKey,
    recursive: bool,
    ffmpeg_dir: Option<PathBuf>,
    cut: bool,
    folders: Vec<PathBuf>,
}

fn usage_error(msg: &str) -> ExitCode {
    eprintln!("error: {msg}\n\n{USAGE}");
    ExitCode::from(2)
}

/// The value after an option.
fn value(it: &mut impl Iterator<Item = String>, opt: &str) -> Result<String, String> {
    it.next().ok_or_else(|| format!("{opt} needs a value"))
}

fn parse_scan(args: Vec<String>) -> Result<ScanArgs, String> {
    let mut a = ScanArgs {
        threshold: f32::from(THRESHOLD_DEFAULT),
        use_cache: true,
        cache_dir: std::env::temp_dir().join("dvf-cli-cache"),
        json: None,
        sort: SortKey::Space,
        recursive: true,
        ffmpeg_dir: None,
        cut: false,
        folders: Vec::new(),
    };
    let mut it = args.into_iter();
    let mut only_paths = false;
    while let Some(arg) = it.next() {
        if only_paths || !arg.starts_with("--") {
            a.folders.push(PathBuf::from(arg));
            continue;
        }
        match arg.as_str() {
            "--" => only_paths = true,
            "--threshold" => {
                let v = value(&mut it, &arg)?;
                let n: f32 = v.parse().map_err(|_| format!("bad threshold: {v}"))?;
                if !(f32::from(THRESHOLD_MIN)..=f32::from(THRESHOLD_MAX)).contains(&n) {
                    return Err(format!(
                        "the threshold must be {THRESHOLD_MIN}..{THRESHOLD_MAX}"
                    ));
                }
                a.threshold = n;
            }
            "--no-cache" => a.use_cache = false,
            "--cache-dir" => a.cache_dir = PathBuf::from(value(&mut it, &arg)?),
            "--json" => a.json = Some(PathBuf::from(value(&mut it, &arg)?)),
            "--sort" => {
                let v = value(&mut it, &arg)?;
                a.sort = match v.as_str() {
                    "space" => SortKey::Space,
                    "files" => SortKey::Files,
                    "match" => SortKey::Match,
                    "path" => SortKey::Path,
                    _ => return Err(format!("bad sort key: {v}")),
                };
            }
            "--no-recursive" => a.recursive = false,
            "--ffmpeg-dir" => a.ffmpeg_dir = Some(PathBuf::from(value(&mut it, &arg)?)),
            "--cut" => a.cut = true,
            _ => return Err(format!("unknown option: {arg}")),
        }
    }
    if a.folders.is_empty() {
        return Err("no folders given".into());
    }
    Ok(a)
}

fn tools(dir: Option<&Path>) -> Result<FfmpegTools, ExitCode> {
    locate(dir).map_err(|e| {
        eprintln!("error: ffmpeg not found: {e}");
        ExitCode::from(1)
    })
}

fn mb(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / 1e6)
}

fn relation(r: MemberRelation) -> &'static str {
    match r {
        MemberRelation::Reference => "reference",
        MemberRelation::Exact => "exact",
        MemberRelation::Similar => "similar",
        MemberRelation::Cut => "cut",
    }
}

fn phase_name(p: Phase) -> &'static str {
    match p {
        Phase::Discovering => "discovering",
        Phase::Hashing => "hashing",
        Phase::Fingerprinting => "fingerprinting",
        Phase::Audio => "audio",
        Phase::Comparing => "comparing",
    }
}

fn group_json(s: &Session, g: &Group) -> Value {
    let members: Vec<Value> = g
        .members
        .iter()
        .map(|m| {
            let v = &s.videos[m.video as usize];
            json!({
                "id": m.video,
                "path": v.file.path.to_string_lossy(),
                "relation": relation(m.relation),
                "similarity": m.similarity,
                "size": v.file.size,
                "duration": v.media.duration,
                "width": v.media.width,
                "height": v.media.height,
                "cut": m.cut,
            })
        })
        .collect();
    json!({
        "reference": g.reference,
        "reclaimableBytes": s.reclaimable_bytes(g),
        "members": members,
    })
}

fn cmd_scan(args: Vec<String>) -> ExitCode {
    let a = match parse_scan(args) {
        Ok(a) => a,
        Err(e) => return usage_error(&e),
    };
    let tools = match tools(a.ffmpeg_dir.as_deref()) {
        Ok(t) => t,
        Err(c) => return c,
    };
    let cut: Option<Arc<dyn CutFinder>> = if a.cut {
        Some(Arc::new(AudioCutFinder {
            tools: tools.clone(),
        }))
    } else {
        None
    };
    let cache = if a.use_cache {
        let c = Cache::open(&a.cache_dir.join("cache.sqlite"));
        if c.is_none() {
            eprintln!("note: the cache could not be opened; scanning without it");
        }
        c
    } else {
        None
    };
    let env = ScanEnv { tools, cache, cut };
    let opts = ScanOptions {
        folders: a.folders.clone(),
        recursive: a.recursive,
        use_cache: a.use_cache,
        find_cut_copies: a.cut,
    };

    let phases: Mutex<Vec<(Phase, Instant)>> = Mutex::new(Vec::new());
    let result = scan(
        &opts,
        &env,
        &|p| {
            let mut v = phases.lock().unwrap_or_else(|e| e.into_inner());
            if v.last().map(|x| x.0) != Some(p.phase) {
                v.push((p.phase, Instant::now()));
            }
        },
        &CancelToken::new(),
    );
    let end = Instant::now();
    let s = match result {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error: scan {e}");
            return ExitCode::from(1);
        }
    };

    // Best is the largest file, so "reclaimable" is the total minus the largest member.
    let groups = s.groups(a.threshold, a.sort, KeepRule::LargestFile, None);
    let duplicates: usize = groups.iter().map(|g| g.members.len() - 1).sum();
    let reclaimable: u64 = groups.iter().map(|g| s.reclaimable_bytes(g)).sum();
    println!("ffmpeg:          {}", env.tools.version);
    println!("videos:          {}", s.videos.len());
    println!(
        "groups:          {} at threshold {}",
        groups.len(),
        a.threshold
    );
    println!("duplicates:      {duplicates}");
    println!("reclaimable:     {}", mb(reclaimable));
    println!("errors:          {}", s.errors.len());
    println!("skipped (same):  {}", s.skipped_same_file);
    println!("skipped (cloud): {}", s.skipped_online);
    println!("decoded:         {}", s.decoded);
    println!("cache hits:      {}", s.cache_hits);
    println!("elapsed:         {:.2} s", s.elapsed_secs);
    let ph = phases.into_inner().unwrap_or_else(|e| e.into_inner());
    for (k, (p, t)) in ph.iter().enumerate() {
        let next = ph.get(k + 1).map_or(end, |x| x.1);
        println!("  {:<15}{:.2} s", phase_name(*p), (next - *t).as_secs_f64());
    }

    for (k, g) in groups.iter().enumerate() {
        println!();
        println!(
            "group {} ({} files, {} reclaimable)",
            k + 1,
            g.members.len(),
            mb(s.reclaimable_bytes(g))
        );
        for m in &g.members {
            let v = &s.videos[m.video as usize];
            println!(
                "  {:<9} {:>5.1}  {:>10}  {:>7.1} s  {}",
                relation(m.relation),
                m.similarity,
                mb(v.file.size),
                v.media.duration,
                v.file.path.display()
            );
        }
    }
    if !s.errors.is_empty() {
        println!();
        println!("errors:");
        for e in &s.errors {
            println!(
                "  {} [{:?}] {}",
                e.path.display(),
                e.kind,
                e.message.replace(['\r', '\n'], " ")
            );
        }
    }

    if let Some(path) = &a.json {
        let doc = json!({
            "threshold": a.threshold,
            "groups": groups.iter().map(|g| group_json(&s, g)).collect::<Vec<_>>(),
            "errors": s.errors,
            "skippedSameFile": s.skipped_same_file,
            "skippedOnline": s.skipped_online,
            "cacheHits": s.cache_hits,
            "decoded": s.decoded,
            "elapsedSecs": s.elapsed_secs,
        });
        let text = serde_json::to_string_pretty(&doc).unwrap_or_default();
        if let Err(e) = std::fs::write(path, text) {
            eprintln!("error: cannot write {}: {e}", path.display());
            return ExitCode::from(1);
        }
    }
    ExitCode::SUCCESS
}

fn cmd_fingerprint(args: Vec<String>) -> ExitCode {
    let mut it = args.into_iter();
    let mut dir = None;
    let mut file = None;
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--ffmpeg-dir" => match value(&mut it, &arg) {
                Ok(v) => dir = Some(PathBuf::from(v)),
                Err(e) => return usage_error(&e),
            },
            _ if arg.starts_with("--") => return usage_error(&format!("unknown option: {arg}")),
            _ if file.is_none() => file = Some(PathBuf::from(arg)),
            _ => return usage_error("only one file"),
        }
    }
    let Some(file) = file else {
        return usage_error("no file given");
    };
    let tools = match tools(dir.as_deref()) {
        Ok(t) => t,
        Err(c) => return c,
    };
    let cancel = CancelToken::new();
    let t0 = Instant::now();
    let media = match probe(&tools, &file, &cancel) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("error: probe: {e}");
            return ExitCode::from(1);
        }
    };
    let t1 = Instant::now();
    let fp = match visual_fingerprint(&tools, &file, &media, &cancel) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("error: fingerprint: {e}");
            return ExitCode::from(1);
        }
    };
    let t2 = Instant::now();
    println!("file:      {}", file.display());
    println!(
        "media:     {:.3} s, {}x{} (rotation {}), {} {:.3} fps, {} bit/s, audio {:?}, {}",
        media.duration,
        media.width,
        media.height,
        media.rotation,
        media.video_codec,
        media.fps,
        media.bit_rate,
        media.audio_codec,
        media.container
    );
    println!(
        "crop:      x {} y {} w {} h {}",
        fp.crop.x, fp.crop.y, fp.crop.w, fp.crop.h
    );
    for (i, s) in fp.samples.iter().enumerate() {
        match s {
            Some(s) => println!(
                "  {i:>2}  {:>8} ms  d {:016x}  p {:016x}{}",
                s.t_ms,
                s.dhash,
                s.phash,
                if s.flat { "  flat" } else { "" }
            ),
            None => println!("  {i:>2}  missing"),
        }
    }
    println!(
        "time:      probe {:.2} s, fingerprint {:.2} s",
        (t1 - t0).as_secs_f64(),
        (t2 - t1).as_secs_f64()
    );
    ExitCode::SUCCESS
}

fn main() -> ExitCode {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        return usage_error("no command");
    }
    let cmd = args.remove(0);
    match cmd.as_str() {
        "scan" => cmd_scan(args),
        "fingerprint" => cmd_fingerprint(args),
        "-h" | "--help" | "help" => {
            println!("{USAGE}");
            ExitCode::SUCCESS
        }
        _ => usage_error(&format!("unknown command: {cmd}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn parses_scan_options() {
        let a = parse_scan(args(&[
            "--threshold",
            "75",
            "--no-cache",
            "--json",
            "out.json",
            "--sort",
            "match",
            "--cut",
            "C:\\a",
            "--",
            "--odd folder",
        ]))
        .unwrap();
        assert_eq!(a.threshold, 75.0);
        assert!(!a.use_cache && a.cut && a.recursive);
        assert_eq!(a.json, Some(PathBuf::from("out.json")));
        assert_eq!(a.sort, SortKey::Match);
        assert_eq!(
            a.folders,
            [PathBuf::from("C:\\a"), PathBuf::from("--odd folder")]
        );
        assert!(a.cache_dir.ends_with("dvf-cli-cache"));
    }

    #[test]
    fn rejects_bad_scan_options() {
        assert!(parse_scan(args(&[])).is_err());
        assert!(parse_scan(args(&["--threshold", "49", "x"])).is_err());
        assert!(parse_scan(args(&["--threshold"])).is_err());
        assert!(parse_scan(args(&["--bogus", "x"])).is_err());
        assert!(parse_scan(args(&["--sort", "size", "x"])).is_err());
    }
}
