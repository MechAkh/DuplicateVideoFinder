//! Star groups from the match edges (spec §6.7).

use std::cmp::Ordering;
use std::collections::HashMap;

use dvf_model::{CutInfo, Edge, Group, Member, MemberRelation, Relation};

/// The facts that pick a group's reference. The node index is the video id.
#[derive(Clone, Debug, PartialEq)]
pub struct NodeKey {
    pub duration: f64,
    pub pixels: u64,
    pub bit_rate: u64,
    pub size: u64,
    pub path: String,
}

/// `Ordering::Greater` when node a is the better reference: the longest duration, then the
/// most pixels, the highest bit rate, the largest size, the smallest path, the lowest id.
fn reference_order(nodes: &[NodeKey], a: u32, b: u32) -> Ordering {
    let (x, y) = (&nodes[a as usize], &nodes[b as usize]);
    x.duration
        .total_cmp(&y.duration)
        .then(x.pixels.cmp(&y.pixels))
        .then(x.bit_rate.cmp(&y.bit_rate))
        .then(x.size.cmp(&y.size))
        .then_with(|| y.path.cmp(&x.path))
        .then(b.cmp(&a))
}

fn relation_rank(r: Relation) -> u8 {
    match r {
        Relation::Exact => 3,
        Relation::Similar => 2,
        Relation::Cut => 1,
    }
}

fn cut_order(a: &Option<CutInfo>, b: &Option<CutInfo>) -> Ordering {
    match (a, b) {
        (None, None) => Ordering::Equal,
        (Some(_), None) => Ordering::Greater,
        (None, Some(_)) => Ordering::Less,
        (Some(x), Some(y)) => x
            .coverage
            .total_cmp(&y.coverage)
            .then(x.overlap_secs.total_cmp(&y.overlap_secs))
            .then(y.offset_secs.total_cmp(&x.offset_secs))
            .then(y.shorter.cmp(&x.shorter)),
    }
}

/// `Ordering::Greater` when edge a describes the pair better: Exact, then Similar, then Cut,
/// then the higher similarity. The cut details only break full ties, so the result never
/// depends on the edge order.
fn edge_order(a: &Edge, b: &Edge) -> Ordering {
    relation_rank(a.relation)
        .cmp(&relation_rank(b.relation))
        .then(a.similarity.total_cmp(&b.similarity))
        .then_with(|| cut_order(&a.cut, &b.cut))
}

fn find(parent: &mut [u32], mut x: u32) -> u32 {
    while parent[x as usize] != x {
        let p = parent[x as usize];
        parent[x as usize] = parent[p as usize];
        x = p;
    }
    x
}

