//! The server set up as a real install is: the first admin from the one-time setup code, the cars brought in from
//! a made-up TeslaMate backup (each made a new car), and each car's CAN Bridge given an upload token from that car's
//! own page. Also the imports the chaos sends (a TeslaMate backup, TeslaFi months, a Sentry Six Manager CAN export):
//! the same resumable upload the Import page uses.

use crate::http::{Resp, Web};
use crate::util::{Res, Stop, nap};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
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
    let made = expect(&web.send("POST", "/api/v1/imports", body).await?, "making the import")?;
    let id = made["id"].as_str().ok_or("the import has no id")?.to_string();
    let chunk = made["chunk_max_bytes"].as_u64().unwrap_or(900_000).clamp(64 * 1024, 4 << 20) as usize;
    for (i, (_, path)) in files.iter().enumerate() {
        let url =
            if files.len() == 1 { format!("/api/v1/imports/{id}") } else { format!("/api/v1/imports/{id}/files/{i}") };
        let mut f = std::fs::File::open(path).map_err(|e| e.to_string())?;
        let total = f.metadata().map_err(|e| e.to_string())?.len();
        let mut off = 0u64;
        let mut buf = vec![0u8; chunk];
        while off < total {
            if crate::util::stopped(stop) {
                return Err("stopped".into());
            }
            let n = read_full(&mut f, &mut buf)?;
            if n == 0 {
                break;
            }
            let part = &buf[..n];
            let sha = hex::encode(Sha256::digest(part));
            let mut tries = 0;
            loop {
                let h = [
                    ("Content-Type", "application/offset+octet-stream".to_string()),
                    ("Upload-Offset", off.to_string()),
                    ("Upload-Length", total.to_string()),
                    ("Upload-SHA256", sha.clone()),
                ];
                // (a stored chunk gives its request back to the address's rate: not paced)
                match web.raw("PATCH", &url, part, &h, false, Duration::from_secs(120)).await {
                    Ok(r) if r.ok() => break,
                    Ok(r) if r.status == 429 || r.status == 503 => {
                        tokio::time::sleep(r.retry_after().unwrap_or(Duration::from_secs(2))).await;
                    }
                    Ok(r) if r.status == 401 => web.sign_in().await?,
                    Ok(r) => return Err(format!("import chunk at {off}: {} {} {}", r.status, r.code(), r.short())),
                    Err(e) if tries < 30 => {
                        let _ = e;
                        tokio::time::sleep(Duration::from_secs(2)).await;
                    }
                    Err(e) => return Err(e),
                }
                tries += 1;
                if tries > 60 {
                    return Err(format!("import chunk at {off}: gave up"));
                }
            }
            off += n as u64;
        }
    }
    Ok(id)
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
}
