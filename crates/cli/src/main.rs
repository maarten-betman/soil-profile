mod server;

use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Parser, ValueEnum};
use cpt_interp::interp::{Point, Settings, interpret};
use cpt_interp::layers::{Layer, build_layers};
use cpt_interp::output::{write_layer_table, write_layers_csv, write_points_csv};
use cpt_interp::parse::{Sounding, read_file};
use cpt_interp::zones::{Classifier, ZoneChart};
use serde_json::{Value, json};
use soil_profile_store::{self as store, Store, location_of};
use soil_profile::geo::{self, Projection, SpatialFilter};

#[derive(Copy, Clone, Debug, PartialEq, Eq, ValueEnum)]
enum Method {
    /// Point-in-polygon on the Robertson (1990) Qtn-Fr chart, zones 1-9.
    Chart,
    /// Ic thresholds only, zones 2-7.
    Ic,
}

type Line = Vec<(f64, f64)>;

/// Soundings in space: an overview of a site, spatial queries, a section
/// line with the soundings projected onto it, a Parquet store, GeoJSON,
/// and a local web UI with map and cross-section. The soundings are
/// interpreted by cpt-interp.
#[derive(Parser, Debug)]
#[command(name = "soil-profile", version, about)]
struct Cli {
    /// Input files or folders. A folder contributes every .gef file in it.
    /// GEF-CPT-Report (.gef), or CSV with depth, qc, fs[, u2].
    #[arg(required_unless_present_any = ["export_zones", "serve", "db"])]
    inputs: Vec<PathBuf>,

    /// Start the web UI on localhost instead of interpreting files.
    #[arg(long, conflicts_with = "inputs")]
    serve: bool,

    /// Port for --serve.
    #[arg(long, default_value_t = 8080)]
    port: u16,

    /// Sounding database: a folder of Parquet files. With input files,
    /// they are added to it (same id replaces). Without input files, the
    /// stored soundings are the input. With --serve, the UI can load from
    /// and save to it.
    #[arg(long, value_name = "DIR")]
    db: Option<PathBuf>,

    /// How readings are assigned a soil behaviour type zone.
    #[arg(short, long, value_enum, default_value_t = Method::Chart)]
    method: Method,

    /// Classify with zone polygons from this CSV file
    /// (zone,description,polygon,fr,qtn) instead of the built-in chart.
    #[arg(short, long, conflicts_with = "method")]
    zones: Option<PathBuf>,

    /// Write the zone polygons in use to this CSV file.
    #[arg(long)]
    export_zones: Option<PathBuf>,

    /// Groundwater depth below ground level in m. Overrides the value in
    /// the file; defaults to 1.0 m when neither is given.
    #[arg(short = 'w', long)]
    gwl: Option<f64>,

    /// Cone net area ratio a, for qt = qc + u2 (1 - a).
    #[arg(short = 'a', long, default_value_t = 0.8)]
    area_ratio: f64,

    /// Cone factor Nkt for su = (qt - sigma_v0) / Nkt.
    #[arg(long, default_value_t = 14.0)]
    nkt: f64,

    /// Unit weight (kN/m3) of soil above the first reading, e.g. the
    /// pre-excavated zone. Defaults to the estimate at the first reading.
    #[arg(long)]
    gamma_above: Option<f64>,

    /// Minimum layer thickness in m; thinner layers are merged.
    #[arg(short = 't', long, default_value_t = 0.2)]
    min_thickness: f64,

    /// Keep soundings around this point, "X,Y" in the files' coordinates
    /// (RD metres for Dutch GEF). Use with --radius and/or --nearest.
    #[arg(long, value_name = "X,Y", value_parser = parse_xy, allow_hyphen_values = true)]
    near: Option<(f64, f64)>,

    /// With --near: keep soundings within this distance (m).
    #[arg(long, requires = "near")]
    radius: Option<f64>,

    /// With --near: keep the N closest soundings.
    #[arg(long, requires = "near")]
    nearest: Option<usize>,

    /// Keep soundings inside this box, "XMIN,YMIN,XMAX,YMAX".
    #[arg(long, value_name = "XMIN,YMIN,XMAX,YMAX", value_parser = parse_bbox, allow_hyphen_values = true)]
    bbox: Option<(f64, f64, f64, f64)>,

