//! A folder of Parquet files acting as a small sounding database.
//!
//! Two tables, joined on `id`:
//!
//! - `soundings.parquet`: one row per sounding (location, levels, counts)
//! - `readings.parquet`: the raw readings (depth, qc, fs, u2), sorted by
//!   id and depth
//!
//! Only raw data is stored. Interpretation depends on settings (groundwater,
//! Nkt, zone chart, layer thickness) and is recomputed on load;
//! [`write_interpreted`] exports a snapshot of it for analysis elsewhere.
//!
//! Parquet files cannot be updated in place, so an import rewrites both
//! tables: the new file is written next to the old one and renamed over it.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::path::{Path, PathBuf};

use polars::prelude::*;

use cpt_interp::interp::Point;
use cpt_interp::layers::Layer;
use cpt_interp::parse::{Reading, Sounding};
use cpt_interp::zones::Classifier;
use soil_profile::geo::Location;

/// The location a sounding file states, as a location of this package.
/// The only place where the two types meet.
pub fn location_of(sounding: &Sounding) -> Option<Location> {
    sounding.location.map(|l| Location {
        crs_code: l.crs_code,
        x: l.x,
        y: l.y,
    })
}

pub type StoreResult<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

const SOUNDINGS: &str = "soundings.parquet";
const READINGS: &str = "readings.parquet";

