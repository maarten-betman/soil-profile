//! Local web UI: a small HTTP server on localhost serving one page and a
//! JSON interpretation endpoint.

use std::collections::HashMap;
use std::io::{Cursor, Read};
use std::sync::{Arc, Mutex};

use cpt_interp::interp::{Settings, interpret};
use cpt_interp::layers::build_layers;
use cpt_interp::output::{write_layers_csv, write_points_csv};
use cpt_interp::parse::{Sounding, parse_text};
use cpt_interp::zones::Classifier;
use serde_json::{Value, json};
use soil_profile_store::{Store, location_of};
use soil_profile::correlate::{Params, Span, correlate};
use tiny_http::{Header, Method, Request, Response, Server};

const INDEX_HTML: &str = include_str!("ui.html");
const LEAFLET_JS: &str = include_str!("../vendor/leaflet.js");
const LEAFLET_CSS: &str = include_str!("../vendor/leaflet.css");
const EXAMPLES: [(&str, &str); 5] = [
    (
        "CPT-01.gef",
        include_str!("../../../examples/site/CPT-01.gef"),
    ),
    (
        "CPT-02.gef",
        include_str!("../../../examples/site/CPT-02.gef"),
    ),
    (
        "CPT-03.gef",
        include_str!("../../../examples/site/CPT-03.gef"),
    ),
    (
        "CPT-04.gef",
        include_str!("../../../examples/site/CPT-04.gef"),
    ),
    (
        "CPT-05.gef",
        include_str!("../../../examples/site/CPT-05.gef"),
    ),
];
const MAX_UPLOAD: u64 = 20 * 1024 * 1024;
const WORKERS: usize = 4;

type Reply = Response<Cursor<Vec<u8>>>;

fn reply(status: u16, content_type: &str, body: impl Into<Vec<u8>>) -> Reply {
    let header = Header::from_bytes("Content-Type", content_type).expect("static header");
    Response::from_data(body)
        .with_status_code(status)
        .with_header(header)
}

fn json_reply(status: u16, value: Value) -> Reply {
    reply(status, "application/json", value.to_string())
}

/// State shared by the worker threads.
struct Shared {
    classifier: Classifier,
    /// The Parquet store, when the server was started with --db. The lock
    /// serialises imports, which rewrite the files.
    store: Option<Mutex<Store>>,
}

/// Serve the UI on 127.0.0.1 until the process is stopped.
pub fn serve(
    port: u16,
    classifier: &Classifier,
    store: Option<Store>,
) -> Result<(), Box<dyn std::error::Error>> {
    let addr = format!("127.0.0.1:{port}");
    let server = Server::http(&addr).map_err(|e| format!("cannot listen on {addr}: {e}"))?;
    println!("soil-profile UI running at http://{addr}  (Ctrl+C to stop)");
    if let Some(store) = &store {
        println!("Database: {}", store.dir().display());
    }

    // A few workers, so one slow request does not hold up the others.
    let server = Arc::new(server);
    let shared = Arc::new(Shared {
        classifier: classifier.clone(),
        store: store.map(Mutex::new),
    });
    let workers: Vec<_> = (0..WORKERS)
        .map(|_| {
            let server = Arc::clone(&server);
            let shared = Arc::clone(&shared);
            std::thread::spawn(move || {
                for request in server.incoming_requests() {
                    handle(request, &shared);
                }
            })
        })
        .collect();
    for worker in workers {
        let _ = worker.join();
    }
    Ok(())
}

/// Decode %XX and + in a query value.
fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' => {
                let hex = b
                    .get(i + 1..i + 3)
                    .and_then(|h| std::str::from_utf8(h).ok());
                match hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
                    Some(v) => {
                        out.push(v);
                        i += 3;
                    }
                    None => {
                        out.push(b'%');
                        i += 1;
                    }
                }
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn query_params(query: &str) -> HashMap<&str, String> {
    query
        .split('&')
        .filter_map(|kv| kv.split_once('='))
        .map(|(k, v)| (k, percent_decode(v)))
        .collect()
}