    /// Section line as "X,Y;X,Y[;X,Y...]" in the files' coordinates. Keeps
    /// the soundings within --section-width of the line, projects them
    /// onto it and lists them in order along the line.
    #[arg(long, value_name = "X,Y;X,Y", value_parser = parse_line, allow_hyphen_values = true)]
    section: Option<Line>,

    /// With --section: largest distance from the line (m), each side.
    #[arg(long, default_value_t = 25.0, requires = "section")]
    section_width: f64,

    /// Write locations with layer summaries as GeoJSON (WGS84 points).
    #[arg(long)]
    geojson: Option<PathBuf>,

    /// Write interpreted readings and layers of all selected soundings as
    /// points.parquet and layers.parquet in this folder.
    #[arg(long, value_name = "DIR")]
    parquet_out: Option<PathBuf>,

    /// Write per-reading results to this CSV file (single sounding only).
    #[arg(short, long)]
    output: Option<PathBuf>,

    /// Write the layer table to this CSV file (single sounding only).
    #[arg(short, long)]
    layers: Option<PathBuf>,
}

fn parse_numbers<const N: usize>(s: &str) -> Result<[f64; N], String> {
    let v: Vec<f64> = s
        .split(',')
        .map(|p| {
            p.trim()
                .parse::<f64>()
                .map_err(|_| format!("'{p}' is not a number"))
        })
        .collect::<Result<_, _>>()?;
    v.try_into()
        .map_err(|_| format!("expected {N} comma-separated numbers"))
}

fn parse_xy(s: &str) -> Result<(f64, f64), String> {
    parse_numbers::<2>(s).map(|[x, y]| (x, y))
}

fn parse_bbox(s: &str) -> Result<(f64, f64, f64, f64), String> {
    let [x0, y0, x1, y1] = parse_numbers::<4>(s)?;
    if x0 > x1 || y0 > y1 {
        return Err("box minimum must not exceed its maximum".into());
    }
    Ok((x0, y0, x1, y1))
}

fn parse_line(s: &str) -> Result<Line, String> {
    let line: Line = s.split(';').map(parse_xy).collect::<Result<_, _>>()?;
    if line.len() < 2 || geo::polyline_length(&line) == 0.0 {
        return Err("a section line needs at least two different points".into());
    }
    Ok(line)
}

/// One interpreted sounding.
struct Analysis {
    path: PathBuf,
    sounding: Sounding,
    gwl: f64,
    gwl_source: &'static str,
    points: Vec<Point>,
    layers: Vec<Layer>,
    /// Distance to the --near point.
    distance: Option<f64>,
    /// Position on the --section line.
    projection: Option<Projection>,
}

impl Analysis {
    fn name(&self) -> String {
        sounding_name(&self.path, &self.sounding)
    }
}

/// The sounding's test id, or the file name without extension.
fn sounding_name(path: &Path, sounding: &Sounding) -> String {
    sounding.id.clone().unwrap_or_else(|| {
        path.file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default()
    })
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Files named directly are taken as they are; folders contribute their
/// .gef files in name order.
fn expand_inputs(inputs: &[PathBuf]) -> io::Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    for input in inputs {
        if input.is_dir() {
            let mut found: Vec<PathBuf> = std::fs::read_dir(input)?
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| {
                    p.is_file()
                        && p.extension()
                            .and_then(|e| e.to_str())
                            .is_some_and(|e| e.eq_ignore_ascii_case("gef"))
                })
                .collect();
            found.sort();
            files.extend(found);
        } else {
            files.push(input.clone());
        }
    }
    Ok(files)
}

