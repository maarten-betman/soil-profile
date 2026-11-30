//! Locations of verticals: coordinate systems, RD New to WGS84, distances,
//! spatial filters and projection onto a section line.

/// GEF `#XYID` code for the Dutch Rijksdriehoek grid (RD New, EPSG:28992).
pub const CRS_RD: u32 = 31000;

/// A location as stated in the file: a GEF coordinate system code and a
/// planar x/y in that system's units (metres for RD).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Location {
    pub crs_code: u32,
    pub x: f64,
    pub y: f64,
}

impl Location {
    pub fn crs_name(&self) -> &'static str {
        match self.crs_code {
            CRS_RD => "RD New (EPSG:28992)",
            0 => "local grid",
            32000 => "Belgian Lambert 72",
            49000 => "German Gauss-Krueger",
            _ => "unknown",
        }
    }

    /// (latitude, longitude) in degrees, if the system can be converted.
    /// Only RD is supported, and only inside its valid area.
    pub fn wgs84(&self) -> Option<(f64, f64)> {
        (self.crs_code == CRS_RD && rd_in_bounds(self.x, self.y))
            .then(|| rd_to_wgs84(self.x, self.y))
    }

    /// Planar distance in the file's units. `None` when the two locations
    /// are in different coordinate systems.
    pub fn distance(&self, other: &Location) -> Option<f64> {
        (self.crs_code == other.crs_code).then(|| (self.x - other.x).hypot(self.y - other.y))
    }
}

/// Rough validity area of RD New (European Netherlands).
pub fn rd_in_bounds(x: f64, y: f64) -> bool {
    (-7_000.0..=300_000.0).contains(&x) && (289_000.0..=629_000.0).contains(&y)
}

/// RD New (x, y in m) to WGS84/ETRS89 (latitude, longitude in degrees).
///
/// Polynomial approximation of RDNAPTRANS by Schreutelkamp & Strang van
/// Hees (2001). Accurate to well under a metre across the Netherlands,
/// which is ample for plotting; it is not a survey-grade transformation.
pub fn rd_to_wgs84(x: f64, y: f64) -> (f64, f64) {
    const X0: f64 = 155_000.0;
    const Y0: f64 = 463_000.0;
    const PHI0: f64 = 52.155_174_40;
    const LAM0: f64 = 5.387_206_21;
    // (p, q, coefficient) for dx^p dy^q, result in arc seconds.
    const K: [(i32, i32, f64); 11] = [
        (0, 1, 3235.65389),
        (2, 0, -32.58297),
        (0, 2, -0.24750),
        (2, 1, -0.84978),
        (0, 3, -0.06550),
        (2, 2, -0.01709),
        (1, 0, -0.00738),
        (4, 0, 0.00530),
        (2, 3, -0.00039),
        (4, 1, 0.00033),
        (1, 1, -0.00012),
    ];
    const L: [(i32, i32, f64); 12] = [
        (1, 0, 5260.52916),
        (1, 1, 105.94684),
        (1, 2, 2.45656),
        (3, 0, -0.81885),
        (1, 3, 0.05594),
        (3, 1, -0.05607),
        (0, 1, 0.01199),
        (3, 2, -0.00256),
        (1, 4, 0.00128),
        (0, 2, 0.00022),
        (2, 0, -0.00022),
        (5, 0, 0.00026),
    ];
    let dx = (x - X0) * 1e-5;
    let dy = (y - Y0) * 1e-5;
    let sum = |c: &[(i32, i32, f64)]| -> f64 {
        c.iter().map(|&(p, q, k)| k * dx.powi(p) * dy.powi(q)).sum()
    };
    (PHI0 + sum(&K) / 3600.0, LAM0 + sum(&L) / 3600.0)
}

/// A spatial selection in file coordinates.
#[derive(Debug, Clone, Default)]
pub struct SpatialFilter {
    /// Reference point for `radius` and `nearest`.
    pub near: Option<(f64, f64)>,
    /// Keep locations within this distance of `near`.
    pub radius: Option<f64>,
    /// Keep the N locations closest to `near`.
    pub nearest: Option<usize>,
    /// Keep locations inside (xmin, ymin, xmax, ymax).
    pub bbox: Option<(f64, f64, f64, f64)>,
}

impl SpatialFilter {
    pub fn is_active(&self) -> bool {
        self.near.is_some() || self.bbox.is_some()
    }

