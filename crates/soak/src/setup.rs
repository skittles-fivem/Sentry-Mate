//! The server set up as a real install is: the first admin from the one-time setup code, the cars brought in from
//! a made-up TeslaMate backup (each made a new car), and each car's CAN Bridge given an upload token from that car's
//! own page. Also the imports the chaos sends (a TeslaMate backup, TeslaFi months, a Sentry Six Manager CAN export):
//! the same resumable upload the Import page uses.

use crate::http::{Resp, Web};
use crate::util::{Res, Stop, nap};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub async fn first_admin(web: &Web, keys: &Path) -> Res<()> {
    let file = keys.join("SETUP-CODE.txt");
    let t0 = Instant::now();
    let code = loop {
        if let Ok(t) = std::fs::read_to_string(&file)
            && !t.trim().is_empty()
        {
            break t.trim().to_string();
        }
        if t0.elapsed() > Duration::from_secs(120) {
            return Err(format!("no setup code in {} after 120 s", file.display()));
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    };
    let r = web
        .send("POST", "/api/v1/setup", json!({ "code": code, "name": web.name(), "password": web.password() }))
        .await?;
    if !r.ok() {
        return Err(format!("setup: {} {}", r.status, r.short()));
    }
    Ok(())
}

fn expect(r: &Resp, what: &str) -> Res<Value> {
    if r.ok() { Ok(r.json()) } else { Err(format!("{what}: {} {} {}", r.status, r.code(), r.short())) }
}

/// Uploads files as one import (one file, or TeslaFi's several), as the Import page does: its id.
pub async fn upload_import(web: &Web, files: &[(String, PathBuf)], stop: &Stop) -> Res<String> {
    let mut sizes = Vec::new();
    for (name, path) in files {
        let n = std::fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?.len();
        sizes.push(json!({ "name": name, "bytes_total": n }));
    }
    let body = if files.len() == 1 { sizes.first().cloned().unwrap_or(Value::Null) } else { json!({ "files": sizes }) };
    // (a refused connection sent nothing: the server is down for a restart, so it is asked again once it is back)
    let t0 = std::time::Instant::now();
    let mut sent = web.send("POST", "/api/v1/imports", body.clone()).await;
    while let Err(e) = &sent
        && e.contains("Connection refused")
        && t0.elapsed() < Duration::from_secs(180)
        && !crate::util::nap(&mut stop.clone(), Duration::from_millis(500)).await
    {
        sent = web.send("POST", "/api/v1/imports", body.clone()).await;
    }
    let made = expect(&sent?, "making the import")?;
    let id = made["id"].as_str().ok_or("the import has no id")?.to_string();
    let chunk = made["chunk_max_bytes"].as_u64().unwrap_or(900_000).clamp(64 * 1024, 4 << 20) as usize;
    for (i, (_, path)) in files.iter().enumerate() {
        let index = (files.len() > 1).then_some(i);
        upload_file(web, &id, index, path, chunk, stop).await?;
    }
    Ok(id)
}

/// How many times one file's upload goes back to where the server has it (`409 wrong_offset`: a restart dropped a
/// stored chunk's answer, or lost the end of what it had) before it is given up.
const RESYNCS_MAX: u32 = 30;

/// One file of an import sent in chunks (`index`: which of several, None: the only one), from where the server has
/// it, as the Import page sends it: a chunk is read at its offset, the next one is at the offset the server answers,
/// and on `409 wrong_offset` the upload goes on from the offset the server is at (its answer's `error.offset`, its
/// `Upload-Offset` header, else the import's `uploaded_bytes`). On `409 not_uploading` (and a `wrong_offset` that
/// names no offset, once the import has moved on) the file is done when the server has it whole and the import has
/// gone on to be checked (the stored last chunk moved it on, its answer lost to a restart), else it is an error. A
/// read of the import with no answer (a restart) or busy (`503`, `429`) is waited out and the chunk sent again,
/// whose 409 has the import read again, within the same caps.
async fn upload_file(web: &Web, id: &str, index: Option<usize>, path: &Path, chunk: usize, stop: &Stop) -> Res<()> {
    let url = match index {
        None => format!("/api/v1/imports/{id}"),
        Some(i) => format!("/api/v1/imports/{id}/files/{i}"),
    };
    let mut f = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let total = f.metadata().map_err(|e| e.to_string())?.len();
    let mut off = 0u64;
    let mut buf = vec![0u8; chunk];
    let (mut tries, mut resyncs) = (0u32, 0u32);
    while off < total {
        if crate::util::stopped(stop) {
            return Err("stopped".into());
        }
        f.seek(SeekFrom::Start(off)).map_err(|e| e.to_string())?;
        let want = usize::try_from(total - off).map_or(chunk, |left| left.min(chunk));
        let n = read_full(&mut f, &mut buf[..want])?;
        if n == 0 {
            return Err(format!("{}: ended at byte {off} of {total}", path.display()));
        }
        let part = &buf[..n];
        let sha = hex::encode(Sha256::digest(part));
        let h = [
            ("Content-Type", "application/offset+octet-stream".to_string()),
            ("Upload-Offset", off.to_string()),
            ("Upload-Length", total.to_string()),
            ("Upload-SHA256", sha),
        ];
        // (a stored chunk gives its request back to the address's rate: not paced)
        match web.raw("PATCH", &url, part, &h, false, Duration::from_secs(120)).await {
            Ok(r) if r.ok() => {
                // where the server has it now (else the bytes just sent on from here)
                let sent = off + n as u64;
                off = r.json()["offset"].as_u64().filter(|&at| at > off && at <= total).unwrap_or(sent);
                tries = 0;
                continue;
            }
            Ok(r) if r.status == 429 || r.status == 503 => {
                tokio::time::sleep(r.retry_after().unwrap_or(Duration::from_secs(2))).await;
            }
            Ok(r) if r.status == 401 => web.sign_in().await?,
            Ok(r) if r.status == 409 && (r.code() == "wrong_offset" || r.code() == "not_uploading") => {
                resyncs += 1;
                if resyncs > RESYNCS_MAX {
                    return Err(format!("import chunk at {off}: the server moved the offset {RESYNCS_MAX} times"));
                }
                let told = if r.code() == "wrong_offset" { told_offset(&r) } else { None };
                let at = match told {
                    Some(at) => at,
                    None => match uploaded_bytes(web, id, index, total).await {
                        Ok(Have::At(at)) => at,
                        // whole, and the import gone on (a restart dropped the last chunk's answer): done
                        Ok(Have::Whole) => return Ok(()),
                        Ok(Have::Later(wait)) => {
                            tokio::time::sleep(wait).await;
                            tries += 1;
                            if tries > 60 {
                                return Err(format!("import chunk at {off}: gave up reading the import"));
                            }
                            continue;
                        }
                        Err(e) => {
                            return Err(format!("import chunk at {off}: {} {} ({e})", r.status, r.code()));
                        }
                    },
                };
                if at > total {
                    return Err(format!("import chunk at {off}: the server is at byte {at} of {total}"));
                }
                off = at;
                tries = 0;
                continue;
            }
            Ok(r) => return Err(format!("import chunk at {off}: {} {} {}", r.status, r.code(), r.short())),
            // (the server restarting: the chunk is sent again, and a 409 says where the server is if it was stored)
            Err(_) if tries < 30 => tokio::time::sleep(Duration::from_secs(2)).await,
            Err(e) => return Err(e),
        }
        tries += 1;
        if tries > 60 {
            return Err(format!("import chunk at {off}: gave up"));
        }
    }
    Ok(())
}

/// The offset a `409 wrong_offset` names: its `error.offset`, else its `Upload-Offset` header.
fn told_offset(r: &Resp) -> Option<u64> {
    r.json()["error"]["offset"].as_u64().or_else(|| r.header("upload-offset").and_then(|v| v.trim().parse().ok()))
}

/// The steps an import goes on to once its upload is whole (`failed` is not one: it is an error).
const PAST_UPLOADING: [&str; 4] = ["checking", "ready", "importing", "done"];

/// What the import says of a file's upload ([`uploaded_bytes`]).
enum Have {
    /// The server has this many bytes of it and takes chunks from there.
    At(u64),
    /// Whole, and the import gone on past `uploading`.
    Whole,
    /// No answer (the server restarting) or busy (`503`, `429`): read it again after this.
    Later(Duration),
}

/// The bytes of a file (`index`, None: the only one; `total` bytes) the server has, from the import: `Whole` once
/// the upload is whole and the import has gone on past `uploading` (the stored last chunk moved it on, its answer
/// lost to a restart); `Later` when the import could not be read just now; an error when it takes no chunks
/// otherwise (abandoned, failed), or another answer.
async fn uploaded_bytes(web: &Web, id: &str, index: Option<usize>, total: u64) -> Res<Have> {
    let r = match web.get(&format!("/api/v1/imports/{id}")).await {
        Ok(r) if r.status == 429 || r.status == 503 => {
            return Ok(Have::Later(r.retry_after().unwrap_or(Duration::from_secs(2))));
        }
        Ok(r) => r,
        Err(_) => return Ok(Have::Later(Duration::from_secs(2))),
    };
    let j = expect(&r, "the import")?;
    let at = match index {
        None => j["uploaded_bytes"].as_u64(),
        Some(i) => j["files"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|x| x["index"].as_u64() == Some(i as u64))
            .and_then(|x| x["uploaded_bytes"].as_u64()),
    };
    let st = j["status"].as_str().unwrap_or("");
    if st == "uploading" {
        return at.map(Have::At).ok_or_else(|| format!("import {id}: no uploaded_bytes"));
    }
    let whole = at == Some(total) || j["uploaded_bytes"].as_u64().is_some_and(|b| Some(b) == j["bytes_total"].as_u64());
    if whole && PAST_UPLOADING.contains(&st) {
        return Ok(Have::Whole);
    }
    Err(format!("import {id} is {}: it takes no chunks", j["status"]))
}

fn read_full(f: &mut std::fs::File, buf: &mut [u8]) -> Res<usize> {
    let mut n = 0;
    while n < buf.len() {
        let k = f.read(&mut buf[n..]).map_err(|e| e.to_string())?;
        if k == 0 {
            break;
        }
        n += k;
    }
    Ok(n)
}

/// Waits for an import to reach one of `want` (`failed` is an error unless wanted). A restart puts an import being
/// done back to `ready` (`interrupted`): with `restart`, it is started again.
pub async fn wait_import(
    web: &Web,
    id: &str,
    want: &[&str],
    limit: Duration,
    stop: &mut Stop,
    restart: Option<&Value>,
) -> Res<Value> {
    let t0 = Instant::now();
    let mut last = Value::Null;
    loop {
        if let Ok(r) = web.get(&format!("/api/v1/imports/{id}")).await
            && r.ok()
        {
            let j = r.json();
            last = j.clone();
            let st = j["status"].as_str().unwrap_or("");
            if want.contains(&st) {
                return Ok(j);
            }
            if st == "failed" {
                return Err(format!("import {id} failed: {}", j["error"]));
            }
            if st == "ready"
                && j["error"]["code"] == "interrupted"
                && let Some(b) = restart
            {
                let _ = web.send("POST", &format!("/api/v1/imports/{id}/start"), b.clone()).await;
            }
        }
        if t0.elapsed() > limit {
            // given up: the job is deleted (an interrupted one left at ready would hold the import slot for ever),
            // and its last status kept in the failure
            let del = match web.call("DELETE", &format!("/api/v1/imports/{id}"), None, Duration::from_secs(60)).await {
                Ok(r) => r.status.to_string(),
                Err(e) => e.chars().take(60).collect(),
            };
            return Err(format!(
                "import {id}: not {want:?} after {} s (last status {}, bytes_read {}, error {}; deleted: {del})",
                limit.as_secs(),
                last["status"],
                last["bytes_read"],
                last["error"]
            ));
        }
        if nap(stop, Duration::from_secs(2)).await {
            return Err("stopped".into());
        }
    }
}

/// A made-up TeslaMate backup of `cars` cars and `days` days (seeded), written once into `dir`.
pub async fn teslamate_dump(dir: &Path, seed: u64, cars: u32, days: u32) -> Res<PathBuf> {
    let path = dir.join(format!("teslamate-s{seed}-c{cars}-d{days}.sql"));
    if path.exists() {
        return Ok(path);
    }
    let p2 = path.clone();
    tokio::task::spawn_blocking(move || -> Res<()> {
        let tmp = p2.with_extension("part");
        let f = std::fs::File::create(&tmp).map_err(|e| e.to_string())?;
        let mut w = std::io::BufWriter::new(f);
        synth::backup::dump(synth::backup::Options { seed, days, cars }, &mut w).map_err(|e| e.to_string())?;
        w.flush().map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, &p2).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())??;
    Ok(path)
}

/// A Sentry Six Manager CAN export (`.zip`) of a made-up bridge key's past logs: its path, the key and its first log
/// (to tie the key to a car before the import: see `chaos`).
pub async fn can_export(
    dir: &Path,
    seed: u64,
    car: u32,
    start_ms: u64,
    hours: u64,
) -> Res<(PathBuf, String, Option<synth::LogFile>)> {
    let path = dir.join(format!("can-export-s{seed}-car{car}.zip"));
    let sc = synth::Scenario::new(seed)
        .car(car)
        .start(start_ms)
        .days(1)
        .rates(synth::Rates::Light)
        .xz_preset(1)
        .stays_awake(true);
    let key = sc.vehicle_key();
    let (p2, k2) = (path.clone(), key.clone());
    let first = tokio::task::spawn_blocking(move || -> Res<Option<synth::LogFile>> {
        let f = std::fs::File::create(&p2).map_err(|e| e.to_string())?;
        let mut z = import::zip::ManagerZip::new(std::io::BufWriter::new(f));
        let until = start_ms + hours * 3_600_000;
        let mut listed = Vec::new();
        let mut first = None;
        for log in sc.logs() {
            if log.end_ms > until {
                break;
            }
            z.entry(&format!("{k2}/{}", log.name), &log.bytes).map_err(|e| e.to_string())?;
            z.entry(&format!("{k2}/{}", log.sidecar_name()), &log.sidecar_bytes()).map_err(|e| e.to_string())?;
            listed
                .push(json!({ "name": log.name, "startedAt": crate::util::utc(log.start_ms), "bytes": log.bytes.len(),
                                "sidecar": true, "format": log.sidecar["format"], "check": "verified" }));
            if first.is_none() {
                first = Some(log);
            }
        }
        z.entry("ids.csv", b"bus,id_hex,message,unknown,frames,hz,first_seen_utc,last_seen_utc,minutes_seen\r\n")
            .map_err(|e| e.to_string())?;
        let manifest = json!({ "vehicleKey": k2, "from": crate::util::utc(start_ms), "to": crate::util::utc(until),
                               "madeAt": crate::util::utc(until), "logs": listed, "ids": { "count": 0, "unknown": 0 },
                               "note": "made-up (soak run)" });
        z.entry("manifest.json", serde_json::to_string_pretty(&manifest).unwrap_or_default().as_bytes())
            .map_err(|e| e.to_string())?;
        let mut w = z.finish().map_err(|e| e.to_string())?;
        w.flush().map_err(|e| e.to_string())?;
        Ok(first)
    })
    .await
    .map_err(|e| e.to_string())??;
    Ok((path, key, first))
}

/// The ids of the cars here (`c1`, ...), in number order.
pub async fn car_ids(web: &Web) -> Res<Vec<String>> {
    let mut ids = Vec::new();
    let mut after: Option<String> = None;
    for _ in 0..100 {
        let path = match &after {
            Some(a) => format!("/api/v1/cars?limit=200&after={a}"),
            None => "/api/v1/cars?limit=200".to_string(),
        };
        let j = expect(&web.get(&path).await?, "the cars")?;
        for c in j["items"].as_array().into_iter().flatten() {
            if let Some(id) = c["id"].as_str() {
                ids.push(id.to_string());
            }
        }
        match j["next"].as_str() {
            Some(n) if !n.is_empty() => after = Some(n.to_string()),
            _ => break,
        }
    }
    ids.sort_by_key(|i| i.trim_start_matches('c').parse::<u64>().unwrap_or(u64::MAX));
    ids.dedup();
    Ok(ids)
}

/// `n` cars made from a made-up TeslaMate backup of `n` cars (each matched to a new car), as an owner moving from
/// TeslaMate does. Their ids.
pub async fn make_cars(web: &Web, dir: &Path, seed: u64, n: u32, days: u32, stop: &mut Stop) -> Res<Vec<String>> {
    let dump = teslamate_dump(dir, seed ^ 0x5EED, n, days).await?;
    let id = upload_import(web, &[("made-up-teslamate-fleet.sql".into(), dump)], stop).await?;
    wait_import(web, &id, &["ready"], Duration::from_secs(1800), stop, None).await?;
    let cars = expect(&web.get(&format!("/api/v1/imports/{id}/cars")).await?, "the import's cars")?;
    let items: Vec<Value> = cars["items"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|c| json!({ "tm_car": c["tm_car"], "match": "new" }))
        .collect();
    expect(&web.send("PUT", &format!("/api/v1/imports/{id}/cars"), json!({ "items": items })).await?, "matching")?;
    expect(&web.send("POST", &format!("/api/v1/imports/{id}/start"), json!({})).await?, "starting the import")?;
    wait_import(web, &id, &["done"], Duration::from_secs(3600), stop, Some(&json!({}))).await?;
    let ids = car_ids(web).await?;
    if ids.len() < n as usize {
        return Err(format!("the backup of {n} cars made {} cars", ids.len()));
    }
    Ok(ids)
}

/// An upload token made on the car's own page (its logs go to that car): the secret.
pub async fn car_token(web: &Web, car: &str) -> Res<String> {
    let j = expect(&web.send("POST", &format!("/api/v1/cars/{car}/upload-tokens"), json!({})).await?, "a car's token")?;
    j["secret"].as_str().map(str::to_string).ok_or_else(|| "no secret in the token's answer".to_string())
}

/// An upload token for a new car (Settings: Cars, "Upload tokens for a new car"): the secret.
pub async fn new_car_token(web: &Web) -> Res<String> {
    let j = expect(&web.send("POST", "/api/v1/upload-tokens", json!({})).await?, "a new car's token")?;
    j["secret"].as_str().map(str::to_string).ok_or_else(|| "no secret in the token's answer".to_string())
}

/// The CAN Bridge keys and the car each is tied to (`None`: waiting).
pub async fn can_keys(web: &Web) -> Res<Vec<(String, Option<String>)>> {
    let j = expect(&web.get("/api/v1/can-keys?limit=500").await?, "the CAN keys")?;
    let items = j["items"].as_array().or_else(|| j.as_array()).cloned().unwrap_or_default();
    Ok(items
        .iter()
        .filter_map(|k| Some((k["key"].as_str()?.to_string(), k["car"].as_str().map(str::to_string))))
        .collect())
}

/// 2024-01-01 00:00:00 UTC, s: where `synth::backup`'s dumps begin.
const BACKUP_BASE_S: i64 = 1_704_067_200;

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// `YYYY-MM-DD HH:MM:SS` at the start of `b` as seconds since 1970.
fn stamp_at(b: &[u8]) -> Option<i64> {
    let b = b.get(..19)?;
    let digits = [0, 1, 2, 3, 5, 6, 8, 9, 11, 12, 14, 15, 17, 18];
    if !digits.iter().all(|&i| b[i].is_ascii_digit())
        || (b[4], b[7], b[10], b[13], b[16]) != (b'-', b'-', b' ', b':', b':')
    {
        return None;
    }
    let n = |r: std::ops::Range<usize>| std::str::from_utf8(&b[r]).ok()?.parse::<i64>().ok();
    let days = days_from_civil(n(0..4)?, n(5..7)?, n(8..10)?);
    Some(days * 86_400 + n(11..13)? * 3600 + n(14..16)? * 60 + n(17..19)?)
}

/// Every `YYYY-MM-DD HH:MM:SS` in a line moved by `by_s` seconds (a fraction after it stays).
pub fn shift_times(line: &str, by_s: i64) -> String {
    let b = line.as_bytes();
    let mut out = String::with_capacity(line.len());
    let mut i = 0;
    let mut copied = 0;
    while i + 19 <= b.len() {
        if (i == 0 || !b[i - 1].is_ascii_digit())
            && let Some(t) = stamp_at(&b[i..])
        {
            out.push_str(&line[copied..i]);
            let ms = u64::try_from((t + by_s).max(0) * 1000).unwrap_or(0);
            out.push_str(&crate::util::utc(ms).replace('T', " ").replace('Z', ""));
            i += 19;
            copied = i;
            continue;
        }
        i += 1;
    }
    out.push_str(&line[copied..]);
    out
}

/// A made-up TeslaMate backup of `cars` cars and `days` days (seeded), its times moved so that it ends at `end_ms`
/// (its last day the day before it), written once into `dir`.
pub async fn teslamate_dump_ending(dir: &Path, seed: u64, cars: u32, days: u32, end_ms: u64) -> Res<PathBuf> {
    let base = teslamate_dump(dir, seed, cars, days).await?;
    let path = dir.join(format!("teslamate-s{seed}-c{cars}-d{days}-to{}.sql", end_ms / 1000));
    let by_s = (end_ms / 1000) as i64 - (BACKUP_BASE_S + i64::from(days) * 86_400);
    let (p2, b2) = (path.clone(), base.clone());
    tokio::task::spawn_blocking(move || -> Res<()> {
        use std::io::BufRead;
        let r = std::io::BufReader::new(std::fs::File::open(&b2).map_err(|e| e.to_string())?);
        let mut w = std::io::BufWriter::new(std::fs::File::create(&p2).map_err(|e| e.to_string())?);
        for line in r.lines() {
            let line = line.map_err(|e| e.to_string())?;
            w.write_all(shift_times(&line, by_s).as_bytes()).map_err(|e| e.to_string())?;
            w.write_all(b"\n").map_err(|e| e.to_string())?;
        }
        w.flush().map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())??;
    let _ = std::fs::remove_file(&base);
    Ok(path)
}

/// Made-up TeslaFi monthly CSVs: the `months` up to the month of `now_ms`, its rows after `now_ms` left out.
pub async fn teslafi_months_ending(dir: &Path, seed: u64, months: u32, now_ms: u64) -> Res<Vec<(String, PathBuf)>> {
    let dir = dir.to_path_buf();
    tokio::task::spawn_blocking(move || -> Res<Vec<(String, PathBuf)>> {
        let now_text = crate::util::utc(now_ms).replace('T', " ").replace('Z', "");
        let (y0, m0) = {
            let t = &now_text;
            (t[0..4].parse::<i32>().unwrap_or(2026), t[5..7].parse::<i32>().unwrap_or(1))
        };
        let mut tf = synth::backup::Teslafi::new(seed);
        let mut out = Vec::new();
        let months = months.max(1) as i32;
        for i in 0..months {
            let k = y0 * 12 + (m0 - 1) - (months - 1 - i);
            let (y, m) = (k.div_euclid(12), (k.rem_euclid(12) + 1) as u32);
            let name = format!("TeslaFi{m}{y}.csv");
            let path = dir.join(format!("teslafi-s{seed}-{name}"));
            let text = tf.month(y, m);
            let kept: String = text
                .split_inclusive("\r\n")
                .enumerate()
                .filter(|(n, l)| {
                    *n == 0 || l.split(',').nth(1).is_none_or(|d| d.get(..19).is_none_or(|d| d <= &now_text[..19]))
                })
                .map(|(_, l)| l)
                .collect();
            std::fs::write(&path, kept.as_bytes()).map_err(|e| e.to_string())?;
            out.push((name, path));
        }
        Ok(out)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Imports `files` into `car` (every imported car merged into it), as the Import page does, and waits for it.
pub async fn import_into(web: &Web, files: &[(String, PathBuf)], car: &str, start: Value, stop: &mut Stop) -> Res<()> {
    let id = upload_import(web, files, stop).await?;
    wait_import(web, &id, &["ready"], Duration::from_secs(3600), stop, None).await?;
    let cars = expect(&web.get(&format!("/api/v1/imports/{id}/cars")).await?, "the import's cars")?;
    let items: Vec<Value> = cars["items"]
        .as_array()
        .into_iter()
        .flatten()
        .take(1)
        .map(|x| json!({ "tm_car": x["tm_car"], "match": car }))
        .collect();
    expect(&web.send("PUT", &format!("/api/v1/imports/{id}/cars"), json!({ "items": items })).await?, "matching")?;
    expect(&web.send("POST", &format!("/api/v1/imports/{id}/start"), start.clone()).await?, "starting the import")?;
    wait_import(web, &id, &["done"], Duration::from_secs(4 * 3600), stop, Some(&start)).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dumps_times_move_and_nothing_else() {
        assert_eq!(stamp_at(b"2024-01-01 00:00:00"), Some(BACKUP_BASE_S));
        let line = "17\t2024-01-01 07:12:33.5\t2024-01-02 23:59:59\t2024.2.7 abc\t12";
        let moved = shift_times(line, 86_400 + 1);
        assert_eq!(moved, "17\t2024-01-02 07:12:34.5\t2024-01-04 00:00:00\t2024.2.7 abc\t12");
        assert_eq!(shift_times("no times here", 5), "no times here");
    }

    use crate::util::lk;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};

    /// The smallest chunk the upload sends: the stub's.
    const CHUNK: usize = 64 * 1024;

    /// Where the stub tells a client the upload's offset on `409 wrong_offset`.
    #[derive(Clone, Copy)]
    enum Told {
        Body,
        Header,
        /// Neither: only `GET` of the import has it.
        Nowhere,
    }

    /// A stub of the server's resumable upload of one file: what it has, and the PATCHes it was sent.
    struct Stub {
        stored: Vec<u8>,
        /// Each PATCH's `Upload-Offset` and its answer's status (0: none, the connection dropped).
        patches: Vec<(u64, u16)>,
        /// PATCHes (by number) whose chunk is stored but whose answer is lost (a restart dropped the connection).
        drop_answer: Vec<usize>,
        /// After this PATCH's answer the server has only this many bytes (a restart lost the rest).
        lose_after: Option<(usize, usize)>,
        told: Told,
        gets: u32,
        /// The answers to the first GETs (by number): 0 drops the connection (a restart), else that status.
        get_fails: Vec<u16>,
        /// The import's status: `uploading` until the file is whole, then `whole` (as the server's last chunk
        /// moves it on to `checking`); a chunk sent once it is not `uploading` is `409 not_uploading`.
        status: &'static str,
        whole: &'static str,
        /// The file's length (from the PATCHes' `Upload-Length`).
        total: u64,
    }

    impl Stub {
        fn new(told: Told) -> Stub {
            Stub {
                stored: Vec::new(),
                patches: Vec::new(),
                drop_answer: Vec::new(),
                lose_after: None,
                told,
                gets: 0,
                get_fails: Vec::new(),
                status: "uploading",
                whole: "checking",
                total: 0,
            }
        }
    }

    fn reply(status: u16, extra: &str, body: &Value) -> Option<String> {
        let b = body.to_string();
        Some(format!(
            "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{extra}Connection: close\r\n\r\n{b}",
            b.len()
        ))
    }

    /// The stub's answer (None: the connection dropped without one).
    fn answer(
        stub: &Mutex<Stub>,
        method: &str,
        path: &str,
        headers: &[(String, String)],
        body: &[u8],
    ) -> Option<String> {
        let mut st = lk(stub);
        let h = |k: &str| headers.iter().find(|(n, _)| n == k).map_or("", |(_, v)| v.as_str()).to_string();
        match (method, path) {
            ("POST", "/api/v1/imports") => {
                reply(201, "", &json!({ "id": "i1", "status": "uploading", "chunk_max_bytes": CHUNK }))
            }
            ("GET", "/api/v1/imports/i1") => {
                let n = st.gets as usize;
                st.gets += 1;
                match st.get_fails.get(n) {
                    Some(0) => return None,
                    Some(&s) => {
                        let e = json!({ "error": { "code": "restarting", "message": "Try again soon." } });
                        return reply(s, "Retry-After: 0\r\n", &e);
                    }
                    None => {}
                }
                let j = json!({
                    "id": "i1", "status": st.status, "uploaded_bytes": st.stored.len(), "bytes_total": st.total,
                });
                reply(200, "", &j)
            }
            ("PATCH", "/api/v1/imports/i1") => {
                let n = st.patches.len();
                let off: u64 = h("upload-offset").parse().unwrap_or(u64::MAX);
                st.total = h("upload-length").parse().unwrap_or(0);
                let have = st.stored.len() as u64;
                // (the status before the offset, as the server checks them)
                if st.status != "uploading" {
                    st.patches.push((off, 409));
                    let e = json!({ "error": { "code": "not_uploading", "message": "It takes no chunks." } });
                    return reply(409, "", &e);
                }
                if off != have {
                    st.patches.push((off, 409));
                    let e = json!({ "error": { "code": "wrong_offset", "message": "Send from where the upload is." } });
                    return match st.told {
                        Told::Body => reply(
                            409,
                            "",
                            &json!({ "error": { "code": "wrong_offset", "message": "Send from there.", "offset": have } }),
                        ),
                        Told::Header => reply(409, &format!("Upload-Offset: {have}\r\n"), &e),
                        Told::Nowhere => reply(409, "", &e),
                    };
                }
                if hex::encode(Sha256::digest(body)) != h("upload-sha256") {
                    st.patches.push((off, 422));
                    return reply(422, "", &json!({ "error": { "code": "checksum_mismatch" } }));
                }
                st.stored.extend_from_slice(body);
                if st.stored.len() as u64 == st.total {
                    st.status = st.whole;
                }
                if st.drop_answer.contains(&n) {
                    st.patches.push((off, 0));
                    return None;
                }
                st.patches.push((off, 200));
                let at = st.stored.len();
                if let Some((k, keep)) = st.lose_after
                    && k == n
                {
                    st.stored.truncate(keep);
                }
                reply(200, "", &json!({ "id": "i1", "status": "uploading", "offset": at }))
            }
            _ => reply(404, "", &json!({ "error": { "code": "not_found" } })),
        }
    }

    type Request = (String, String, Vec<(String, String)>, Vec<u8>);

    async fn read_request<R: AsyncRead + Unpin>(s: &mut R) -> Option<Request> {
        let mut raw = Vec::new();
        let mut buf = [0u8; 16384];
        let at = loop {
            if let Some(p) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                break p + 4;
            }
            let n = s.read(&mut buf).await.ok()?;
            if n == 0 {
                return None;
            }
            raw.extend_from_slice(&buf[..n]);
        };
        let head = String::from_utf8_lossy(&raw[..at]).into_owned();
        let mut lines = head.split("\r\n");
        let mut first = lines.next()?.split(' ');
        let (method, path) = (first.next()?.to_string(), first.next()?.to_string());
        let headers: Vec<(String, String)> = lines
            .filter_map(|l| l.split_once(':'))
            .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string()))
            .collect();
        let len =
            headers.iter().find(|(k, _)| k == "content-length").and_then(|(_, v)| v.parse::<usize>().ok()).unwrap_or(0);
        let mut body = raw[at..].to_vec();
        while body.len() < len {
            let n = s.read(&mut buf).await.ok()?;
            if n == 0 {
                return None;
            }
            body.extend_from_slice(&buf[..n]);
        }
        Some((method, path, headers, body))
    }

    /// The stub over TLS on a free localhost port: the port.
    async fn serve(stub: Arc<Mutex<Stub>>) -> u16 {
        let made = rcgen::generate_simple_self_signed(vec!["localhost".to_string()]).unwrap();
        let cert = made.cert.der().clone();
        let key = rustls::pki_types::PrivateKeyDer::Pkcs8(made.key_pair.serialize_der().into());
        let cfg = rustls::ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![cert], key)
            .unwrap();
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(cfg));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((tcp, _)) = listener.accept().await {
                let (acceptor, stub) = (acceptor.clone(), stub.clone());
                tokio::spawn(async move {
                    let Ok(mut s) = acceptor.accept(tcp).await else { return };
                    let Some((method, path, headers, body)) = read_request(&mut s).await else { return };
                    // (no answer: the connection is dropped, as a restart drops it)
                    if let Some(a) = answer(&stub, &method, &path, &headers, &body) {
                        let _ = s.write_all(a.as_bytes()).await;
                        let _ = s.shutdown().await;
                    }
                });
            }
        });
        port
    }

    /// A made-up file of `len` bytes uploaded to the stub: the upload's result, the stub after it, the file's bytes.
    async fn upload_to(stub: Stub, name: &str, len: usize) -> (Res<String>, Stub, Vec<u8>) {
        let stub = Arc::new(Mutex::new(stub));
        let port = serve(stub.clone()).await;
        let (tls, _pin) = crate::http::client().unwrap();
        let web = Web::new(tls, port, "made-up-admin", "made-up-password", 1000.0);
        let bytes: Vec<u8> = (0..len).map(|i| (i.wrapping_mul(31) ^ (i >> 9)) as u8).collect();
        let path = std::env::temp_dir().join(format!("soak-upload-{}-{name}.bin", std::process::id()));
        std::fs::write(&path, &bytes).unwrap();
        let (_tx, stop) = tokio::sync::watch::channel(false);
        let got = upload_import(&web, &[("made-up.sql".into(), path.clone())], &stop).await;
        let _ = std::fs::remove_file(&path);
        let st = std::mem::replace(&mut *lk(&stub), Stub::new(Told::Body));
        (got, st, bytes)
    }

    #[tokio::test]
    async fn a_chunk_stored_but_its_answer_lost_goes_on_from_where_the_server_has_it() {
        // the first chunk stored, its answer lost to a restart: sent again at 0, the server answers 409 with where it
        // is (one chunk on), and the upload goes on from there
        let mut stub = Stub::new(Told::Body);
        stub.drop_answer = vec![0];
        let (got, st, bytes) = upload_to(stub, "dropped", 3 * CHUNK + 1234).await;
        assert_eq!(got.as_deref(), Ok("i1"));
        assert!(st.stored == bytes, "the server has the file's bytes, in order");
        let c = CHUNK as u64;
        assert_eq!(st.patches, vec![(0, 0), (0, 409), (c, 200), (2 * c, 200), (3 * c, 200)]);
    }

    #[tokio::test]
    async fn an_offset_off_the_chunk_grid_is_sought_and_the_bytes_from_there_sent() {
        // after the second chunk's answer the server has less than it said (a restart lost the end), told in the
        // Upload-Offset header only: the upload goes back to there, off the chunk grid, and sends the bytes from it
        let mut stub = Stub::new(Told::Header);
        stub.lose_after = Some((1, CHUNK + 4321));
        let (got, st, bytes) = upload_to(stub, "lost", 3 * CHUNK + 1234).await;
        assert_eq!(got.as_deref(), Ok("i1"));
        assert!(st.stored == bytes, "the server has the file's bytes, in order");
        let c = CHUNK as u64;
        assert_eq!(st.patches, vec![(0, 200), (c, 200), (2 * c, 409), (c + 4321, 200), (2 * c + 4321, 200)]);
    }

    #[tokio::test]
    async fn a_wrong_offset_told_nowhere_is_read_from_the_import() {
        let mut stub = Stub::new(Told::Nowhere);
        stub.drop_answer = vec![1];
        let (got, st, bytes) = upload_to(stub, "asked", 3 * CHUNK).await;
        assert_eq!(got.as_deref(), Ok("i1"));
        assert!(st.stored == bytes, "the server has the file's bytes, in order");
        let c = CHUNK as u64;
        assert_eq!(st.patches, vec![(0, 200), (c, 0), (c, 409), (2 * c, 200)]);
        assert_eq!(st.gets, 1);
    }

    #[tokio::test]
    async fn the_import_read_after_a_409_with_no_answer_or_busy_is_read_again() {
        // a chunk stored, its answer lost, the 409 naming no offset: the GET of the import then gets no answer (a
        // second restart) and next a 503 and a 429; each is waited out and the chunk sent again, and the upload
        // goes on from where the server has it
        let mut stub = Stub::new(Told::Nowhere);
        stub.drop_answer = vec![1];
        stub.get_fails = vec![0, 503, 429];
        let (got, st, bytes) = upload_to(stub, "busy", 3 * CHUNK).await;
        assert_eq!(got.as_deref(), Ok("i1"));
        assert!(st.stored == bytes, "the server has the file's bytes, in order");
        let c = CHUNK as u64;
        assert_eq!(st.patches, vec![(0, 200), (c, 0), (c, 409), (c, 409), (c, 409), (2 * c, 200)]);
        // (the 429 is asked again inside the client's own call, which then has the answer)
        assert_eq!(st.gets, 4);
    }

    #[tokio::test]
    async fn the_last_chunks_answer_lost_once_the_import_is_checking_is_done() {
        // the last chunk stored (the import moved on to checking), its answer lost to a restart: sent again, the
        // server answers 409 not_uploading, the import says it has the file whole, and the upload is done
        let mut stub = Stub::new(Told::Body);
        stub.drop_answer = vec![3];
        let (got, st, bytes) = upload_to(stub, "last", 3 * CHUNK + 1234).await;
        assert_eq!(got.as_deref(), Ok("i1"));
        assert!(st.stored == bytes, "the server has exactly the file's bytes");
        let c = CHUNK as u64;
        assert_eq!(st.patches, vec![(0, 200), (c, 200), (2 * c, 200), (3 * c, 0), (3 * c, 409)]);
        assert_eq!(st.gets, 1);
        assert_eq!(st.status, "checking");
    }

    #[tokio::test]
    async fn the_last_chunks_answer_lost_once_the_import_failed_is_an_error() {
        // the same, but the import failed (abandoned): the upload is an error, not done
        let mut stub = Stub::new(Told::Body);
        stub.drop_answer = vec![1];
        stub.whole = "failed";
        let (got, st, _) = upload_to(stub, "failed", 2 * CHUNK).await;
        let e = got.expect_err("a failed import's upload is an error");
        assert!(e.contains("not_uploading") && e.contains("failed"), "{e}");
        let c = CHUNK as u64;
        assert_eq!(st.patches, vec![(0, 200), (c, 0), (c, 409)]);
    }
}