/// Builds the star groups. An edge counts when it is Exact or its similarity is at least
/// `threshold`; edges with `a == b` or an id outside `nodes` are ignored.
///
/// Each group is its reference (`members[0]`) plus every remaining node with a counting edge
/// to that reference, ordered by similarity descending, then path. Nodes in no group are not
/// output. The groups are ordered by the reference's path.
pub fn build_groups(nodes: &[NodeKey], edges: &[Edge], threshold: f32) -> Vec<Group> {
    let n = nodes.len();

    // The best counting edge of each pair.
    let mut best: HashMap<(u32, u32), &Edge> = HashMap::new();
    for e in edges {
        if e.a == e.b || e.a as usize >= n || e.b as usize >= n {
            continue;
        }
        // A NaN similarity never counts.
        let counts = e.relation == Relation::Exact || e.similarity >= threshold;
        if !counts {
            continue;
        }
        let key = (e.a.min(e.b), e.a.max(e.b));
        best.entry(key)
            .and_modify(|cur| {
                if edge_order(e, cur) == Ordering::Greater {
                    *cur = e;
                }
            })
            .or_insert(e);
    }

    let mut parent: Vec<u32> = (0..n as u32).collect();
    let mut neighbours: Vec<Vec<u32>> = vec![Vec::new(); n];
    for &(a, b) in best.keys() {
        neighbours[a as usize].push(b);
        neighbours[b as usize].push(a);
        let (ra, rb) = (find(&mut parent, a), find(&mut parent, b));
        if ra != rb {
            parent[ra.max(rb) as usize] = ra.min(rb);
        }
    }

    let mut components: HashMap<u32, Vec<u32>> = HashMap::new();
    for v in 0..n as u32 {
        if !neighbours[v as usize].is_empty() {
            let r = find(&mut parent, v);
            components.entry(r).or_default().push(v);
        }
    }

    let mut alive = vec![true; n];
    let mut groups = Vec::new();
    for mut comp in components.into_values() {
        // The best reference first; the next reference is always the first node still alive.
        comp.sort_unstable_by(|&a, &b| reference_order(nodes, b, a));
        let mut remaining = comp.len();
        for &r in &comp {
            if remaining < 2 {
                break;
            }
            if !alive[r as usize] {
                continue;
            }
            alive[r as usize] = false;
            remaining -= 1;
            let mut members: Vec<Member> = Vec::new();
            for &m in &neighbours[r as usize] {
                if !alive[m as usize] {
                    continue;
                }
                alive[m as usize] = false;
                remaining -= 1;
                let e = best[&(r.min(m), r.max(m))];
                let relation = match e.relation {
                    Relation::Exact => MemberRelation::Exact,
                    Relation::Similar => MemberRelation::Similar,
                    Relation::Cut => MemberRelation::Cut,
                };
                members.push(Member {
                    video: m,
                    relation,
                    similarity: e.similarity,
                    cut: if e.relation == Relation::Cut {
                        e.cut.clone()
                    } else {
                        None
                    },
                });
            }
            if members.is_empty() {
                // No counting edge to any remaining node: drop the reference as a single.
                continue;
            }
            members.sort_unstable_by(|x, y| {
                y.similarity
                    .total_cmp(&x.similarity)
                    .then_with(|| {
                        nodes[x.video as usize]
                            .path
                            .cmp(&nodes[y.video as usize].path)
                    })
                    .then(x.video.cmp(&y.video))
            });
            members.insert(
                0,
                Member {
                    video: r,
                    relation: MemberRelation::Reference,
                    similarity: 100.0,
                    cut: None,
                },
            );
            groups.push(Group {
                reference: r,
                members,
            });
        }
    }

    groups.sort_unstable_by(|x, y| {
        nodes[x.reference as usize]
            .path
            .cmp(&nodes[y.reference as usize].path)
            .then(x.reference.cmp(&y.reference))
    });
    groups
}

/// The best edge of each pair (by the same order as [`build_groups`]), whatever its
/// similarity. The key is (smaller id, larger id); edges with `a == b` are ignored.
pub fn best_edges(edges: &[Edge]) -> HashMap<(u32, u32), &Edge> {
    let mut best: HashMap<(u32, u32), &Edge> = HashMap::new();
    for e in edges {
        if e.a == e.b {
            continue;
        }
        let key = (e.a.min(e.b), e.a.max(e.b));
        best.entry(key)
            .and_modify(|cur| {
                if edge_order(e, cur) == Ordering::Greater {
                    *cur = e;
                }
            })
            .or_insert(e);
    }
    best
}