fn run(cli: Cli) -> Result<(), Box<dyn std::error::Error>> {
    let classifier = match (&cli.zones, cli.method) {
        (Some(path), _) => {
            let text = std::fs::read_to_string(path)?;
            Classifier::Chart(ZoneChart::from_csv(&path.display().to_string(), &text)?)
        }
        (None, Method::Chart) => Classifier::Chart(ZoneChart::robertson_1990()),
        (None, Method::Ic) => Classifier::Ic,
    };
    if let Some(path) = &cli.export_zones {
        let Classifier::Chart(chart) = &classifier else {
            return Err("--export-zones needs a chart, not --method ic".into());
        };
        std::fs::write(path, chart.to_csv())?;
        println!("Zone polygons written to {}", path.display());
    }
    let store = cli
        .db
        .as_deref()
        .map(Store::open)
        .transpose()
        .map_err(|e| e.to_string())?;
    if cli.serve {
        return server::serve(cli.port, &classifier, store);
    }
    if cli.inputs.is_empty() && store.is_none() {
        return Ok(());
    }

    // Gather soundings: from files (a single unreadable file is fatal, in a
    // batch it is reported and skipped), or from the database when no files
    // are given. Database readings are fetched after selection.
    let mut read: Vec<(PathBuf, Sounding)> = Vec::new();
    let mut failed = 0;
    let from_db = cli.inputs.is_empty();
    if let (true, Some(store)) = (from_db, &store) {
        for e in store.list().map_err(|e| e.to_string())? {
            read.push((PathBuf::from(e.file), e.sounding));
        }
        if read.is_empty() {
            return Err(format!("the database in {} is empty", store.dir().display()).into());
        }
    } else {
        let files = expand_inputs(&cli.inputs)?;
        if files.is_empty() {
            return Err("no .gef files found in the given folder(s)".into());
        }
        for path in &files {
            match read_file(path) {
                Ok(s) => read.push((path.clone(), s)),
                Err(e) if files.len() == 1 => {
                    return Err(format!("{}: {e}", path.display()).into());
                }
                Err(e) => {
                    failed += 1;
                    eprintln!("skipped {}: {e}", path.display());
                }
            }
        }
        if let Some(store) = &store {
            let items: Vec<(String, String, &Sounding)> = read
                .iter()
                .map(|(p, s)| (sounding_name(p, s), file_name(p), s))
                .collect();
            let sum = store.import(&items).map_err(|e| e.to_string())?;
            println!(
                "Database {}: {} added, {} replaced, {} soundings in total\n",
                store.dir().display(),
                sum.added,
                sum.replaced,
                sum.total
            );
        }
    }
    let n_sources = read.len() + failed;

    // Spatial selection, then the section line.
    let filter = SpatialFilter {
        near: cli.near,
        radius: cli.radius,
        nearest: cli.nearest,
        bbox: cli.bbox,
    };
    if filter.near.is_some() && filter.radius.is_none() && filter.nearest.is_none() {
        return Err("--near needs --radius and/or --nearest".into());
    }
    let locations: Vec<_> = read.iter().map(|(_, s)| location_of(s)).collect();
    let unlocated = locations.iter().filter(|l| l.is_none()).count();
    let mut selected: Vec<(usize, Option<f64>, Option<Projection>)> = filter
        .select(&locations)
        .into_iter()
        .map(|(i, d)| (i, d, None))
        .collect();
    if let Some(line) = &cli.section {
        let candidates: Vec<_> = selected.iter().map(|s| locations[s.0]).collect();
        selected = geo::section_along_line(&candidates, line, cli.section_width)
            .into_iter()
            .map(|(k, p)| (selected[k].0, selected[k].1, Some(p)))
            .collect();
    }
    if filter.is_active() || cli.section.is_some() {
        let codes: std::collections::BTreeSet<u32> = selected
            .iter()
            .filter_map(|s| locations[s.0].map(|l| l.crs_code))
            .collect();
        if codes.len() > 1 {
            eprintln!(
                "warning: the selected soundings use different coordinate systems; raw x/y values were compared"
            );
        }
    }

    let mut slots: Vec<Option<(PathBuf, Sounding)>> = read.into_iter().map(Some).collect();
    if let (true, Some(store)) = (from_db, &store) {
        let ids: Vec<String> = selected
            .iter()
            .filter_map(|s| slots[s.0].as_ref().and_then(|(_, s)| s.id.clone()))
            .collect();
        let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
        let mut readings = store.readings(&ids).map_err(|e| e.to_string())?;
        for s in &selected {
            if let Some((_, sounding)) = slots[s.0].as_mut() {
                let id = sounding.id.clone().unwrap_or_default();
                sounding.readings = readings.remove(&id).unwrap_or_default();
            }
        }
        selected.retain(|s| {
            slots[s.0]
                .as_ref()
                .is_some_and(|(_, s)| !s.readings.is_empty())
        });
    }
    if selected.is_empty() {
        println!("{n_sources} soundings read, none selected");
        return Ok(());
    }

    let analyses: Vec<Analysis> = selected
        .iter()
        .map(|&(i, distance, projection)| {
            let (path, sounding) = slots[i].take().expect("each index selected once");
            let (gwl, gwl_source) = match (cli.gwl, sounding.groundwater_depth) {
                (Some(g), _) => (g, "command line"),
                (None, Some(g)) => (g, "file"),
                (None, None) => (1.0, "default, set with --gwl"),
            };
            let settings = Settings {
                groundwater_depth: gwl,
                area_ratio: cli.area_ratio,
                nkt: cli.nkt,
                gamma_above: cli.gamma_above,
            };
            let points = interpret(&sounding.readings, &settings, &classifier)
                .map_err(|e| format!("{}: {e}", path.display()))?;
            let layers = build_layers(&points, cli.min_thickness).map_err(|e| e.to_string())?;
            Ok(Analysis {
                path,
                sounding,
                gwl,
                gwl_source,
                points,
                layers,
                distance,
                projection,
            })
        })
        .collect::<Result<_, String>>()?;

    let stdout = io::stdout();
    let mut out = stdout.lock();
    if analyses.len() == 1 && n_sources == 1 && cli.section.is_none() {
        print_detail(&mut out, &analyses[0], &cli, &classifier)?;
    } else {
        print_overview(
            &mut out,
            &analyses,
            n_sources,
            failed,
            unlocated,
            &filter,
            &cli,
            &classifier,
        )?;
    }

    if cli.output.is_some() || cli.layers.is_some() {
        let [a] = analyses.as_slice() else {
            return Err(format!(
                "--output and --layers write one sounding, but {} are selected; use --parquet-out or --geojson for a batch",
                analyses.len()
            )
            .into());
        };
        if let Some(path) = &cli.output {
            let mut w = BufWriter::new(File::create(path)?);
            write_points_csv(&mut w, &a.points, &classifier)?;
            w.flush()?;
            writeln!(out, "\nPer-reading results written to {}", path.display())?;
        }
        if let Some(path) = &cli.layers {
            let mut w = BufWriter::new(File::create(path)?);
            write_layers_csv(&mut w, &a.layers, &classifier)?;
            w.flush()?;
            writeln!(out, "Layer table written to {}", path.display())?;
        }
    }

    if let Some(dir) = &cli.parquet_out {
        let names: Vec<String> = analyses.iter().map(Analysis::name).collect();
        let items: Vec<store::Interpreted<'_>> = analyses
            .iter()
            .zip(names)
            .map(|(a, n)| {
                (
                    n,
                    a.sounding.ground_level,
                    a.points.as_slice(),
                    a.layers.as_slice(),
                )
            })
            .collect();
        let (n_points, n_layers) =
            store::write_interpreted(dir, &items, &classifier).map_err(|e| e.to_string())?;
        writeln!(
            out,
            "\n{n_points} readings and {n_layers} layers written to points.parquet and layers.parquet in {}",
            dir.display()
        )?;
    }

    if let Some(path) = &cli.geojson {
        let (written, skipped) =
            write_geojson(path, &analyses, cli.section.as_deref(), &classifier)?;
        writeln!(out, "\n{written} soundings written to {}", path.display())?;
        if skipped > 0 {
            writeln!(
                out,
                "{skipped} left out of the GeoJSON: no location, or not in RD so no WGS84 position"
            )?;
        }
    }
    Ok(())
}