fn read_body(request: &mut Request) -> Result<String, Reply> {
    let mut body = Vec::new();
    match request
        .as_reader()
        .take(MAX_UPLOAD + 1)
        .read_to_end(&mut body)
    {
        Ok(n) if n as u64 > MAX_UPLOAD => Err(json_reply(
            413,
            json!({ "error": "file is larger than 20 MB" }),
        )),
        Ok(_) => Ok(String::from_utf8_lossy(&body).into_owned()),
        Err(e) => Err(json_reply(400, json!({ "error": e.to_string() }))),
    }
}

fn bad_request(e: impl ToString) -> Reply {
    json_reply(400, json!({ "error": e.to_string() }))
}

fn lock(store: &Mutex<Store>) -> std::sync::MutexGuard<'_, Store> {
    // A panic while holding the lock leaves the files as they were on disk.
    store.lock().unwrap_or_else(|e| e.into_inner())
}

fn handle(mut request: Request, shared: &Shared) {
    let url = request.url().to_string();
    let (path, query) = url.split_once('?').unwrap_or((&url, ""));
    let params = query_params(query);
    let response = match (request.method(), path) {
        (Method::Get, "/") => reply(200, "text/html; charset=utf-8", INDEX_HTML),
        (Method::Get, "/leaflet.js") => reply(200, "text/javascript; charset=utf-8", LEAFLET_JS),
        (Method::Get, "/leaflet.css") => reply(200, "text/css; charset=utf-8", LEAFLET_CSS),
        (Method::Get, "/api/example") => {
            let files: Vec<Value> = EXAMPLES
                .iter()
                .map(|(name, text)| json!({ "name": name, "text": text }))
                .collect();
            json_reply(200, Value::Array(files))
        }
        // What is in the database (empty and disabled without --db).
        (Method::Get, "/api/db") => match &shared.store {
            None => json_reply(200, json!({ "enabled": false, "soundings": [] })),
            Some(store) => {
                let store = lock(store);
                match store.list() {
                    Ok(list) => {
                        let rows: Vec<Value> = list
                            .iter()
                            .map(|e| {
                                json!({
                                    "id": e.id, "file": e.file, "readings": e.n_readings,
                                    "depth_end": e.depth_end,
                                    "x": e.sounding.location.map(|l| l.x),
                                    "y": e.sounding.location.map(|l| l.y),
                                })
                            })
                            .collect();
                        json_reply(
                            200,
                            json!({ "enabled": true, "dir": store.dir().display().to_string(), "soundings": rows }),
                        )
                    }
                    Err(e) => bad_request(e),
                }
            }
        },
        // Add an opened file to the database; the body is the file's text.
        (Method::Post, "/api/db/import") => match (&shared.store, read_body(&mut request)) {
            (None, _) => bad_request("the server was started without --db"),
            (_, Err(reply)) => reply,
            (Some(store), Ok(text)) => {
                let name = params.get("name").cloned().unwrap_or_default();
                match parse_text(&text) {
                    Err(e) => bad_request(e),
                    Ok(sounding) => {
                        let stem = name.rsplit_once('.').map(|(a, _)| a).unwrap_or(&name);
                        let id = sounding.id.clone().unwrap_or_else(|| stem.to_string());
                        if id.is_empty() {
                            bad_request("the sounding has no id and no file name")
                        } else {
                            match lock(store).import(&[(id.clone(), name, &sounding)]) {
                                Ok(sum) => json_reply(
                                    200,
                                    json!({ "id": id, "added": sum.added, "replaced": sum.replaced, "total": sum.total }),
                                ),
                                Err(e) => bad_request(e),
                            }
                        }
                    }
                }
            }
        },
        // Interpret a sounding: from the database with ?db_id=, otherwise
        // from the file text in the body.
        (Method::Post, "/api/interpret") => {
            let sounding = match (params.get("db_id"), &shared.store) {
                (Some(id), Some(store)) => match lock(store).load(id) {
                    Ok(Some(s)) if !s.readings.is_empty() => Ok(s),
                    Ok(_) => Err(bad_request(format!("{id} is not in the database"))),
                    Err(e) => Err(bad_request(e)),
                },
                (Some(_), None) => Err(bad_request("the server was started without --db")),
                (None, _) => {
                    read_body(&mut request).and_then(|text| parse_text(&text).map_err(bad_request))
                }
            };
            match sounding {
                Err(reply) => reply,
                Ok(sounding) => match interpret_json(sounding, &params, &shared.classifier) {
                    Ok(v) => json_reply(200, v),
                    Err(e) => bad_request(e),
                },
            }
        }
        // Connect the layers of neighbouring section columns. Body:
        // {"columns": [[[top, bottom, ic], ...], ...]}, positions measured
        // downwards from a common datum.
        (Method::Post, "/api/correlate") => match read_body(&mut request) {
            Err(reply) => reply,
            Ok(text) => match correlate_json(&text) {
                Ok(v) => json_reply(200, v),
                Err(e) => bad_request(e),
            },
        },
        _ => reply(404, "text/plain", "not found"),
    };
    // A client that went away is not an error worth stopping for.
    let _ = request.respond(response);
}

