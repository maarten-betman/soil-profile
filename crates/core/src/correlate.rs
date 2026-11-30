//! Correlating layers between two neighbouring soundings, for drawing a
//! connected cross-section.
//!
//! The two layer stacks are aligned top to bottom with dynamic programming
//! (the same idea as sequence alignment). Layers may be
//!
//! - matched one to one, when their soil type is similar and they sit at a
//!   similar level;
//! - joined several to one, when one sounding splits what the other shows
//!   as a single layer (for instance clay / thin sand lens / clay against
//!   one clay layer);
//! - left unmatched, in which case the layer pinches out towards the
//!   other sounding.
//!
//! The result is a geometric interpretation, not a measurement: nothing is
//! known about the ground between two soundings.

/// A layer as seen by the correlation: position measured downwards (depth,
/// or depth minus ground level so that stacks share a datum) and its mean
/// soil behaviour type index.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Span {
    pub top: f64,
    pub bottom: f64,
    pub ic: f64,
}

impl Span {
    fn thickness(&self) -> f64 {
        (self.bottom - self.top).max(0.0)
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Params {
    /// Layers whose Ic differs by more than this are never connected.
    pub max_ic_diff: f64,
    /// Cost per unit of Ic difference between connected layers.
    pub ic_weight: f64,
    /// Cost per metre of vertical separation between connected layers
    /// (zero while they overlap in level).
    pub level_weight: f64,
    /// Cost of letting a layer pinch out: fixed part and part per metre
    /// of thickness.
    pub gap_base: f64,
    pub gap_per_m: f64,
    /// Extra cost each time a layer is joined to an already connected one.
    pub split_penalty: f64,
}

impl Default for Params {
    fn default() -> Self {
        Params {
            max_ic_diff: 0.6,
            ic_weight: 1.0,
            level_weight: 0.15,
            gap_base: 0.5,
            gap_per_m: 0.15,
            split_penalty: 0.2,
        }
    }
}

/// One strip of the connection between two soundings, top to bottom.
/// `a`/`b` are layer indices; `None` on one side means the layer on the
/// other side pinches out there (the interval on that side has zero
/// height). Consecutive bands share their edges on both sides.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Band {
    pub a: Option<usize>,
    pub b: Option<usize>,
    pub a_top: f64,
    pub a_bottom: f64,
    pub b_top: f64,
    pub b_bottom: f64,
}

#[derive(Clone, Copy, PartialEq)]
enum Move {
    Start,
    Match,
    GapA,
    GapB,
    /// A's layer joins the B layer consumed last.
    JoinA,
    /// B's layer joins the A layer consumed last.
    JoinB,
}

fn match_cost(a: &Span, b: &Span, p: &Params) -> f64 {
    let d_ic = (a.ic - b.ic).abs();
    if d_ic > p.max_ic_diff {
        return f64::INFINITY;
    }
    let separation = (a.top.max(b.top) - a.bottom.min(b.bottom)).max(0.0);
    p.ic_weight * d_ic + p.level_weight * separation
}

fn gap_cost(s: &Span, p: &Params) -> f64 {
    p.gap_base + p.gap_per_m * s.thickness()
}

/// Align two layer stacks. Returns (index in `a`, index in `b`) pairs from
/// top to bottom; a `None` marks a layer without a partner. A layer can
/// appear in several pairs when it is joined to more than one partner.
pub fn align(a: &[Span], b: &[Span], p: &Params) -> Vec<(Option<usize>, Option<usize>)> {
    let (n, m) = (a.len(), b.len());
    let mut cost = vec![vec![f64::INFINITY; m + 1]; n + 1];
    let mut from = vec![vec![Move::Start; m + 1]; n + 1];
    cost[0][0] = 0.0;
    for i in 0..=n {
        for j in 0..=m {
            let mut best = (cost[i][j], from[i][j]);
            let mut consider = |c: f64, mv: Move| {
                if c < best.0 {
                    best = (c, mv);
                }
            };
            if i > 0 {
                consider(cost[i - 1][j] + gap_cost(&a[i - 1], p), Move::GapA);
            }
            if j > 0 {
                consider(cost[i][j - 1] + gap_cost(&b[j - 1], p), Move::GapB);
            }
            if i > 0 && j > 0 {
                let mc = match_cost(&a[i - 1], &b[j - 1], p);
                consider(cost[i - 1][j - 1] + mc, Move::Match);
                consider(cost[i - 1][j] + mc + p.split_penalty, Move::JoinA);
                consider(cost[i][j - 1] + mc + p.split_penalty, Move::JoinB);
            }
            (cost[i][j], from[i][j]) = best;
        }
    }

    let mut links = Vec::new();
    let (mut i, mut j) = (n, m);
    while i > 0 || j > 0 {
        match from[i][j] {
            Move::Match => {
                links.push((Some(i - 1), Some(j - 1)));
                i -= 1;
                j -= 1;
            }
            Move::JoinA => {
                links.push((Some(i - 1), Some(j - 1)));
                i -= 1;
            }
            Move::JoinB => {
                links.push((Some(i - 1), Some(j - 1)));
                j -= 1;
            }
            Move::GapA => {
                links.push((Some(i - 1), None));
                i -= 1;
            }
            Move::GapB => {
                links.push((None, Some(j - 1)));
                j -= 1;
            }
            Move::Start => break,
        }
    }
    links.reverse();

    // A join can attach to a layer that an earlier step had left
    // unmatched; such a layer is connected after all.
    let a_matched: Vec<bool> = (0..n)
        .map(|i| links.iter().any(|l| l.0 == Some(i) && l.1.is_some()))
        .collect();
    let b_matched: Vec<bool> = (0..m)
        .map(|j| links.iter().any(|l| l.1 == Some(j) && l.0.is_some()))
        .collect();
    links.retain(|l| match *l {
        (Some(i), None) => !a_matched[i],
        (None, Some(j)) => !b_matched[j],
        _ => true,
    });
    links.dedup();
    links
}

/// Correlate two stacks and lay the result out as bands. A layer joined to
/// several partners is divided among them in proportion to the partners'
/// thicknesses.
pub fn correlate(a: &[Span], b: &[Span], p: &Params) -> Vec<Band> {
    if a.is_empty() || b.is_empty() {
        return Vec::new();
    }
    let links = align(a, b, p);
    let partner_sum_a: Vec<f64> = (0..a.len())
        .map(|i| {
            links
                .iter()
                .filter(|l| l.0 == Some(i))
                .filter_map(|l| l.1)
                .map(|j| b[j].thickness())
                .sum()
        })
        .collect();
    let partner_sum_b: Vec<f64> = (0..b.len())
        .map(|j| {
            links
                .iter()
                .filter(|l| l.1 == Some(j))
                .filter_map(|l| l.0)
                .map(|i| a[i].thickness())
                .sum()
        })
        .collect();
    let n_links_a = |i: usize| links.iter().filter(|l| l.0 == Some(i)).count() as f64;
    let n_links_b = |j: usize| links.iter().filter(|l| l.1 == Some(j)).count() as f64;

    let (mut za, mut zb) = (a[0].top, b[0].top);
    links
        .iter()
        .map(|&(la, lb)| {
            let (da, db) = match (la, lb) {
                (Some(i), Some(j)) => {
                    let share_a = if partner_sum_a[i] > 0.0 {
                        b[j].thickness() / partner_sum_a[i]
                    } else {
                        1.0 / n_links_a(i)
                    };
                    let share_b = if partner_sum_b[j] > 0.0 {
                        a[i].thickness() / partner_sum_b[j]
                    } else {
                        1.0 / n_links_b(j)
                    };
                    (a[i].thickness() * share_a, b[j].thickness() * share_b)
                }
                (Some(i), None) => (a[i].thickness(), 0.0),
                (None, Some(j)) => (0.0, b[j].thickness()),
                (None, None) => (0.0, 0.0),
            };
            let band = Band {
                a: la,
                b: lb,
                a_top: za,
                a_bottom: za + da,
                b_top: zb,
                b_bottom: zb + db,
            };
            za += da;
            zb += db;
            band
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a contiguous stack from (thickness, ic) starting at `top`.
    fn stack(top: f64, layers: &[(f64, f64)]) -> Vec<Span> {
        let mut z = top;
        layers
            .iter()
            .map(|&(t, ic)| {
                let s = Span {
                    top: z,
                    bottom: z + t,
                    ic,
                };
                z += t;
                s
            })
            .collect()
    }

    fn pairs(a: &[Span], b: &[Span]) -> Vec<(Option<usize>, Option<usize>)> {
        align(a, b, &Params::default())
    }

    fn assert_tiles(bands: &[Band], a: &[Span], b: &[Span]) {
        assert!((bands[0].a_top - a[0].top).abs() < 1e-9);
        assert!((bands[0].b_top - b[0].top).abs() < 1e-9);
        for w in bands.windows(2) {
            assert!((w[0].a_bottom - w[1].a_top).abs() < 1e-9);
            assert!((w[0].b_bottom - w[1].b_top).abs() < 1e-9);
        }
        let last = bands.last().unwrap();
        assert!(
            (last.a_bottom - a.last().unwrap().bottom).abs() < 1e-9,
            "{bands:#?}"
        );
        assert!(
            (last.b_bottom - b.last().unwrap().bottom).abs() < 1e-9,
            "{bands:#?}"
        );
    }

    const SAND: f64 = 1.6;
    const CLAY: f64 = 3.0;
    const PEAT: f64 = 3.5;

    #[test]
    fn similar_stacks_match_one_to_one_despite_dip() {
        let a = stack(
            0.0,
            &[
                (1.5, SAND),
                (3.0, CLAY),
                (1.5, PEAT),
                (4.0, CLAY),
                (5.0, SAND),
            ],
        );
        // Same sequence, shifted and thickened.
        let b = stack(
            0.4,
            &[(1.0, 1.7), (3.6, 2.9), (2.2, 3.6), (5.0, 3.1), (4.0, 1.5)],
        );
        let links = pairs(&a, &b);
        assert_eq!(
            links,
            (0..5).map(|k| (Some(k), Some(k))).collect::<Vec<_>>()
        );
        assert_tiles(&correlate(&a, &b, &Params::default()), &a, &b);
    }

    #[test]
    fn a_lens_pinches_out_and_the_clay_around_it_joins_one_layer() {
        let a = stack(
            0.0,
            &[
                (1.0, SAND),
                (3.0, CLAY),
                (0.4, 2.2),
                (2.6, CLAY),
                (4.0, SAND),
            ],
        );
        let b = stack(0.0, &[(1.0, SAND), (6.0, CLAY), (4.0, SAND)]);
        let links = pairs(&a, &b);
        assert_eq!(
            links,
            vec![
                (Some(0), Some(0)),
                (Some(1), Some(1)),
                (Some(2), None),
                (Some(3), Some(1)),
                (Some(4), Some(2)),
            ]
        );
        let bands = correlate(&a, &b, &Params::default());
        assert_tiles(&bands, &a, &b);
        // The lens has height on its own side and none on the other.
        let lens = bands[2];
        assert!((lens.a_bottom - lens.a_top - 0.4).abs() < 1e-9);
        assert_eq!(lens.b_top, lens.b_bottom);
        // B's clay is divided 3.0 : 2.6 between the two clay layers of A.
        assert!((bands[1].b_bottom - bands[1].b_top - 6.0 * 3.0 / 5.6).abs() < 1e-9);
        // Mirror image gives the mirrored result.
        let mirrored: Vec<_> = pairs(&b, &a).into_iter().map(|(x, y)| (y, x)).collect();
        assert_eq!(mirrored, links);
    }

    #[test]
    fn unlike_soils_are_never_connected() {
        let a = stack(0.0, &[(5.0, SAND)]);
        let b = stack(0.0, &[(5.0, CLAY)]);
        // Both pinch out; which comes first is a tie.
        let mut links = pairs(&a, &b);
        links.sort();
        assert_eq!(links, vec![(None, Some(0)), (Some(0), None)]);
        let bands = correlate(&a, &b, &Params::default());
        assert_tiles(&bands, &a, &b);
    }

    #[test]
    fn a_layer_missing_in_one_sounding_pinches_out() {
        let a = stack(0.0, &[(2.0, SAND), (3.0, CLAY), (2.0, PEAT), (5.0, SAND)]);
        // No peat here; clay rests directly on the lower sand.
        let b = stack(0.0, &[(2.0, SAND), (4.0, CLAY), (6.0, SAND)]);
        let links = pairs(&a, &b);
        assert!(links.contains(&(Some(0), Some(0))));
        assert!(links.contains(&(Some(1), Some(1))));
        assert!(links.contains(&(Some(3), Some(2))));
        // Peat (Ic 3.5) is within tolerance of clay (3.0), so it either
        // joins the clay or pinches out; it must not connect to sand.
        assert!(!links.contains(&(Some(2), Some(0))) && !links.contains(&(Some(2), Some(2))));
        assert_tiles(&correlate(&a, &b, &Params::default()), &a, &b);
    }

    #[test]
    fn same_soil_far_apart_in_level_is_not_connected() {
        // Clay at 0-2 m in A, clay at 20-22 m in B, sand elsewhere.
        let a = stack(0.0, &[(2.0, CLAY), (22.0, SAND)]);
        let b = stack(0.0, &[(20.0, SAND), (2.0, CLAY), (2.0, SAND)]);
        let links = pairs(&a, &b);
        assert!(!links.contains(&(Some(0), Some(1))), "{links:?}");
        assert_tiles(&correlate(&a, &b, &Params::default()), &a, &b);
    }

    #[test]
    fn empty_input_gives_no_bands() {
        let a = stack(0.0, &[(2.0, CLAY)]);
        assert!(correlate(&a, &[], &Params::default()).is_empty());
        assert!(correlate(&[], &a, &Params::default()).is_empty());
    }
}