/// The group with member `keeper` as its reference ("Best"). The membership does not change.
///
/// Every other member m is measured against the new reference b again:
/// - the best stored edge between b and m (`best`, from [`best_edges`]), whatever its
///   similarity, gives the relation, the similarity and the cut info;
/// - with no stored edge, `visual(b, m)` (the scan's visual similarity) gives a "similar"
///   member with that value, also below the threshold;
/// - when neither is known, the member keeps what it had against the old reference.
///
/// The order: the reference, then similarity descending, then path, then id. With
/// `keeper == 0` (or out of range) the group is returned unchanged.
pub fn rereference(
    g: &Group,
    keeper: usize,
    nodes: &[NodeKey],
    best: &HashMap<(u32, u32), &Edge>,
    visual: impl Fn(u32, u32) -> Option<f32>,
) -> Group {
    if keeper == 0 || keeper >= g.members.len() {
        return g.clone();
    }
    let b = g.members[keeper].video;
    let mut members: Vec<Member> = g
        .members
        .iter()
        .enumerate()
        .filter(|&(i, _)| i != keeper)
        .map(|(_, m)| {
            if let Some(e) = best.get(&(b.min(m.video), b.max(m.video))) {
                Member {
                    video: m.video,
                    relation: match e.relation {
                        Relation::Exact => MemberRelation::Exact,
                        Relation::Similar => MemberRelation::Similar,
                        Relation::Cut => MemberRelation::Cut,
                    },
                    similarity: e.similarity,
                    cut: if e.relation == Relation::Cut {
                        e.cut.clone()
                    } else {
                        None
                    },
                }
            } else if let Some(s) = visual(b, m.video) {
                Member {
                    video: m.video,
                    relation: MemberRelation::Similar,
                    similarity: s,
                    cut: None,
                }
            } else if m.relation == MemberRelation::Reference {
                // Cannot happen: the edge to the old reference always exists. Keep it honest.
                Member {
                    relation: MemberRelation::Similar,
                    ..m.clone()
                }
            } else {
                m.clone()
            }
        })
        .collect();
    members.sort_unstable_by(|x, y| {
        y.similarity
            .total_cmp(&x.similarity)
            .then_with(|| {
                nodes[x.video as usize]
                    .path
                    .cmp(&nodes[y.video as usize].path)
            })
            .then(x.video.cmp(&y.video))
    });
    members.insert(
        0,
        Member {
            video: b,
            relation: MemberRelation::Reference,
            similarity: 100.0,
            cut: None,
        },
    );
    Group {
        reference: b,
        members,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_rng::Rng;
    use std::collections::HashSet;

    fn node(duration: f64, path: &str) -> NodeKey {
        NodeKey {
            duration,
            pixels: 1920 * 1080,
            bit_rate: 4_000_000,
            size: 1_000_000,
            path: path.to_string(),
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

    fn ids(g: &Group) -> Vec<u32> {
        g.members.iter().map(|m| m.video).collect()
    }

    #[test]
    fn star_groups_never_show_member_below_threshold() {
        // A–B 92, B–C 92, A–C 80 at threshold 90.
        let edges = vec![
            edge(0, 1, Relation::Similar, 92.0),
            edge(1, 2, Relation::Similar, 92.0),
            edge(0, 2, Relation::Similar, 80.0),
        ];
        // A is the longest: {A, B}, C left alone.
        let nodes = vec![node(100.0, "a"), node(90.0, "b"), node(80.0, "c")];
        let g = build_groups(&nodes, &edges, 90.0);
        assert_eq!(g.len(), 1);
        assert_eq!(ids(&g[0]), vec![0, 1]);
        // B is the longest: {B, A, C}.
        let nodes = vec![node(90.0, "a"), node(100.0, "b"), node(80.0, "c")];
        let g = build_groups(&nodes, &edges, 90.0);
        assert_eq!(g.len(), 1);
        assert_eq!(g[0].reference, 1);
        assert_eq!(ids(&g[0]), vec![1, 0, 2]);
        assert!(g[0].members[1..].iter().all(|m| m.similarity >= 90.0));

        // The property over random graphs.
        let mut rng = Rng::new(0x5EED);
        for round in 0..300 {
            let n = 2 + rng.below(40) as usize;
            let nodes: Vec<NodeKey> = (0..n)
                .map(|i| NodeKey {
                    duration: (rng.below(5) * 10) as f64,
                    pixels: rng.below(3),
                    bit_rate: rng.below(3),
                    size: rng.below(3),
                    path: format!("p{:03}", (i * 7919) % 1000),
                })
                .collect();
            let m = rng.below((n * 3) as u64) as usize;
            let edges: Vec<Edge> = (0..m)
                .map(|_| {
                    let relation = match rng.below(4) {
                        0 => Relation::Exact,
                        1 => Relation::Cut,
                        _ => Relation::Similar,
                    };
                    edge(
                        rng.below(n as u64 + 1) as u32, // sometimes out of range
                        rng.below(n as u64) as u32,
                        relation,
                        (400 + rng.below(601)) as f32 / 10.0,
                    )
                })
                .collect();
            let threshold = (50 + rng.below(51)) as f32;
            let groups = build_groups(&nodes, &edges, threshold);

            let counts = |e: &Edge| e.relation == Relation::Exact || e.similarity >= threshold;
            let mut seen = HashSet::new();
            let references: HashSet<u32> = groups.iter().map(|g| g.reference).collect();
            for g in &groups {
                assert!(g.members.len() >= 2, "round {round}");
                assert_eq!(g.members[0].video, g.reference);
                assert_eq!(g.members[0].relation, MemberRelation::Reference);
                for mem in &g.members {
                    assert!(seen.insert(mem.video), "round {round}: node in two groups");
                }
                for mem in &g.members[1..] {
                    let pair: Vec<&Edge> = edges
                        .iter()
                        .filter(|e| {
                            (e.a, e.b) == (g.reference, mem.video)
                                || (e.b, e.a) == (g.reference, mem.video)
                        })
                        .filter(|e| counts(e))
                        .collect();
                    assert!(
                        !pair.is_empty(),
                        "round {round}: member without a counting edge"
                    );
                    assert!(
                        mem.relation == MemberRelation::Exact || mem.similarity >= threshold,
                        "round {round}: member below the threshold"
                    );
                    let top = pair
                        .iter()
                        .map(|e| relation_rank(e.relation))
                        .max()
                        .unwrap();
                    let rank = match mem.relation {
                        MemberRelation::Exact => 3,
                        MemberRelation::Similar => 2,
                        MemberRelation::Cut => 1,
                        MemberRelation::Reference => 0,
                    };
                    assert_eq!(rank, top, "round {round}: precedence");
                }
            }
            // A node left out has no counting edge to any reference.
            for e in edges
                .iter()
                .filter(|e| counts(e) && e.a != e.b && (e.a as usize) < n)
            {
                for (x, y) in [(e.a, e.b), (e.b, e.a)] {
                    if references.contains(&x) {
                        assert!(seen.contains(&y), "round {round}: node {y} left out");
                    }
                }
            }
        }
    }

    #[test]
    fn exact_edge_ignores_threshold() {
        let nodes = vec![node(10.0, "a"), node(10.0, "b"), node(10.0, "c")];
        let edges = vec![
            edge(0, 1, Relation::Exact, 40.0),
            edge(0, 2, Relation::Similar, 94.9),
        ];
        let g = build_groups(&nodes, &edges, 95.0);
        assert_eq!(g.len(), 1);
        assert_eq!(ids(&g[0]), vec![0, 1]);
        assert_eq!(g[0].members[1].relation, MemberRelation::Exact);
        // Self edges and out-of-range ids are ignored.
        let bad = vec![
            edge(0, 0, Relation::Exact, 100.0),
            edge(1, 7, Relation::Exact, 100.0),
        ];
        assert!(build_groups(&nodes, &bad, 50.0).is_empty());
    }

    #[test]
    fn cut_member_relation_and_info_kept() {
        let nodes = vec![node(600.0, "long"), node(500.0, "cut"), node(600.0, "x")];
        let info = CutInfo {
            shorter: 1,
            offset_secs: 18.0,
            overlap_secs: 481.0,
            coverage: 0.97,
        };
        let mut cut = edge(1, 0, Relation::Cut, 93.0);
        cut.cut = Some(info.clone());
        // Pair 0–2 has a Cut edge with a higher similarity and a Similar edge: Similar wins.
        let mut cut2 = edge(0, 2, Relation::Cut, 99.0);
        cut2.cut = Some(info.clone());
        let edges = vec![cut, cut2, edge(2, 0, Relation::Similar, 91.0)];
        let g = build_groups(&nodes, &edges, 90.0);
        assert_eq!(g.len(), 1);
        // The reference: equal duration and pixels, so the smaller path "long" (id 0).
        assert_eq!(g[0].reference, 0);
        let m1 = g[0].members.iter().find(|m| m.video == 1).unwrap();
        assert_eq!(m1.relation, MemberRelation::Cut);
        assert_eq!(m1.similarity, 93.0);
        assert_eq!(m1.cut, Some(info));
        let m2 = g[0].members.iter().find(|m| m.video == 2).unwrap();
        assert_eq!(m2.relation, MemberRelation::Similar);
        assert_eq!(m2.similarity, 91.0);
        assert_eq!(m2.cut, None);
        // Similarity descending inside the group.
        assert_eq!(ids(&g[0]), vec![0, 1, 2]);
        // A Similar edge below the threshold falls back to the counting Cut edge.
        let g = build_groups(&nodes, &edges, 95.0);
        let m2 = g[0].members.iter().find(|m| m.video == 2).unwrap();
        assert_eq!(m2.relation, MemberRelation::Cut);
        assert_eq!(m2.similarity, 99.0);
    }

    #[test]
    fn group_order_is_deterministic() {
        let mut rng = Rng::new(99);
        let n = 60;
        let nodes: Vec<NodeKey> = (0..n)
            .map(|i| node((rng.below(4) * 100) as f64, &format!("f{}", (i * 37) % n)))
            .collect();
        let mut edges: Vec<Edge> = (0..300)
            .map(|_| {
                let relation =
                    [Relation::Exact, Relation::Similar, Relation::Cut][rng.below(3) as usize];
                let mut e = edge(
                    rng.below(n as u64) as u32,
                    rng.below(n as u64) as u32,
                    relation,
                    (85 + rng.below(16)) as f32,
                );
                if relation == Relation::Cut {
                    e.cut = Some(CutInfo {
                        shorter: e.a,
                        offset_secs: rng.below(100) as f64,
                        overlap_secs: 60.0,
                        coverage: 0.9,
                    });
                }
                e
            })
            .collect();
        let first = build_groups(&nodes, &edges, 90.0);
        assert!(!first.is_empty());
        let refs: Vec<&str> = first
            .iter()
            .map(|g| nodes[g.reference as usize].path.as_str())
            .collect();
        assert!(refs.windows(2).all(|w| w[0] <= w[1]));
        for _ in 0..20 {
            rng.shuffle(&mut edges);
            for e in edges.iter_mut() {
                if rng.below(2) == 0 {
                    std::mem::swap(&mut e.a, &mut e.b);
                }
            }
            assert_eq!(build_groups(&nodes, &edges, 90.0), first);
        }
    }

    #[test]
    fn single_reference_is_dropped_and_rest_continues() {
        // 0 is the best reference but its only edge is to 1; once {0,1} is taken,
        // 2 is the best of the rest but has no edge to 3 or 4 left: 2 is dropped,
        // and 3 becomes the reference of {3, 4}.
        let nodes = vec![
            node(100.0, "a"),
            node(10.0, "b"),
            node(90.0, "c"),
            node(80.0, "d"),
            node(70.0, "e"),
        ];
        let edges = vec![
            edge(0, 1, Relation::Similar, 95.0),
            edge(1, 2, Relation::Similar, 95.0),
            edge(2, 0, Relation::Similar, 60.0),
            edge(3, 4, Relation::Similar, 95.0),
            edge(1, 3, Relation::Similar, 95.0),
        ];
        let g = build_groups(&nodes, &edges, 90.0);
        assert_eq!(g.len(), 2);
        assert_eq!(ids(&g[0]), vec![0, 1]);
        assert_eq!(ids(&g[1]), vec![3, 4]);
    }

    #[test]
    #[ignore = "timing; run with --release -- --ignored"]
    fn build_groups_1000_nodes_20000_edges_is_fast() {
        let mut rng = Rng::new(2026);
        let nodes: Vec<NodeKey> = (0..1000)
            .map(|i| node(rng.unit() * 7200.0, &format!("C:\\v\\{i:05}.mp4")))
            .collect();
        let edges: Vec<Edge> = (0..20_000)
            .map(|_| {
                edge(
                    rng.below(1000) as u32,
                    rng.below(1000) as u32,
                    Relation::Similar,
                    (500 + rng.below(501)) as f32 / 10.0,
                )
            })
            .collect();
        let start = std::time::Instant::now();
        let g = build_groups(&nodes, &edges, 90.0);
        let elapsed = start.elapsed();
        println!("build_groups: {} groups in {:?}", g.len(), elapsed);
        assert!(!g.is_empty());
        assert!(elapsed.as_millis() < 50, "took {elapsed:?}");
    }

    fn cut(shorter: u32, coverage: f64) -> Option<CutInfo> {
        Some(CutInfo {
            shorter,
            offset_secs: 12.0,
            overlap_secs: 60.0,
            coverage,
        })
    }

    /// Centre 0 with members 2 (exact), 1, 5, 3 (cut), 4; then the edges of member 1.
    fn reref_fixture() -> (Vec<NodeKey>, Vec<Edge>) {
        let nodes = vec![
            node(100.0, "a"),
            node(90.0, "b"),
            node(90.0, "c"),
            node(90.0, "d"),
            node(90.0, "e"),
            node(90.0, "f"),
        ];
        let mut c03 = edge(0, 3, Relation::Cut, 92.0);
        c03.cut = cut(3, 0.5);
        let mut c13 = edge(3, 1, Relation::Cut, 88.0);
        c13.cut = cut(1, 0.75);
        let edges = vec![
            edge(0, 1, Relation::Similar, 95.0),
            edge(0, 2, Relation::Exact, 100.0),
            c03,
            edge(0, 4, Relation::Similar, 91.0),
            edge(0, 5, Relation::Similar, 93.0),
            // Pair 1–2: a weaker similar edge below the threshold and a better one.
            edge(2, 1, Relation::Similar, 55.0),
            edge(1, 2, Relation::Similar, 70.0),
            c13,
            // No edge 1–4 (the visual fallback) and none 1–5 (the old values).
        ];
        (nodes, edges)
    }

    #[test]
    fn rereference_measures_against_the_new_best() {
        let (nodes, edges) = reref_fixture();
        let g = build_groups(&nodes, &edges, 90.0);
        assert_eq!(g.len(), 1);
        assert_eq!(ids(&g[0]), vec![0, 2, 1, 5, 3, 4]);
        let best = best_edges(&edges);
        let visual = |a: u32, b: u32| ((a.min(b), a.max(b)) == (1, 4)).then_some(42.0);

        // Keeper at index 0: unchanged.
        assert_eq!(rereference(&g[0], 0, &nodes, &best, visual), g[0]);

        let keeper = g[0].members.iter().position(|m| m.video == 1).unwrap();
        let r = rereference(&g[0], keeper, &nodes, &best, visual);
        assert_eq!(r.reference, 1);
        let got: Vec<(u32, MemberRelation, f32)> = r
            .members
            .iter()
            .map(|m| (m.video, m.relation, m.similarity))
            .collect();
        assert_eq!(
            got,
            vec![
                (1, MemberRelation::Reference, 100.0),
                (0, MemberRelation::Similar, 95.0),
                (5, MemberRelation::Similar, 93.0), // no edge, no fingerprint: old values
                (3, MemberRelation::Cut, 88.0),
                (2, MemberRelation::Similar, 70.0), // the best edge, below the threshold
                (4, MemberRelation::Similar, 42.0), // the visual fallback
            ]
        );
        assert!(r.members[0].cut.is_none());
        // The cut info comes from the 1–3 edge, not from the old 0–3 edge.
        assert_eq!(r.members[3].cut, cut(1, 0.75));
        assert!(
            r.members
                .iter()
                .filter(|m| m.video != 3)
                .all(|m| m.cut.is_none())
        );
        // Same membership.
        let mut a = ids(&g[0]);
        let mut b = ids(&r);
        a.sort_unstable();
        b.sort_unstable();
        assert_eq!(a, b);
    }

    #[test]
    fn rereference_old_values_keep_cut_info() {
        // Keeper 1 has no edge and no fingerprint pair with 3: 3 keeps its cut against 0.
        let (nodes, mut edges) = reref_fixture();
        edges.retain(|e| !(e.a.min(e.b) == 1 && e.a.max(e.b) == 3));
        let g = build_groups(&nodes, &edges, 90.0);
        let keeper = g[0].members.iter().position(|m| m.video == 1).unwrap();
        let r = rereference(&g[0], keeper, &nodes, &best_edges(&edges), |_, _| None);
        let m3 = r.members.iter().find(|m| m.video == 3).unwrap();
        assert_eq!(m3.relation, MemberRelation::Cut);
        assert_eq!(m3.similarity, 92.0);
        assert_eq!(m3.cut, cut(3, 0.5));
        // An exact pair stays exact against the new Best.
        let keeper = g[0].members.iter().position(|m| m.video == 2).unwrap();
        let r = rereference(&g[0], keeper, &nodes, &best_edges(&edges), |_, _| None);
        assert_eq!(r.members[0].video, 2);
        assert_eq!(r.members[1].video, 0);
        assert_eq!(r.members[1].relation, MemberRelation::Exact);
    }

    #[test]
    fn best_edges_prefers_exact_then_similar() {
        let edges = vec![
            edge(0, 1, Relation::Cut, 99.0),
            edge(1, 0, Relation::Similar, 80.0),
            edge(0, 1, Relation::Similar, 85.0),
            edge(2, 3, Relation::Similar, 99.0),
            edge(3, 2, Relation::Exact, 100.0),
            edge(4, 4, Relation::Exact, 100.0),
        ];
        let b = best_edges(&edges);
        assert_eq!(b.len(), 2);
        assert_eq!(b[&(0, 1)].relation, Relation::Similar);
        assert_eq!(b[&(0, 1)].similarity, 85.0);
        assert_eq!(b[&(2, 3)].relation, Relation::Exact);
    }
}