fn correlate_json(text: &str) -> Result<Value, String> {
    let body: Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
    let columns = body["columns"]
        .as_array()
        .ok_or("expected {\"columns\": [...]}")?;
    let mut stacks: Vec<Vec<Span>> = Vec::with_capacity(columns.len());
    for column in columns {
        let mut stack = Vec::new();
        for layer in column
            .as_array()
            .ok_or("a column must be a list of layers")?
        {
            let num = |k: usize| {
                layer
                    .get(k)
                    .and_then(Value::as_f64)
                    .filter(|v| v.is_finite())
            };
            match (num(0), num(1), num(2)) {
                (Some(top), Some(bottom), Some(ic)) => stack.push(Span { top, bottom, ic }),
                _ => return Err("a layer must be [top, bottom, ic]".into()),
            }
        }
        stacks.push(stack);
    }
    let params = Params::default();
    let pairs: Vec<Value> = stacks
        .windows(2)
        .map(|w| {
            let bands: Vec<Value> = correlate(&w[0], &w[1], &params)
                .iter()
                .map(|b| {
                    json!({
                        "a": b.a, "b": b.b,
                        "a_top": r(b.a_top, 3), "a_bottom": r(b.a_bottom, 3),
                        "b_top": r(b.b_top, 3), "b_bottom": r(b.b_bottom, 3),
                    })
                })
                .collect();
            Value::Array(bands)
        })
        .collect();
    Ok(json!({ "pairs": pairs }))
}

/// Round to `d` decimals so the JSON stays compact.
fn r(x: f64, d: i32) -> f64 {
    let k = 10f64.powi(d);
    (x * k).round() / k
}

fn ro(x: Option<f64>, d: i32) -> Option<f64> {
    x.map(|v| r(v, d))
}

