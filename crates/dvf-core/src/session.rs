//! The result of a scan: regroup at any threshold with no decoding, auto-select, and the
//! bookkeeping of recycle and undo.

use dvf_logic::settings::SortKey;
use std::path::Path;

use dvf_logic::{KeepRule, KeeperKey, NodeKey, build_groups, keeper_index};
use dvf_model::{Edge, Group, ScanError, VideoRecord};

#[derive(Clone, Debug)]
pub struct Session {
    /// `videos[i].id == i`.
    pub videos: Vec<VideoRecord>,
    pub errors: Vec<ScanError>,
    pub skipped_same_file: u32,
    /// Online-only (cloud placeholder) files that the walk skipped, never read.
    pub skipped_online: u32,
    /// The unique contents whose fingerprint came from the cache.
    pub cache_hits: u32,
    /// The unique contents that ffmpeg probed and fingerprinted in this scan.
    pub decoded: u32,
    pub elapsed_secs: f64,
    /// Every edge with a similarity >= 50, plus every exact edge.
    edges: Vec<Edge>,
    nodes: Vec<NodeKey>,
    active: Vec<bool>,
    /// True for a member of a byte-identical set that ffprobe cannot read: its media
    /// fields are zero and it has no samples (it is in the errors too).
    unreadable: Vec<bool>,
}

fn node_key(v: &VideoRecord) -> NodeKey {
    NodeKey {
        duration: v.media.duration,
        pixels: u64::from(v.media.width) * u64::from(v.media.height),
        bit_rate: v.media.bit_rate,
        size: v.file.size,
        path: v.file.path.to_string_lossy().into_owned(),
    }
}

impl Session {
    pub(crate) fn new(videos: Vec<VideoRecord>, edges: Vec<Edge>) -> Session {
        debug_assert!(videos.iter().enumerate().all(|(i, v)| v.id as usize == i));
        let nodes = videos.iter().map(node_key).collect();
        let active = vec![true; videos.len()];
        let unreadable = vec![false; videos.len()];
        Session {
            videos,
            errors: Vec::new(),
            skipped_same_file: 0,
            skipped_online: 0,
            cache_hits: 0,
            decoded: 0,
            elapsed_secs: 0.0,
            edges,
            nodes,
            active,
            unreadable,
        }
    }

    /// Marks the ids as unreadable (see [`Session::is_readable`]). Unknown ids are ignored.
    #[doc(hidden)]
    pub fn set_unreadable(&mut self, ids: &[u32]) {
        for &id in ids {
            if let Some(u) = self.unreadable.get_mut(id as usize) {
                *u = true;
            }
        }
    }

    /// False for a file that ffprobe cannot read, which is in the results only as a
    /// byte-identical copy. Unknown ids are readable.
    pub fn is_readable(&self, id: u32) -> bool {
        !self.unreadable.get(id as usize).copied().unwrap_or(false)
    }

    /// A session from records (`videos[i].id == i`) and edges, for tests.
    #[doc(hidden)]
    pub fn from_parts(videos: Vec<VideoRecord>, edges: Vec<Edge>) -> Session {
        Session::new(videos, edges)
    }

    /// The stored edges.
    pub fn edges(&self) -> &[Edge] {
        &self.edges
    }

    fn is_active(&self, id: u32) -> bool {
        self.active.get(id as usize).copied().unwrap_or(false)
    }