fn print_detail(
    out: &mut impl Write,
    a: &Analysis,
    cli: &Cli,
    classifier: &Classifier,
) -> io::Result<()> {
    let s = &a.sounding;
    let first = &a.points[0];
    let last = &a.points[a.points.len() - 1];
    writeln!(out, "File          : {}", a.path.display())?;
    if let Some(id) = &s.id {
        writeln!(out, "Test ID       : {id}")?;
    }
    if let Some(loc) = &location_of(s) {
        write!(
            out,
            "Location      : x {:.2}, y {:.2} ({})",
            loc.x,
            loc.y,
            loc.crs_name()
        )?;
        if let Some((lat, lon)) = loc.wgs84() {
            write!(out, " = {lat:.6} N, {lon:.6} E")?;
        }
        writeln!(out)?;
    }
    if let Some(gl) = s.ground_level {
        writeln!(out, "Ground level  : {gl:+.2} m (datum from file)")?;
    }
    writeln!(
        out,
        "Readings      : {} from {:.2} to {:.2} m ({} skipped)",
        a.points.len(),
        first.depth,
        last.depth,
        s.skipped_rows
    )?;
    writeln!(
        out,
        "Groundwater   : {:.2} m below ground level ({})",
        a.gwl, a.gwl_source
    )?;
    let has_u2 = a.points.iter().any(|p| p.u2.is_some());
    writeln!(
        out,
        "Pore pressure : {}",
        if has_u2 {
            format!("u2 present, qt corrected with a = {:.2}", cli.area_ratio)
        } else {
            "no u2, qt taken as qc".to_string()
        }
    )?;
    writeln!(out, "Classified by : {}", classifier.name())?;
    if let Classifier::Chart(chart) = classifier {
        let (fr0, fr1, q0, q1) = chart.limits();
        let outside = a
            .points
            .iter()
            .filter(|p| p.fr < fr0 || p.fr > fr1 || p.qtn < q0 || p.qtn > q1)
            .count();
        if outside > 0 {
            writeln!(
                out,
                "                {outside} readings plot outside the chart and take the zone at its edge"
            )?;
        }
    }
    writeln!(out)?;
    write_layer_table(out, &a.layers, s.ground_level, classifier)
}