fn interpret_json(
    sounding: Sounding,
    params: &HashMap<&str, String>,
    classifier: &Classifier,
) -> Result<Value, String> {
    let number = |key: &str, default: f64, min: f64, max: f64| -> Result<f64, String> {
        match params.get(key).filter(|v| !v.is_empty()) {
            None => Ok(default),
            Some(v) => v
                .parse::<f64>()
                .ok()
                .filter(|x| x.is_finite() && *x >= min && *x <= max)
                .ok_or_else(|| format!("{key} must be a number between {min} and {max}")),
        }
    };

    let requested_gwl = params.get("gwl").filter(|v| !v.is_empty());
    let (gwl, gwl_source) = match (requested_gwl, sounding.groundwater_depth) {
        (Some(_), _) => (number("gwl", 1.0, -100.0, 1000.0)?, "set here"),
        (None, Some(g)) => (g, "from file"),
        (None, None) => (1.0, "default"),
    };
    let settings = Settings {
        groundwater_depth: gwl,
        area_ratio: number("area_ratio", 0.8, 0.0, 1.0)?,
        nkt: number("nkt", 14.0, 1.0, 100.0)?,
        gamma_above: None,
    };
    let min_thickness = number("min_thickness", 0.2, 0.0, 1000.0)?;

    let points = interpret(&sounding.readings, &settings, classifier).map_err(|e| e.to_string())?;
    let layers = build_layers(&points, min_thickness).map_err(|e| e.to_string())?;

    let col = |f: &dyn Fn(&cpt_interp::interp::Point) -> Value| -> Value {
        Value::Array(points.iter().map(f).collect())
    };
    let points_json = json!({
        "depth": col(&|p| json!(r(p.depth, 3))),
        "qc": col(&|p| json!(r(p.qc / 1000.0, 3))),
        "fs": col(&|p| json!(r(p.fs, 1))),
        "u2": col(&|p| json!(ro(p.u2, 1))),
        "rf": col(&|p| json!(r(p.rf, 2))),
        "ic": col(&|p| json!(r(p.ic, 3))),
        "qtn": col(&|p| json!(r(p.qtn, 2))),
        "fr": col(&|p| json!(r(p.fr, 3))),
        "zone": col(&|p| json!(p.zone)),
        "gamma": col(&|p| json!(r(p.gamma, 1))),
        "sv_eff": col(&|p| json!(r(p.sigma_v0_eff, 1))),
    });

    let layers_json: Vec<Value> = layers
        .iter()
        .map(|l| {
            json!({
                "top": r(l.top, 2), "bottom": r(l.bottom, 2), "zone": l.zone,
                "description": classifier.description(l.zone),
                "qc": r(l.qc / 1000.0, 2), "rf": r(l.rf, 1), "ic": r(l.ic, 2),
                "gamma": r(l.gamma, 1), "dr": ro(l.dr, 0), "phi": ro(l.phi, 1),
                "su": ro(l.su, 0), "ocr": ro(l.ocr, 1),
            })
        })
        .collect();

    let mut outside = 0;
    let chart_json = match classifier {
        Classifier::Chart(chart) => {
            let (fr0, fr1, q0, q1) = chart.limits();
            outside = points
                .iter()
                .filter(|p| p.fr < fr0 || p.fr > fr1 || p.qtn < q0 || p.qtn > q1)
                .count();
            let polygons: Vec<Value> = chart
                .polygons()
                .iter()
                .map(|p| {
                    let pts: Vec<Value> = p
                        .vertices()
                        .map(|(x, y)| json!([r(x, 5), r(y, 4)]))
                        .collect();
                    json!({ "zone": p.zone, "pts": pts })
                })
                .collect();
            json!({ "limits": [fr0, fr1, q0, q1], "polygons": polygons })
        }
        Classifier::Ic => Value::Null,
    };
    let mut zone_ids: Vec<u8> = points.iter().map(|p| p.zone).collect();
    if let Classifier::Chart(chart) = classifier {
        zone_ids.extend(chart.polygons().iter().map(|p| p.zone));
    }
    zone_ids.sort_unstable();
    zone_ids.dedup();
    let zones: serde_json::Map<String, Value> = zone_ids
        .iter()
        .map(|z| (z.to_string(), json!(classifier.description(*z))))
        .collect();

    let mut points_csv = Vec::new();
    let mut layers_csv = Vec::new();
    write_points_csv(&mut points_csv, &points, classifier).map_err(|e| e.to_string())?;
    write_layers_csv(&mut layers_csv, &layers, classifier).map_err(|e| e.to_string())?;

    let location = location_of(&sounding).map(|loc| {
        let wgs = loc.wgs84();
        json!({
            "crs_code": loc.crs_code, "crs": loc.crs_name(), "x": loc.x, "y": loc.y,
            "lat": wgs.map(|w| w.0), "lon": wgs.map(|w| w.1),
        })
    });

    Ok(json!({
        "meta": {
            "id": sounding.id,
            "ground_level": sounding.ground_level,
            "location": location,
            "pre_excavation": sounding.pre_excavation,
            "readings": points.len(),
            "skipped": sounding.skipped_rows,
            "depth_min": points.first().map(|p| p.depth),
            "depth_max": points.last().map(|p| p.depth),
            "gwl": gwl,
            "gwl_source": gwl_source,
            "has_u2": points.iter().any(|p| p.u2.is_some()),
            "classifier": classifier.name(),
            "outside_chart": outside,
        },
        "points": points_json,
        "layers": layers_json,
        "chart": chart_json,
        "zones": zones,
        "points_csv": String::from_utf8_lossy(&points_csv),
        "layers_csv": String::from_utf8_lossy(&layers_csv),
    }))
}