    /// The star groups at `threshold`, from the stored edges, over the active videos.
    pub fn groups(&self, threshold: f32, sort: SortKey) -> Vec<Group> {
        let edges: Vec<Edge> = self
            .edges
            .iter()
            .filter(|e| self.is_active(e.a) && self.is_active(e.b))
            .cloned()
            .collect();
        let mut groups = build_groups(&self.nodes, &edges, threshold);
        let path = |g: &Group| self.nodes[g.reference as usize].path.as_str();
        let min_sim = |g: &Group| {
            g.members
                .iter()
                .skip(1)
                .map(|m| m.similarity)
                .fold(f32::INFINITY, f32::min)
        };
        match sort {
            SortKey::Space => {
                let mut keyed: Vec<(u64, Group)> = groups
                    .into_iter()
                    .map(|g| (self.reclaimable_bytes(&g), g))
                    .collect();
                keyed.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| path(&a.1).cmp(path(&b.1))));
                groups = keyed.into_iter().map(|(_, g)| g).collect();
            }
            SortKey::Files => groups.sort_by(|a, b| {
                b.members
                    .len()
                    .cmp(&a.members.len())
                    .then_with(|| path(a).cmp(path(b)))
            }),
            SortKey::Match => groups.sort_by(|a, b| {
                min_sim(a)
                    .total_cmp(&min_sim(b))
                    .then_with(|| path(a).cmp(path(b)))
            }),
            // build_groups already orders by the reference path; a stable sort keeps its ties.
            SortKey::Path => groups.sort_by(|a, b| path(a).cmp(path(b))),
        }
        groups
    }

    /// The sum of the member sizes minus the largest member size.
    pub fn reclaimable_bytes(&self, g: &Group) -> u64 {
        let sizes = g
            .members
            .iter()
            .filter_map(|m| self.videos.get(m.video as usize))
            .map(|v| v.file.size);
        let (sum, max) = sizes.fold((0u64, 0u64), |(s, m), x| (s + x, m.max(x)));
        sum - max
    }

    /// The ids to delete: every member except the keeper of each group. `folder` is used
    /// by [`KeepRule::PreferFolder`] only.
    pub fn autoselect(&self, threshold: f32, rule: KeepRule, folder: Option<&Path>) -> Vec<u32> {
        let mut out = Vec::new();
        for g in self.groups(threshold, SortKey::Path) {
            let keys: Vec<KeeperKey> = g
                .members
                .iter()
                .map(|m| {
                    let v = &self.videos[m.video as usize];
                    KeeperKey {
                        size: v.file.size,
                        pixels: u64::from(v.media.width) * u64::from(v.media.height),
                        duration: v.media.duration,
                        mtime: v.file.mtime_ns as f64 / 1e9,
                        bit_rate: v.media.bit_rate,
                        path: v.file.path.to_string_lossy().into_owned(),
                    }
                })
                .collect();
            let keep = keeper_index(&keys, rule, folder);
            out.extend(
                g.members
                    .iter()
                    .enumerate()
                    .filter(|&(i, _)| i != keep)
                    .map(|(_, m)| m.video),
            );
        }
        out
    }

    /// Removes the ids from the active set (after a recycle) and returns their records.
    /// Unknown or already removed ids are ignored.
    pub fn take_videos(&mut self, ids: &[u32]) -> Vec<VideoRecord> {
        let mut out = Vec::new();
        for &id in ids {
            if let Some(a) = self.active.get_mut(id as usize)
                && *a
            {
                *a = false;
                out.push(self.videos[id as usize].clone());
            }
        }
        out
    }

    /// Puts the records back in the active set (after an undo).
    pub fn put_back(&mut self, recs: Vec<VideoRecord>) {
        for r in recs {
            if let Some(a) = self.active.get_mut(r.id as usize) {
                *a = true;
            }
        }
    }

    /// Whether the video is in the active set.
    pub fn is_video_active(&self, id: u32) -> bool {
        self.is_active(id)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use dvf_model::{
        CropBox, FileEntry, MediaInfo, MemberRelation, Relation, SAMPLE_COUNT, VisualFp,
    };
    use std::path::PathBuf;

    pub(crate) fn record(id: u32, path: &str, size: u64, duration: f64) -> VideoRecord {
        VideoRecord {
            id,
            file: FileEntry {
                path: PathBuf::from(path),
                size,
                mtime_ns: i64::from(id) * 1_000_000_000,
            },
            media: MediaInfo {
                duration,
                width: 1280,
                height: 720,
                rotation: 0,
                video_codec: "h264".into(),
                fps: 30.0,
                bit_rate: size * 8 / duration.max(1.0) as u64,
                has_audio: true,
                audio_codec: None,
                container: "mp4".into(),
            },
            visual: VisualFp {
                samples: vec![None; SAMPLE_COUNT],
                crop: CropBox::FULL,
            },
            content_hash: None,
            audio: None,
        }
    }

    fn edge(a: u32, b: u32, relation: Relation, similarity: f32) -> Edge {
        Edge {
            a,
            b,
            relation,
            similarity,
            cut: None,
        }
    }

    fn sample_session() -> Session {
        // 0..3: one group (0-1 exact, 0-2 at 95, 0-3 at 80); 4-5: a pair at 70.
        let videos = vec![
            record(0, r"C:\v\a.mp4", 100, 60.0),
            record(1, r"C:\v\b.mp4", 100, 60.0),
            record(2, r"C:\v\c.mp4", 50, 60.0),
            record(3, r"C:\v\d.mp4", 30, 60.0),
            record(4, r"C:\w\e.mp4", 1000, 30.0),
            record(5, r"C:\w\f.mp4", 900, 30.0),
        ];
        let edges = vec![
            edge(0, 1, Relation::Exact, 100.0),
            edge(0, 2, Relation::Similar, 95.0),
            edge(0, 3, Relation::Similar, 80.0),
            edge(4, 5, Relation::Similar, 70.0),
        ];
        Session::from_parts(videos, edges)
    }

    fn ids(g: &Group) -> Vec<u32> {
        g.members.iter().map(|m| m.video).collect()
    }

    #[test]
    fn groups_follow_threshold_without_rescan() {
        let s = sample_session();
        let g90 = s.groups(90.0, SortKey::Path);
        assert_eq!(g90.len(), 1);
        assert_eq!(g90[0].members[0].relation, MemberRelation::Reference);
        let mut m = ids(&g90[0]);
        m.sort();
        assert_eq!(m, [0, 1, 2]);

        let g75 = s.groups(75.0, SortKey::Path);
        assert_eq!(g75.len(), 1);
        assert_eq!(g75[0].members.len(), 4);

        let g50 = s.groups(50.0, SortKey::Path);
        assert_eq!(g50.len(), 2);
        // Exact edges count at any threshold.
        assert_eq!(s.groups(100.0, SortKey::Path).len(), 1);
    }

    #[test]
    fn sort_keys() {
        let s = sample_session();
        let space = s.groups(50.0, SortKey::Space);
        // Group a-d: 280 - 100 = 180; e-f: 1900 - 1000 = 900.
        assert_eq!(s.reclaimable_bytes(&space[0]), 900);
        assert_eq!(s.reclaimable_bytes(&space[1]), 180);
        let files = s.groups(50.0, SortKey::Files);
        assert_eq!(files[0].members.len(), 4);
        let by_match = s.groups(50.0, SortKey::Match);
        assert_eq!(by_match[0].members.len(), 2); // lowest similarity 70 first
        let by_path = s.groups(50.0, SortKey::Path);
        assert!(
            s.nodes[by_path[0].reference as usize]
                .path
                .starts_with(r"C:\v")
        );
    }

    #[test]
    fn autoselect_keeps_one_per_group() {
        let s = sample_session();
        let mut del = s.autoselect(50.0, KeepRule::LargestFile, None);
        del.sort();
        // Keeps the largest: 0 (tie with 1 goes to the lower index in member order) and 4.
        assert_eq!(del.len(), 4);
        assert!(del.contains(&2) && del.contains(&3) && del.contains(&5));
        assert!(!del.contains(&4));

        // Prefer a folder: the member inside C:\w\ keeps; in the other group none is
        // inside, so the reference keeps.
        let mut del = s.autoselect(50.0, KeepRule::PreferFolder, Some(Path::new(r"c:\W")));
        del.sort();
        let g = s.groups(50.0, SortKey::Path);
        let ref_v = g.iter().find(|g| g.members.len() == 4).unwrap().reference;
        assert!(!del.contains(&ref_v));
        assert!(!del.contains(&4));
        assert!(del.contains(&5));
        assert_eq!(del.len(), 4);
    }

    #[test]
    fn take_and_put_back_roundtrip() {
        let mut s = sample_session();
        let before = s.groups(50.0, SortKey::Path);
        let taken = s.take_videos(&[2, 3, 5, 5, 99]);
        assert_eq!(taken.len(), 3);
        assert!(!s.is_video_active(2));
        let mid = s.groups(50.0, SortKey::Path);
        assert_eq!(mid.len(), 1);
        assert_eq!(mid[0].members.len(), 2);
        // Taking again gives nothing.
        assert!(s.take_videos(&[2]).is_empty());
        s.put_back(taken);
        assert_eq!(s.groups(50.0, SortKey::Path), before);
    }

    #[test]
    #[ignore = "timing test; run with --release -- --ignored"]
    fn regroup_1000_videos_is_fast() {
        // 1,000 videos in clusters of 5 with random similarities, plus noise edges.
        let mut rng = 0x1234_5678_9abc_def0u64;
        let mut next = move || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };
        let n = 1000u32;
        let videos: Vec<_> = (0..n)
            .map(|i| {
                record(
                    i,
                    &format!(r"C:\videos\folder {}\clip {i}.mp4", i % 37),
                    1_000_000 + u64::from(i) * 7,
                    60.0 + f64::from(i / 5),
                )
            })
            .collect();
        let mut edges = Vec::new();
        for c in 0..n / 5 {
            for a in c * 5..c * 5 + 5 {
                for b in a + 1..c * 5 + 5 {
                    let sim = 50.0 + (next() % 500) as f32 / 10.0;
                    edges.push(edge(a, b, Relation::Similar, sim));
                }
            }
        }
        for _ in 0..20_000 {
            let a = (next() % u64::from(n)) as u32;
            let b = (next() % u64::from(n)) as u32;
            edges.push(edge(
                a,
                b,
                Relation::Similar,
                50.0 + (next() % 400) as f32 / 10.0,
            ));
        }
        let s = Session::from_parts(videos, edges);
        let t = std::time::Instant::now();
        let mut total = 0;
        for th in [90.0, 50.0, 75.0] {
            for sort in [
                SortKey::Space,
                SortKey::Files,
                SortKey::Match,
                SortKey::Path,
            ] {
                total += s.groups(th, sort).len();
            }
        }
        let per = t.elapsed().as_secs_f64() * 1000.0 / 12.0;
        println!("regroup of 1,000 videos: {per:.2} ms per call ({total} groups in all)");
        assert!(per <= 200.0, "{per} ms");
    }
}