#[allow(clippy::too_many_arguments)]
fn print_overview(
    out: &mut impl Write,
    analyses: &[Analysis],
    n_sources: usize,
    failed: usize,
    unlocated: usize,
    filter: &SpatialFilter,
    cli: &Cli,
    classifier: &Classifier,
) -> io::Result<()> {
    write!(
        out,
        "{n_sources} soundings read, {} selected",
        analyses.len()
    )?;
    if failed > 0 {
        write!(out, ", {failed} unreadable")?;
    }
    if (filter.is_active() || cli.section.is_some()) && unlocated > 0 {
        write!(out, ", {unlocated} without a location left out")?;
    }
    writeln!(out)?;
    if let Some((x, y)) = filter.near {
        writeln!(out, "Sorted by distance to x {x:.2}, y {y:.2}")?;
    }
    if let Some(line) = &cli.section {
        writeln!(
            out,
            "Section line {:.1} m long: soundings within {:.1} m, in order along the line (L/R = left/right of its direction)",
            geo::polyline_length(line),
            cli.section_width
        )?;
    }
    writeln!(out, "Classified by : {}", classifier.name())?;
    writeln!(out)?;

    let opt =
        |v: Option<f64>, d: usize| v.map(|x| format!("{x:.d$}")).unwrap_or_else(|| "-".into());
    let with_dist = filter.near.is_some();
    let with_section = cli.section.is_some();
    write!(
        out,
        "{:<14} {:>10} {:>10} {:>10} {:>9} {:>7} {:>6} {:>6} {:>6}",
        "sounding", "x", "y", "lat", "lon", "GL", "end", "GWL", "layers"
    )?;
    if with_dist {
        write!(out, " {:>8}", "dist m")?;
    }
    if with_section {
        write!(out, " {:>8} {:>8}", "chain m", "offset m")?;
    }
    writeln!(out, "  thickest layer")?;
    for a in analyses {
        let loc = location_of(&a.sounding);
        let wgs = loc.and_then(|l| l.wgs84());
        write!(
            out,
            "{:<14} {:>10} {:>10} {:>10} {:>9} {:>7} {:>6.2} {:>6.2} {:>6}",
            a.name(),
            opt(loc.map(|l| l.x), 1),
            opt(loc.map(|l| l.y), 1),
            opt(wgs.map(|w| w.0), 6),
            opt(wgs.map(|w| w.1), 6),
            opt(a.sounding.ground_level, 2),
            a.points.last().map(|p| p.depth).unwrap_or(0.0),
            a.gwl,
            a.layers.len()
        )?;
        if with_dist {
            write!(out, " {:>8}", opt(a.distance, 1))?;
        }
        if let (true, Some(p)) = (with_section, a.projection) {
            let side = if p.offset >= 0.0 { "L" } else { "R" };
            write!(out, " {:>8.1} {:>6.1} {side}", p.chainage, p.offset.abs())?;
        }
        let thickest = a.layers.iter().max_by(|x, y| {
            x.thickness()
                .partial_cmp(&y.thickness())
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        match thickest {
            Some(l) => writeln!(
                out,
                "  {:.1}-{:.1} m {}",
                l.top,
                l.bottom,
                classifier.description(l.zone)
            )?,
            None => writeln!(out)?,
        }
    }
    Ok(())
}

/// Returns (soundings written, soundings skipped for lack of a WGS84 position).
fn write_geojson(
    path: &Path,
    analyses: &[Analysis],
    section: Option<&[(f64, f64)]>,
    classifier: &Classifier,
) -> io::Result<(usize, usize)> {
    let r = |v: f64, d: i32| (v * 10f64.powi(d)).round() / 10f64.powi(d);
    let mut features = Vec::new();
    for a in analyses {
        let Some((loc, (lat, lon))) =
            location_of(&a.sounding).and_then(|l| l.wgs84().map(|w| (l, w)))
        else {
            continue;
        };
        let gl = a.sounding.ground_level;
        let layers: Vec<_> = a
            .layers
            .iter()
            .map(|l| {
                json!({
                    "top": r(l.top, 2), "bottom": r(l.bottom, 2),
                    "top_level": gl.map(|g| r(g - l.top, 2)),
                    "bottom_level": gl.map(|g| r(g - l.bottom, 2)),
                    "zone": l.zone, "description": classifier.description(l.zone),
                    "qc_MPa": r(l.qc / 1000.0, 2), "Rf_pct": r(l.rf, 1), "Ic": r(l.ic, 2),
                    "gamma_kN_m3": r(l.gamma, 1), "Dr_pct": l.dr.map(|v| r(v, 0)),
                    "phi_deg": l.phi.map(|v| r(v, 1)), "su_kPa": l.su.map(|v| r(v, 0)),
                    "OCR": l.ocr.map(|v| r(v, 1)),
                })
            })
            .collect();
        let end = a.points.last().map(|p| p.depth).unwrap_or(0.0);
        features.push(feature(
            lat,
            lon,
            json!({
                "id": a.name(),
                "file": file_name(&a.path),
                "x": loc.x, "y": loc.y, "crs": loc.crs_name(),
                "ground_level": gl,
                "end_depth": r(end, 2),
                "end_level": gl.map(|g| r(g - end, 2)),
                "groundwater_depth": a.gwl,
                "groundwater_source": a.gwl_source,
                "classifier": classifier.name(),
                "section_chainage": a.projection.map(|p| r(p.chainage, 2)),
                "section_offset": a.projection.map(|p| r(p.offset, 2)),
                "n_layers": a.layers.len(),
                "layers": layers,
            }),
        ));
    }
    let written = features.len();
    // The section line itself, when it lies in RD and can be converted.
    if let Some(line) = section.filter(|l| l.iter().all(|&(x, y)| geo::rd_in_bounds(x, y))) {
        let coords: Vec<_> = line
            .iter()
            .map(|&(x, y)| {
                let (lat, lon) = geo::rd_to_wgs84(x, y);
                json!([r(lon, 7), r(lat, 7)])
            })
            .collect();
        features.push(json!({
            "type": "Feature",
            "geometry": { "type": "LineString", "coordinates": coords },
            "properties": { "id": "section line", "length_m": r(geo::polyline_length(line), 2) },
        }));
    }
    let text =
        serde_json::to_string_pretty(&feature_collection(features)).map_err(io::Error::other)?;
    std::fs::write(path, text)?;
    Ok((written, analyses.len() - written))
}

/// A GeoJSON point feature (RFC 7946, WGS84 longitude/latitude).
fn feature(lat: f64, lon: f64, properties: Value) -> Value {
    let round = |v: f64| (v * 1e7).round() / 1e7;
    json!({
        "type": "Feature",
        "geometry": { "type": "Point", "coordinates": [round(lon), round(lat)] },
        "properties": properties,
    })
}

fn feature_collection(features: Vec<Value>) -> Value {
    json!({ "type": "FeatureCollection", "features": features })
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}
