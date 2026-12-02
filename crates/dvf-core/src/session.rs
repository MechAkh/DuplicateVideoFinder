//! The result of a scan: regroup at any threshold with no decoding, auto-select, and the
//! bookkeeping of recycle and undo.

use dvf_logic::settings::SortKey;
use std::collections::HashSet;
use std::path::Path;

use dvf_logic::{
    KeepRule, KeeperKey, NodeKey, best_edges, build_groups, exact_copies, keeper_index,
    rereference, similarity,
};
use dvf_model::{Edge, Group, Relation, ScanError, VideoRecord};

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

    fn active_edges(&self) -> Vec<Edge> {
        self.edges
            .iter()
            .filter(|e| self.is_active(e.a) && self.is_active(e.b))
            .cloned()
            .collect()
    }

    /// The star groups at `threshold`, from the stored edges, over the active videos, with
    /// the star centre as the reference. [`Session::groups`] is what the UI shows.
    pub fn star_groups(&self, threshold: f32, sort: SortKey) -> Vec<Group> {
        let groups = build_groups(&self.nodes, &self.active_edges(), threshold);
        self.sorted(groups, sort)
    }

    /// The groups that the UI shows: the star groups at `threshold`, each with the keeper
    /// of `rule` as its reference ("Best", `members[0]`). The membership is that of
    /// [`Session::star_groups`]; the other members are measured against Best again
    /// (see [`dvf_logic::rereference`]): the best stored edge of the pair, else the visual
    /// similarity of the two fingerprints, else the values against the star centre.
    /// `folder` is used by [`KeepRule::PreferFolder`] only.
    pub fn groups(
        &self,
        threshold: f32,
        sort: SortKey,
        rule: KeepRule,
        folder: Option<&Path>,
    ) -> Vec<Group> {
        let edges = self.active_edges();
        let stars = build_groups(&self.nodes, &edges, threshold);
        let mut best = None;
        let visual = |a: u32, b: u32| {
            if !self.is_readable(a) || !self.is_readable(b) {
                return None;
            }
            similarity(
                &self.videos[a as usize].visual,
                &self.videos[b as usize].visual,
            )
        };
        let groups = stars
            .into_iter()
            .map(|g| {
                let keep = keeper_index(&self.keeper_keys(&g), rule, folder);
                if keep == 0 {
                    return g;
                }
                let best = best.get_or_insert_with(|| best_edges(&edges));
                rereference(&g, keep, &self.nodes, best, visual)
            })
            .collect();
        self.sorted(groups, sort)
    }

    fn keeper_keys(&self, g: &Group) -> Vec<KeeperKey> {
        g.members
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
            .collect()
    }

    fn sorted(&self, mut groups: Vec<Group>, sort: SortKey) -> Vec<Group> {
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

    /// The sum of the member sizes minus the size of the reference (`members[0]`, Best).
    pub fn reclaimable_bytes(&self, g: &Group) -> u64 {
        let size = |id: u32| self.videos.get(id as usize).map_or(0, |v| v.file.size);
        let sum: u64 = g.members.iter().map(|m| size(m.video)).sum();
        sum - g.members.first().map_or(0, |m| size(m.video))
    }

    /// The ids to delete: every member except Best (`members[0]`) of each group under the
    /// same rule. `folder` is used by [`KeepRule::PreferFolder`] only.
    pub fn autoselect(&self, threshold: f32, rule: KeepRule, folder: Option<&Path>) -> Vec<u32> {
        self.groups(threshold, SortKey::Path, rule, folder)
            .iter()
            .flat_map(|g| g.members.iter().skip(1).map(|m| m.video))
            .collect()
    }

    /// The byte-identical copies to delete: in each group, every file of a byte-identical
    /// set except one (Best when it is in the set, else the set's keeper by `rule`). A file
    /// with no byte-identical partner in its group is never returned.
    pub fn select_exact(&self, threshold: f32, rule: KeepRule, folder: Option<&Path>) -> Vec<u32> {
        let exact: HashSet<(u32, u32)> = self
            .edges
            .iter()
            .filter(|e| e.relation == Relation::Exact && e.a != e.b)
            .map(|e| (e.a.min(e.b), e.a.max(e.b)))
            .collect();
        let mut out = Vec::new();
        for g in self.groups(threshold, SortKey::Path, rule, folder) {
            let ids: Vec<u32> = g.members.iter().map(|m| m.video).collect();
            out.extend(exact_copies(
                &ids,
                &self.keeper_keys(&g),
                rule,
                folder,
                |id| self.is_active(id),
                |a, b| exact.contains(&(a.min(b), a.max(b))),
            ));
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
        let g90 = s.star_groups(90.0, SortKey::Path);
        assert_eq!(g90.len(), 1);
        assert_eq!(g90[0].members[0].relation, MemberRelation::Reference);
        let mut m = ids(&g90[0]);
        m.sort();
        assert_eq!(m, [0, 1, 2]);

        let g75 = s.star_groups(75.0, SortKey::Path);
        assert_eq!(g75.len(), 1);
        assert_eq!(g75[0].members.len(), 4);

        let g50 = s.star_groups(50.0, SortKey::Path);
        assert_eq!(g50.len(), 2);
        // Exact edges count at any threshold.
        assert_eq!(s.star_groups(100.0, SortKey::Path).len(), 1);
    }

    #[test]
    fn sort_keys() {
        let s = sample_session();
        let space = s.star_groups(50.0, SortKey::Space);
        // Group a-d: 280 - 100 = 180; e-f: 1900 - 1000 = 900.
        assert_eq!(s.reclaimable_bytes(&space[0]), 900);
        assert_eq!(s.reclaimable_bytes(&space[1]), 180);
        let files = s.star_groups(50.0, SortKey::Files);
        assert_eq!(files[0].members.len(), 4);
        let by_match = s.star_groups(50.0, SortKey::Match);
        assert_eq!(by_match[0].members.len(), 2); // lowest similarity 70 first
        let by_path = s.star_groups(50.0, SortKey::Path);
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
        let g = s.star_groups(50.0, SortKey::Path);
        let ref_v = g.iter().find(|g| g.members.len() == 4).unwrap().reference;
        assert!(!del.contains(&ref_v));
        assert!(!del.contains(&4));
        assert!(del.contains(&5));
        assert_eq!(del.len(), 4);
    }

    fn with_fp(mut r: VideoRecord, bits: u64) -> VideoRecord {
        r.visual.samples = (0..SAMPLE_COUNT as u32)
            .map(|i| {
                Some(dvf_model::Sample {
                    t_ms: i * 1000,
                    dhash: bits,
                    phash: bits,
                    flat: false,
                })
            })
            .collect();
        r
    }

    #[test]
    fn best_follows_the_keep_rule() {
        let s = sample_session();
        let folder = Path::new(r"C:\w");
        for rule in KeepRule::ALL {
            let f = (rule == KeepRule::PreferFolder).then_some(folder);
            let stars = s.star_groups(50.0, SortKey::Path);
            let groups = s.groups(50.0, SortKey::Path, rule, f);
            assert_eq!(groups.len(), stars.len(), "{rule:?}");
            for (star, g) in stars.iter().zip(&groups) {
                let keep = keeper_index(&s.keeper_keys(star), rule, f);
                assert_eq!(g.reference, star.members[keep].video, "{rule:?}");
                assert_eq!(g.members[0].video, g.reference);
                assert_eq!(g.members[0].relation, MemberRelation::Reference);
                assert!(
                    g.members[1..]
                        .iter()
                        .all(|m| m.relation != MemberRelation::Reference)
                );
                let mut a = ids(star);
                let mut b = ids(g);
                a.sort_unstable();
                b.sort_unstable();
                assert_eq!(a, b, "{rule:?}: same membership");
                let sum: u64 = g
                    .members
                    .iter()
                    .map(|m| s.videos[m.video as usize].file.size)
                    .sum();
                assert_eq!(
                    s.reclaimable_bytes(g),
                    sum - s.videos[g.reference as usize].file.size
                );
            }
            // Auto-select = every member except Best, under the same rule.
            let want: Vec<u32> = groups
                .iter()
                .flat_map(|g| g.members[1..].iter().map(|m| m.video))
                .collect();
            assert_eq!(s.autoselect(50.0, rule, f), want, "{rule:?}");
        }
        // Smallest file: d (30 B) becomes Best of the a–d group.
        let g = s.groups(50.0, SortKey::Path, KeepRule::SmallestFile, None);
        let g = g.iter().find(|g| g.members.len() == 4).unwrap();
        assert_eq!(g.reference, 3);
        assert_eq!(s.reclaimable_bytes(g), 250);
    }

    #[test]
    fn rereference_uses_edges_then_fingerprints() {
        let videos = vec![
            with_fp(record(0, r"C:\v\a.mp4", 100, 60.0), 0),
            with_fp(record(1, r"C:\v\b.mp4", 100, 60.0), 0xFF),
            record(2, r"C:\v\c.mp4", 50, 60.0), // no fingerprint
            with_fp(record(3, r"C:\v\d.mp4", 30, 60.0), 0),
        ];
        let edges = vec![
            edge(0, 1, Relation::Exact, 100.0),
            edge(0, 2, Relation::Similar, 95.0),
            edge(0, 3, Relation::Similar, 80.0),
        ];
        let s = Session::from_parts(videos, edges);
        let g = s.groups(50.0, SortKey::Path, KeepRule::SmallestFile, None);
        assert_eq!(g.len(), 1);
        let got: Vec<(u32, MemberRelation, f32)> = g[0]
            .members
            .iter()
            .map(|m| (m.video, m.relation, m.similarity))
            .collect();
        let fp13 = similarity(&s.videos[1].visual, &s.videos[3].visual).unwrap();
        assert_eq!(fp13, 87.5);
        assert_eq!(
            got,
            vec![
                (3, MemberRelation::Reference, 100.0),
                (2, MemberRelation::Similar, 95.0), // no edge, no fingerprint: old values
                (1, MemberRelation::Similar, 87.5), // the fingerprints
                (0, MemberRelation::Similar, 80.0), // the stored edge
            ]
        );
        // An unreadable file has no fingerprint to compare.
        let mut s = s;
        s.set_unreadable(&[1]);
        let g = s.groups(50.0, SortKey::Path, KeepRule::SmallestFile, None);
        let m1 = g[0].members.iter().find(|m| m.video == 1).unwrap();
        assert_eq!((m1.relation, m1.similarity), (MemberRelation::Exact, 100.0));
    }

    #[test]
    fn select_exact_keeps_one_per_identical_set() {
        // a=b=c identical, d similar; e=f identical, g similar to e.
        let videos = vec![
            record(0, r"C:\v\a.mp4", 100, 60.0),
            record(1, r"C:\v\b.mp4", 100, 60.0),
            record(2, r"C:\v\c.mp4", 100, 60.0),
            record(3, r"C:\v\d.mp4", 30, 60.0),
            record(4, r"C:\w\e.mp4", 500, 30.0),
            record(5, r"C:\w\f.mp4", 500, 30.0),
            record(6, r"C:\w\g.mp4", 900, 30.0),
        ];
        let edges = vec![
            edge(0, 1, Relation::Exact, 100.0),
            edge(0, 2, Relation::Exact, 100.0),
            edge(1, 2, Relation::Exact, 100.0),
            edge(0, 3, Relation::Similar, 90.0),
            edge(4, 5, Relation::Exact, 100.0),
            edge(4, 6, Relation::Similar, 92.0),
            edge(5, 6, Relation::Similar, 92.0),
        ];
        let mut s = Session::from_parts(videos, edges);
        let sorted = |mut v: Vec<u32>| {
            v.sort_unstable();
            v
        };
        // Largest file: Best a is in its set; Best g is outside e=f, which keeps e.
        assert_eq!(
            sorted(s.select_exact(60.0, KeepRule::LargestFile, None)),
            [1, 2, 5]
        );
        // Smallest file: Best d is outside a=b=c. Against d, b and c keep their exact
        // relation (no edge, no fingerprint) and sort before a, so the set keeps b (all the
        // same size: the first in member order). Best e is in e=f.
        assert_eq!(
            sorted(s.select_exact(60.0, KeepRule::SmallestFile, None)),
            [0, 2, 5]
        );
        // Prefer a folder: the set keeps its member inside the folder.
        let f = Path::new(r"C:\v");
        let g = s.groups(60.0, SortKey::Path, KeepRule::PreferFolder, Some(f));
        assert!(g.iter().any(|g| g.reference == 0));
        // Inactive members: with b recycled, a=c keeps a; with f recycled, e has no partner.
        s.take_videos(&[1, 5]);
        assert_eq!(s.select_exact(60.0, KeepRule::LargestFile, None), [2]);
        s.take_videos(&[2]);
        assert!(s.select_exact(60.0, KeepRule::LargestFile, None).is_empty());
    }

    #[test]
    fn take_and_put_back_roundtrip() {
        let mut s = sample_session();
        let before = s.star_groups(50.0, SortKey::Path);
        let taken = s.take_videos(&[2, 3, 5, 5, 99]);
        assert_eq!(taken.len(), 3);
        assert!(!s.is_video_active(2));
        let mid = s.star_groups(50.0, SortKey::Path);
        assert_eq!(mid.len(), 1);
        assert_eq!(mid[0].members.len(), 2);
        // Taking again gives nothing.
        assert!(s.take_videos(&[2]).is_empty());
        s.put_back(taken);
        assert_eq!(s.star_groups(50.0, SortKey::Path), before);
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
                total += s.groups(th, sort, KeepRule::LargestFile, None).len();
            }
        }
        let per = t.elapsed().as_secs_f64() * 1000.0 / 12.0;
        println!("regroup of 1,000 videos: {per:.2} ms per call ({total} groups in all)");
        assert!(per <= 200.0, "{per} ms");
    }
}
