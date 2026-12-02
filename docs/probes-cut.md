# Cut-copy probes (dvf-cut)

Date: 2026-11-20. ffmpeg 8.0.1, rusty-chromaprint 0.3.0 (`Configuration::default()` =
`preset_test2`), Rust 1.100 release build. Program:
`cargo run -p dvf-cut --example probe_cut --release` (it opens no window). The clips are
made by `crates/dvf-cut/tests/support/mod.rs` under `%TEMP%\dvf-testclips\cut-v1\`.

## The test audio

- Chromaprint decodes mono s16le at 11025 Hz. One item = 1365 samples = 0.1238 s (8.08 items/s).
  A 90 s file gives 705 items: they cover 87.3 s, because the pipeline delay of about 2.7 s
  gives no items at the end.
- The `testclips` melody (note = a quadratic of the note index mod 24) repeats every 12 notes =
  3 s. A 90 s clip gave only **209 distinct items of 705**, and the remux and the MP3 copy got
  their best offset bin at **-24 items** (one period) instead of 0. Too poor to test offsets.
- So the cut tests replace the soundtrack: `support::rich_audio`, an `aevalsrc` with two voices
  whose notes come from a hash of the note index (lead every 0.25 s, bass every 0.5 s, no
  period), muxed onto a `testclips::base_clip` video (made without audio) by `testclips::derive`.
  dvf-media is unchanged. This audio gives **703 distinct items of 705**.

## Match rates against A (90 s, AAC 128k, 44.1 kHz)

"Offset" is the true offset in items (b[i + offset] vs a[i]). "Votes" is the pair's best
offset bin (2 items wide) after the index skip rules, without `VOTE_MIN`.

| copy of A | offset | exact items | mean BER | votes (bin offset) |
|---|---|---|---|---|
| re-encode AAC → MP3 128k (MKV) | 0 | 30.5 % | 0.036 | 217 (0) |
| resample 44.1 → 48 kHz | 0 | 98.7 % | 0.000 | 694 (0) |
| remux to MKV (`-c copy`) | 0 | 34.0 % | 0.033 | 241 (0) |
| trimmed 12 s + 5 s, re-encoded (73 s) | -97 | 62.9 % | 0.014 | 356 (-98) |
| truncated, first 50 s, stream copy | 0 | 100.0 % | 0.000 | 381 (0) |
| same audio (A from 12 s), other video, 60 s | -97 | 62.2 % | 0.014 | 287 (-98) |
| episode 1 (20 s of A, then 70 s of B) | 0 | 20.3 % | 0.352 | 142 (0) |
| unrelated B | — | 0.0 % | 0.447 | 0 |
| unrelated C | — | 0.0 % | 0.445 | 0 |

| other false pair | votes |
|---|---|
| B vs C | 0 |
| trimmed copy vs B, vs C | 0, 0 |
| episode 1 vs C | 0 |
| episode 1 vs episode 2 (shared 20 s intro) | 141 (true partial match, rejected by coverage) |

Notes:

- The remux and the MP3 copy have a low exact rate (30–34 %) but a low BER (0.03–0.04). MKV
  does not apply the MP4 edit list that skips the AAC priming samples (and MP3 adds its own
  encoder delay), so the audio moves by a fraction of an item (about 1024 samples at 44.1 kHz =
  0.19 item). Exact item equality suffers; the bit-error rate does not. The votes are still
  217–241 for 87 s.
- Unrelated audio: mean BER 0.445–0.447 (random items would give 0.5), and no exact item at any
  offset: 0 votes.

## VOTE_MIN

- The weakest true match is the MP3 copy: 217 votes over 87 s = **2.5 votes/s**. At that rate
  the shortest accepted span (`CUT_MIN_SPAN_SECS` = 15 s) gives about 37 votes.
- The strongest false pair (not a shared intro) has **0 votes**.
- **`VOTE_MIN` stays 12** (the start value): it is reached by about 5 s of MP3-quality overlap,
  well under the 15 s span that accept() needs anyway, so it never drops a pair that accept()
  would take; and it is 12 votes above every false pair measured. A lower value only makes more
  candidates for accept(), which is cheap; a higher one (up to about 30) would also fit these
  numbers, but real soundtracks with chance collisions over 30 min (14,500 items) need some
  room, and the posting cap removes the stop words that cause most of them.
- The other constants are unchanged: `POSTING_CAP` 64, `BER_WINDOW` 32, `BER_MAX` 0.35 (true
  copies 0.000–0.036, unrelated 0.445), `CUT_MIN_SPAN_SECS` 15, `CUT_MIN_COVERAGE` 0.85.

## Cost

A 5-min clip (`testclips::base_clip`, seed 704, 320×180), best of 3 runs:

| step | seconds per minute of audio |
|---|---|
| decode only (ffmpeg → s16le, read and discarded) | 0.063 |
| decode + Chromaprint fingerprint | 0.061 |

The fingerprint itself is lost in the noise of the decode: about **0.06 s per minute of
audio**, so the 30-min cap costs about 2 s per file (more for a heavy video container, since
ffmpeg still demuxes it). A fingerprint is 8 items/s × 4 bytes = about 1.9 KB per minute.

## Fixes after the first measurements

### The coverage is measured in item time

- The matched span counts items, and the items of a file end about 2.71 s before its decoded
  audio (90.00 s of PCM gives 705 items = 87.29 s). The first version compared the item span
  with the overlap of the PCM spans, so a short copy lost about 2.7 s of coverage: a copy of
  18 s of audio (15.3 s of items) got a coverage of 0.846 and was rejected.
- Now the possible overlap is the item overlap at the refined offset, so items are compared
  with items. `overlap_secs` is capped at the shorter file's probed duration, and the coverage
  at 1.
- `CUT_MIN_SPAN_SECS` = 15 s still applies to the item span. **The shortest copy that can be
  accepted therefore has about 15 + 2.7 = 17.7 s of audio.** The test
  `short_copy_coverage_counts_items` accepts an 18 s copy (it failed before the fix) and
  rejects a 16 s copy (13.3 s of items).

### The index memory

- The first index was a `HashMap<u32, Vec<(file, pos)>>` plus a `HashMap<u32, usize>` count.
  Almost every key is unique (703 distinct items of 705), so each posting cost about 140 bytes.
- Now it is one flat `Vec<(item, file, pos)>` sorted by item (12 bytes per posting), with a
  directory of the top 16 bits of the item (65,537 offsets, 512 KB) to narrow each binary
  search. A run of one item longer than `POSTING_CAP` is a stop word and is skipped. The vote
  map per file is unchanged.
- Measured by `cargo run -p dvf-cut --example index_bench --release`: random 32-bit items,
  20 planted copies (half the length of their source, 60 % of the items changed), a counting
  allocator for the peak heap during the call. Both indexes give the same candidates, and all
  20 planted pairs are found at the right offset bin.

| set | index | peak heap during `candidates()` | time |
|---|---|---|---|
| 1,000 files × 9,700 items (20 min) | flat sorted (now) | 116 MB | 2.80 s |
| 1,000 files × 9,700 items | HashMap (before) | 1,360 MB | 10.36 s |
| 200 files × 14,500 items (30-min cap) | flat sorted (now) | 34 MB | 0.52 s |
| 200 files × 14,500 items | HashMap (before) | 340 MB | 2.23 s |

The fingerprints themselves (4 bytes per item: 39 MB for the 1,000-file set) are not
counted; they are input. Without the 16-bit directory the flat index took 29.95 s for the
1,000-file set (one binary search over 9.7 M postings per query item).

## The visual check of a same-audio pair

The pair "A's audio from 12 s, C's video" is accepted by the audio (offset 12.01 s, coverage
0.955), and the visual check gives a similarity of **52.7**: unrelated frames have hash
distances near 32 of 64, so a similarity near 50. The edge is returned (the contract floor is
50) and the grouping drops it at any threshold above about 55 (default 90).