    /// Indices of the locations that pass, with their distance to `near`
    /// when one is set. With `near`, results are sorted nearest first.
    /// Entries without a location never pass an active filter.
    pub fn select(&self, locations: &[Option<Location>]) -> Vec<(usize, Option<f64>)> {
        let mut out: Vec<(usize, Option<f64>)> = locations
            .iter()
            .enumerate()
            .filter_map(|(i, loc)| {
                if !self.is_active() {
                    return Some((i, None));
                }
                let loc = (*loc)?;
                if let Some((x0, y0, x1, y1)) = self.bbox
                    && (loc.x < x0 || loc.x > x1 || loc.y < y0 || loc.y > y1)
                {
                    return None;
                }
                let dist = self.near.map(|(x, y)| (loc.x - x).hypot(loc.y - y));
                match (dist, self.radius) {
                    (Some(d), Some(r)) if d > r => None,
                    _ => Some((i, dist)),
                }
            })
            .collect();
        if self.near.is_some() {
            out.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal));
            if let Some(n) = self.nearest {
                out.truncate(n);
            }
        }
        out
    }
}

/// Where a point lands on a section line.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Projection {
    /// Distance along the line from its first vertex to the foot point.
    pub chainage: f64,
    /// Perpendicular distance to the line; positive to the left of the
    /// line's direction, negative to the right.
    pub offset: f64,
    /// Foot point on the line.
    pub foot: (f64, f64),
}

/// Total length of a polyline.
pub fn polyline_length(line: &[(f64, f64)]) -> f64 {
    line.windows(2)
        .map(|w| (w[1].0 - w[0].0).hypot(w[1].1 - w[0].1))
        .sum()
}

/// Project a point onto the nearest position of a polyline (planar).
/// Beyond the ends of the line the point projects onto the end vertex, so
/// its offset there is the distance to that vertex. `None` for a line with
/// fewer than two vertices.
pub fn project_onto_polyline(x: f64, y: f64, line: &[(f64, f64)]) -> Option<Projection> {
    let mut best: Option<(f64, Projection)> = None;
    let mut along = 0.0;
    for w in line.windows(2) {
        let ((ax, ay), (bx, by)) = (w[0], w[1]);
        let (dx, dy) = (bx - ax, by - ay);
        let len = dx.hypot(dy);
        if len == 0.0 {
            continue;
        }
        let t = (((x - ax) * dx + (y - ay) * dy) / (len * len)).clamp(0.0, 1.0);
        let (fx, fy) = (ax + t * dx, ay + t * dy);
        let dist = (x - fx).hypot(y - fy);
        let side = if dx * (y - ay) - dy * (x - ax) >= 0.0 {
            1.0
        } else {
            -1.0
        };
        if best.is_none_or(|(d, _)| dist < d) {
            best = Some((
                dist,
                Projection {
                    chainage: along + t * len,
                    offset: side * dist,
                    foot: (fx, fy),
                },
            ));
        }
        along += len;
    }
    best.map(|(_, p)| p)
}