/// A stored sounding's metadata.
#[derive(Debug, Clone)]
pub struct Entry {
    pub id: String,
    /// Name of the file it was imported from.
    pub file: String,
    pub n_readings: u32,
    pub depth_end: f64,
    /// Metadata only: `readings` is empty until loaded.
    pub sounding: Sounding,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImportSummary {
    pub added: usize,
    pub replaced: usize,
    pub total: usize,
}

pub struct Store {
    dir: PathBuf,
}

fn write_parquet(path: &Path, df: &mut DataFrame) -> StoreResult<()> {
    let tmp = path.with_extension("parquet.tmp");
    ParquetWriter::new(File::create(&tmp)?).finish(df)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

fn read_parquet(path: &Path) -> StoreResult<Option<DataFrame>> {
    if !path.exists() {
        return Ok(None);
    }
    Ok(Some(ParquetReader::new(File::open(path)?).finish()?))
}

fn soundings_frame(items: &[(String, String, &Sounding)]) -> StoreResult<DataFrame> {
    let loc = |f: fn(&Location) -> f64| -> Vec<Option<f64>> {
        items
            .iter()
            .map(|(_, _, s)| location_of(s).as_ref().map(f))
            .collect()
    };
    let wgs: Vec<Option<(f64, f64)>> = items
        .iter()
        .map(|(_, _, s)| location_of(s).and_then(|l| l.wgs84()))
        .collect();
    let opt = |f: fn(&Sounding) -> Option<f64>| -> Vec<Option<f64>> {
        items.iter().map(|(_, _, s)| f(s)).collect()
    };
    Ok(DataFrame::new_infer_height(vec![
        Column::new(
            "id".into(),
            items.iter().map(|i| i.0.as_str()).collect::<Vec<_>>(),
        ),
        Column::new(
            "file".into(),
            items.iter().map(|i| i.1.as_str()).collect::<Vec<_>>(),
        ),
        Column::new(
            "crs_code".into(),
            items
                .iter()
                .map(|(_, _, s)| s.location.map(|l| l.crs_code))
                .collect::<Vec<_>>(),
        ),
        Column::new("x".into(), loc(|l| l.x)),
        Column::new("y".into(), loc(|l| l.y)),
        Column::new(
            "lat".into(),
            wgs.iter().map(|w| w.map(|w| w.0)).collect::<Vec<_>>(),
        ),
        Column::new(
            "lon".into(),
            wgs.iter().map(|w| w.map(|w| w.1)).collect::<Vec<_>>(),
        ),
        Column::new("ground_level".into(), opt(|s| s.ground_level)),
        Column::new("pre_excavation".into(), opt(|s| s.pre_excavation)),
        Column::new("groundwater_depth".into(), opt(|s| s.groundwater_depth)),
        Column::new(
            "n_readings".into(),
            items
                .iter()
                .map(|(_, _, s)| s.readings.len() as u32)
                .collect::<Vec<_>>(),
        ),
        Column::new(
            "depth_end".into(),
            items
                .iter()
                .map(|(_, _, s)| s.readings.last().map(|r| r.depth).unwrap_or(0.0))
                .collect::<Vec<_>>(),
        ),
        Column::new(
            "skipped_rows".into(),
            items
                .iter()
                .map(|(_, _, s)| s.skipped_rows as u32)
                .collect::<Vec<_>>(),
        ),
    ])?)
}

fn readings_frame(items: &[(String, String, &Sounding)]) -> StoreResult<DataFrame> {
    let n: usize = items.iter().map(|i| i.2.readings.len()).sum();
    let mut id = Vec::with_capacity(n);
    let (mut depth, mut qc, mut fs, mut u2) = (
        Vec::with_capacity(n),
        Vec::with_capacity(n),
        Vec::with_capacity(n),
        Vec::with_capacity(n),
    );
    for (sid, _, s) in items {
        for r in &s.readings {
            id.push(sid.as_str());
            depth.push(r.depth);
            qc.push(r.qc);
            fs.push(r.fs);
            u2.push(r.u2);
        }
    }
    Ok(DataFrame::new_infer_height(vec![
        Column::new("id".into(), id),
        Column::new("depth_m".into(), depth),
        Column::new("qc_kpa".into(), qc),
        Column::new("fs_kpa".into(), fs),
        Column::new("u2_kpa".into(), u2),
    ])?)
}

/// Rows of `df` whose `id` is not in `ids`.
fn without_ids(df: &DataFrame, ids: &HashSet<&str>) -> StoreResult<DataFrame> {
    let mask: BooleanChunked = df
        .column("id")?
        .str()?
        .iter()
        .map(|v| v.is_none_or(|v| !ids.contains(v)))
        .collect();
    Ok(df.filter(&mask)?)
}

impl Store {
    /// Open a store folder, creating it if needed.
    pub fn open(dir: &Path) -> StoreResult<Store> {
        std::fs::create_dir_all(dir)?;
        Ok(Store {
            dir: dir.to_path_buf(),
        })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Add soundings as (id, source file name, sounding). A sounding whose
    /// id is already stored replaces the stored one. If an id occurs more
    /// than once in `items`, the last one wins.
    pub fn import(&self, items: &[(String, String, &Sounding)]) -> StoreResult<ImportSummary> {
        let mut last: HashMap<&str, usize> = HashMap::new();
        for (i, item) in items.iter().enumerate() {
            last.insert(item.0.as_str(), i);
        }
        let unique: Vec<(String, String, &Sounding)> = items
            .iter()
            .enumerate()
            .filter(|(i, item)| last[item.0.as_str()] == *i)
            .map(|(_, item)| item.clone())
            .collect();
        let ids: HashSet<&str> = unique.iter().map(|i| i.0.as_str()).collect();

        let mut soundings = soundings_frame(&unique)?;
        let mut readings = readings_frame(&unique)?;
        let mut replaced = 0;
        if let Some(old) = read_parquet(&self.dir.join(SOUNDINGS))? {
            let kept = without_ids(&old, &ids)?;
            replaced = old.height() - kept.height();
            soundings = kept.vstack(&soundings)?;
        }
        if let Some(old) = read_parquet(&self.dir.join(READINGS))? {
            readings = without_ids(&old, &ids)?.vstack(&readings)?;
        }
        let mut soundings = soundings.sort(["id"], SortMultipleOptions::default())?;
        let mut readings = readings.sort(["id", "depth_m"], SortMultipleOptions::default())?;

        // Readings first: a crash in between leaves extra readings without
        // a sounding row, which loading ignores, rather than a sounding
        // without readings.
        write_parquet(&self.dir.join(READINGS), &mut readings)?;
        write_parquet(&self.dir.join(SOUNDINGS), &mut soundings)?;
        Ok(ImportSummary {
            added: unique.len() - replaced,
            replaced,
            total: soundings.height(),
        })
    }

    /// Metadata of every stored sounding, ordered by id.
    pub fn list(&self) -> StoreResult<Vec<Entry>> {
        let Some(df) = read_parquet(&self.dir.join(SOUNDINGS))? else {
            return Ok(Vec::new());
        };
        let id = df.column("id")?.str()?;
        let file = df.column("file")?.str()?;
        let crs = df.column("crs_code")?.u32()?;
        let f = |name: &str| -> StoreResult<Vec<Option<f64>>> {
            Ok(df.column(name)?.f64()?.iter().collect())
        };
        let (x, y) = (f("x")?, f("y")?);
        let (gl, pre, gw, end) = (
            f("ground_level")?,
            f("pre_excavation")?,
            f("groundwater_depth")?,
            f("depth_end")?,
        );
        let n = df.column("n_readings")?.u32()?;
        let skipped = df.column("skipped_rows")?.u32()?;

        let mut out = Vec::with_capacity(df.height());
        for i in 0..df.height() {
            let sid = id.get(i).unwrap_or_default().to_string();
            let location = match (crs.get(i), x[i], y[i]) {
                (Some(crs_code), Some(x), Some(y)) => {
                    Some(cpt_interp::parse::Location { crs_code, x, y })
                }
                _ => None,
            };
            out.push(Entry {
                id: sid.clone(),
                file: file.get(i).unwrap_or_default().to_string(),
                n_readings: n.get(i).unwrap_or(0),
                depth_end: end[i].unwrap_or(0.0),
                sounding: Sounding {
                    id: Some(sid),
                    location,
                    ground_level: gl[i],
                    pre_excavation: pre[i],
                    groundwater_depth: gw[i],
                    readings: Vec::new(),
                    skipped_rows: skipped.get(i).unwrap_or(0) as usize,
                },
            });
        }
        Ok(out)
    }

    /// Readings of the given soundings, keyed by id. The filter is pushed
    /// into the Parquet scan, so only matching row groups are decoded.
    pub fn readings(&self, ids: &[&str]) -> StoreResult<HashMap<String, Vec<Reading>>> {
        let path = self.dir.join(READINGS);
        if ids.is_empty() || !path.exists() {
            return Ok(HashMap::new());
        }
        let wanted = Series::new("ids".into(), ids);
        let df =
            LazyFrame::scan_parquet(PlRefPath::try_from_path(&path)?, ScanArgsParquet::default())?
                .filter(col("id").is_in(lit(wanted).implode(true), false))
                .sort(["id", "depth_m"], SortMultipleOptions::default())
                .collect()?;

        let id = df.column("id")?.str()?;
        let depth = df.column("depth_m")?.f64()?;
        let qc = df.column("qc_kpa")?.f64()?;
        let fs = df.column("fs_kpa")?.f64()?;
        let u2 = df.column("u2_kpa")?.f64()?;
        let mut out: HashMap<String, Vec<Reading>> = HashMap::new();
        for i in 0..df.height() {
            let (Some(sid), Some(depth), Some(qc), Some(fs)) =
                (id.get(i), depth.get(i), qc.get(i), fs.get(i))
            else {
                continue;
            };
            out.entry(sid.to_string()).or_default().push(Reading {
                depth,
                qc,
                fs,
                u2: u2.get(i),
            });
        }
        Ok(out)
    }

    /// One complete sounding, or `None` if the id is not stored.
    pub fn load(&self, id: &str) -> StoreResult<Option<Sounding>> {
        let Some(entry) = self.list()?.into_iter().find(|e| e.id == id) else {
            return Ok(None);
        };
        let mut sounding = entry.sounding;
        sounding.readings = self.readings(&[id])?.remove(id).unwrap_or_default();
        Ok(Some(sounding))
    }
}

/// One sounding's results for [`write_interpreted`]: id, ground level,
/// readings, layers.
pub type Interpreted<'a> = (String, Option<f64>, &'a [Point], &'a [Layer]);

/// Write interpreted results of several soundings as `points.parquet` and
/// `layers.parquet` in `dir`, each with a sounding `id` column.
pub fn write_interpreted(
    dir: &Path,
    items: &[Interpreted<'_>],
    classifier: &Classifier,
) -> StoreResult<(usize, usize)> {
    std::fs::create_dir_all(dir)?;

    let pts: Vec<(&str, &Point)> = items
        .iter()
        .flat_map(|(id, _, p, _)| p.iter().map(move |p| (id.as_str(), p)))
        .collect();
    let pf = |f: fn(&Point) -> f64| -> Vec<f64> { pts.iter().map(|(_, p)| f(p)).collect() };
    let po = |f: fn(&Point) -> Option<f64>| -> Vec<Option<f64>> {
        pts.iter().map(|(_, p)| f(p)).collect()
    };
    let mut points = DataFrame::new_infer_height(vec![
        Column::new("id".into(), pts.iter().map(|p| p.0).collect::<Vec<_>>()),
        Column::new("depth_m".into(), pf(|p| p.depth)),
        Column::new("qc_mpa".into(), pf(|p| p.qc / 1000.0)),
        Column::new("fs_kpa".into(), pf(|p| p.fs)),
        Column::new("u2_kpa".into(), po(|p| p.u2)),
        Column::new("qt_mpa".into(), pf(|p| p.qt / 1000.0)),
        Column::new("rf_pct".into(), pf(|p| p.rf)),
        Column::new("gamma_kn_m3".into(), pf(|p| p.gamma)),
        Column::new("sigma_v0_kpa".into(), pf(|p| p.sigma_v0)),
        Column::new("u0_kpa".into(), pf(|p| p.u0)),
        Column::new("sigma_v0_eff_kpa".into(), pf(|p| p.sigma_v0_eff)),
        Column::new("qtn".into(), pf(|p| p.qtn)),
        Column::new("fr_pct".into(), pf(|p| p.fr)),
        Column::new("bq".into(), po(|p| p.bq)),
        Column::new("ic".into(), pf(|p| p.ic)),
        Column::new(
            "zone".into(),
            pts.iter().map(|(_, p)| p.zone as u32).collect::<Vec<_>>(),
        ),
        Column::new("dr_pct".into(), po(|p| p.dr)),
        Column::new("phi_deg".into(), po(|p| p.phi)),
        Column::new("su_kpa".into(), po(|p| p.su)),
        Column::new("ocr".into(), po(|p| p.ocr)),
    ])?;

    let lys: Vec<(&str, Option<f64>, &Layer)> = items
        .iter()
        .flat_map(|(id, gl, _, l)| l.iter().map(move |l| (id.as_str(), *gl, l)))
        .collect();
    let lf = |f: fn(&Layer) -> f64| -> Vec<f64> { lys.iter().map(|(_, _, l)| f(l)).collect() };
    let lo = |f: fn(&Layer) -> Option<f64>| -> Vec<Option<f64>> {
        lys.iter().map(|(_, _, l)| f(l)).collect()
    };
    let mut layers = DataFrame::new_infer_height(vec![
        Column::new("id".into(), lys.iter().map(|l| l.0).collect::<Vec<_>>()),
        Column::new("top_m".into(), lf(|l| l.top)),
        Column::new("bottom_m".into(), lf(|l| l.bottom)),
        Column::new(
            "top_level_m".into(),
            lys.iter()
                .map(|(_, gl, l)| gl.map(|g| g - l.top))
                .collect::<Vec<_>>(),
        ),
        Column::new(
            "bottom_level_m".into(),
            lys.iter()
                .map(|(_, gl, l)| gl.map(|g| g - l.bottom))
                .collect::<Vec<_>>(),
        ),
        Column::new("thickness_m".into(), lf(|l| l.thickness())),
        Column::new(
            "zone".into(),
            lys.iter()
                .map(|(_, _, l)| l.zone as u32)
                .collect::<Vec<_>>(),
        ),
        Column::new(
            "description".into(),
            lys.iter()
                .map(|(_, _, l)| classifier.description(l.zone))
                .collect::<Vec<_>>(),
        ),
        Column::new("qc_mpa".into(), lf(|l| l.qc / 1000.0)),
        Column::new("rf_pct".into(), lf(|l| l.rf)),
        Column::new("ic".into(), lf(|l| l.ic)),
        Column::new("gamma_kn_m3".into(), lf(|l| l.gamma)),
        Column::new("dr_pct".into(), lo(|l| l.dr)),
        Column::new("phi_deg".into(), lo(|l| l.phi)),
        Column::new("su_kpa".into(), lo(|l| l.su)),
        Column::new("ocr".into(), lo(|l| l.ocr)),
    ])?;

    write_parquet(&dir.join("points.parquet"), &mut points)?;
    write_parquet(&dir.join("layers.parquet"), &mut layers)?;
    Ok((points.height(), layers.height()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use soil_profile::geo::CRS_RD;

    fn sounding(id: &str, x: f64, n: usize, qc: f64) -> Sounding {
        Sounding {
            id: Some(id.to_string()),
            location: Some(cpt_interp::parse::Location {
                crs_code: CRS_RD,
                x,
                y: 410_000.0,
            }),
            ground_level: Some(1.5),
            pre_excavation: None,
            groundwater_depth: Some(0.8),
            readings: (1..=n)
                .map(|i| Reading {
                    depth: i as f64 * 0.02,
                    qc,
                    fs: 10.0,
                    u2: if i % 2 == 0 { Some(5.0) } else { None },
                })
                .collect(),
            skipped_rows: 2,
        }
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("cpt-interp-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn import_list_load_round_trip() {
        let dir = temp_dir("roundtrip");
        let store = Store::open(&dir).unwrap();
        assert!(store.list().unwrap().is_empty());
        assert!(store.load("A").unwrap().is_none());

        let (a, b) = (
            sounding("A", 150_000.0, 50, 1000.0),
            sounding("B", 150_050.0, 30, 2000.0),
        );
        let summary = store
            .import(&[
                ("B".into(), "b.gef".into(), &b),
                ("A".into(), "a.gef".into(), &a),
            ])
            .unwrap();
        assert_eq!(
            summary,
            ImportSummary {
                added: 2,
                replaced: 0,
                total: 2
            }
        );

        let list = store.list().unwrap();
        assert_eq!(
            list.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(),
            vec!["A", "B"]
        );
        assert_eq!((list[0].n_readings, list[1].file.as_str()), (50, "b.gef"));
        assert!((list[1].depth_end - 0.6).abs() < 1e-12);
        assert!(list[0].sounding.readings.is_empty());

        let loaded = store.load("A").unwrap().unwrap();
        assert_eq!(loaded.readings, a.readings);
        assert_eq!(loaded.location, a.location);
        assert_eq!(loaded.ground_level, Some(1.5));
        assert_eq!(loaded.groundwater_depth, Some(0.8));
        assert_eq!(loaded.skipped_rows, 2);

        let some = store.readings(&["B", "missing"]).unwrap();
        assert_eq!(some.len(), 1);
        assert_eq!(some["B"].len(), 30);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reimport_replaces_by_id() {
        let dir = temp_dir("upsert");
        let store = Store::open(&dir).unwrap();
        let (a, b) = (
            sounding("A", 1.0, 50, 1000.0),
            sounding("B", 2.0, 30, 2000.0),
        );
        store
            .import(&[
                ("A".into(), "a.gef".into(), &a),
                ("B".into(), "b.gef".into(), &b),
            ])
            .unwrap();

        let a2 = sounding("A", 1.0, 10, 9000.0);
        let c = sounding("C", 3.0, 5, 500.0);
        let summary = store
            .import(&[
                ("A".into(), "a_v2.gef".into(), &a2),
                ("C".into(), "c.gef".into(), &c),
            ])
            .unwrap();
        assert_eq!(
            summary,
            ImportSummary {
                added: 1,
                replaced: 1,
                total: 3
            }
        );

        let all = store.readings(&["A", "B", "C"]).unwrap();
        assert_eq!(
            (all["A"].len(), all["B"].len(), all["C"].len()),
            (10, 30, 5)
        );
        assert_eq!(all["A"][0].qc, 9000.0);
        assert_eq!(store.list().unwrap()[0].file, "a_v2.gef");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn duplicate_ids_in_one_import_keep_the_last() {
        let dir = temp_dir("dupes");
        let store = Store::open(&dir).unwrap();
        let (a1, a2) = (
            sounding("A", 1.0, 50, 1000.0),
            sounding("A", 1.0, 7, 3000.0),
        );
        let summary = store
            .import(&[
                ("A".into(), "first.gef".into(), &a1),
                ("A".into(), "second.gef".into(), &a2),
            ])
            .unwrap();
        assert_eq!(
            summary,
            ImportSummary {
                added: 1,
                replaced: 0,
                total: 1
            }
        );
        assert_eq!(store.load("A").unwrap().unwrap().readings.len(), 7);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