/// Locations within `max_offset` of the line, as (index, projection),
/// ordered by chainage.
pub fn section_along_line(
    locations: &[Option<Location>],
    line: &[(f64, f64)],
    max_offset: f64,
) -> Vec<(usize, Projection)> {
    let mut out: Vec<(usize, Projection)> = locations
        .iter()
        .enumerate()
        .filter_map(|(i, loc)| {
            let loc = (*loc)?;
            let p = project_onto_polyline(loc.x, loc.y, line)?;
            (p.offset.abs() <= max_offset).then_some((i, p))
        })
        .collect();
    out.sort_by(|a, b| {
        a.1.chainage
            .partial_cmp(&b.1.chainage)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rd_to_wgs84_matches_reference_values() {
        // Reference: PROJ, EPSG:28992 -> EPSG:4326.
        for (x, y, lat, lon) in [
            (155_000.0, 463_000.0, 52.1551723, 5.38720351),
            (120_700.723, 487_525.501, 52.37453043, 4.88352292),
            (150_000.0, 410_000.0, 51.67877332, 5.31490931),
            (233_883.0, 582_065.0, 53.21937958, 6.56819574),
            (31_935.0, 391_557.0, 51.49956938, 3.61476077),
            (194_000.0, 307_000.0, 50.75163433, 5.93979737),
        ] {
            let (la, lo) = rd_to_wgs84(x, y);
            // 1e-5 degrees is about 1 m.
            assert!((la - lat).abs() < 1e-5, "lat {la} vs {lat} at {x},{y}");
            assert!((lo - lon).abs() < 1e-5, "lon {lo} vs {lon} at {x},{y}");
        }
    }

    #[test]
    fn only_rd_inside_its_area_converts() {
        assert!(
            Location {
                crs_code: CRS_RD,
                x: 150_000.0,
                y: 410_000.0
            }
            .wgs84()
            .is_some()
        );
        assert!(
            Location {
                crs_code: CRS_RD,
                x: 5.3,
                y: 51.6
            }
            .wgs84()
            .is_none()
        );
        assert!(
            Location {
                crs_code: 0,
                x: 150_000.0,
                y: 410_000.0
            }
            .wgs84()
            .is_none()
        );
    }

    #[test]
    fn distance_needs_a_common_system() {
        let a = Location {
            crs_code: CRS_RD,
            x: 0.0,
            y: 0.0,
        };
        let b = Location {
            crs_code: CRS_RD,
            x: 3.0,
            y: 4.0,
        };
        let c = Location {
            crs_code: 0,
            x: 3.0,
            y: 4.0,
        };
        assert_eq!(a.distance(&b), Some(5.0));
        assert_eq!(a.distance(&c), None);
    }

    #[test]
    fn projection_onto_a_bent_line() {
        // East for 100 m, then north for 50 m.
        let line = [(0.0, 0.0), (100.0, 0.0), (100.0, 50.0)];
        assert_eq!(polyline_length(&line), 150.0);

        let p = project_onto_polyline(30.0, 4.0, &line).unwrap();
        assert_eq!((p.chainage, p.offset, p.foot), (30.0, 4.0, (30.0, 0.0)));
        // Right of the first leg.
        assert_eq!(
            project_onto_polyline(30.0, -4.0, &line).unwrap().offset,
            -4.0
        );
        // Second leg: left is west.
        let p = project_onto_polyline(93.0, 30.0, &line).unwrap();
        assert_eq!((p.chainage, p.offset), (130.0, 7.0));
        // Past the end: projects onto the last vertex.
        let p = project_onto_polyline(100.0, 60.0, &line).unwrap();
        assert_eq!((p.chainage, p.offset.abs()), (150.0, 10.0));
        assert!(project_onto_polyline(1.0, 1.0, &[(0.0, 0.0)]).is_none());
    }

    #[test]
    fn section_keeps_points_within_the_bound_in_chainage_order() {
        let rd = |x, y| {
            Some(Location {
                crs_code: CRS_RD,
                x,
                y,
            })
        };
        let line = [(0.0, 0.0), (100.0, 0.0)];
        let locs = [
            rd(80.0, 5.0),
            rd(20.0, -10.0),
            None,
            rd(50.0, 30.0),
            rd(60.0, 10.0),
        ];
        let hits = section_along_line(&locs, &line, 10.0);
        assert_eq!(hits.iter().map(|h| h.0).collect::<Vec<_>>(), vec![1, 4, 0]);
        assert_eq!(hits[0].1.offset, -10.0);
    }

    #[test]
    fn spatial_filters() {
        let rd = |x, y| {
            Some(Location {
                crs_code: CRS_RD,
                x,
                y,
            })
        };
        let locs = [
            rd(0.0, 0.0),
            rd(10.0, 0.0),
            None,
            rd(100.0, 0.0),
            rd(30.0, 40.0),
        ];

        let all = SpatialFilter::default().select(&locs);
        assert_eq!(all.len(), 5);

        let near = SpatialFilter {
            near: Some((0.0, 0.0)),
            radius: Some(60.0),
            ..Default::default()
        };
        let hits = near.select(&locs);
        assert_eq!(hits.iter().map(|h| h.0).collect::<Vec<_>>(), vec![0, 1, 4]);
        assert_eq!(hits[2].1, Some(50.0));

        let nearest = SpatialFilter {
            near: Some((95.0, 0.0)),
            nearest: Some(2),
            ..Default::default()
        };
        assert_eq!(
            nearest
                .select(&locs)
                .iter()
                .map(|h| h.0)
                .collect::<Vec<_>>(),
            vec![3, 4]
        );

        let bbox = SpatialFilter {
            bbox: Some((5.0, -1.0, 120.0, 1.0)),
            ..Default::default()
        };
        assert_eq!(
            bbox.select(&locs).iter().map(|h| h.0).collect::<Vec<_>>(),
            vec![1, 3]
        );
    }
}
