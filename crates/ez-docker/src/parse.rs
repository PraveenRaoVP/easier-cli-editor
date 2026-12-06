//! Parsing `--format json` output of docker and podman.
//!
//! The two engines differ in shape: docker prints one JSON object per line with string fields
//! (`"Names":"web"`, `"Labels":"a=b,c=d"`, `"Ports":"0.0.0.0:80->80/tcp"`), podman prints a JSON
//! array with typed fields (`"Names":["web"]`, `"Labels":{"a":"b"}`, `"Ports":[{...}]`). Field
//! lookups below therefore accept several spellings and value types.

use serde_json::Value;

use crate::{Container, ContainerState, Health, Image, Inspect, Mount, Network, Port, Result, Stats, Volume};

/// Parse JSON lines (docker), a JSON array (podman) or any mix of concatenated JSON values into a
/// flat list of records. Empty output is an empty list.
pub fn parse_json_records(out: &str) -> Result<Vec<Value>> {
    let mut records = Vec::new();
    for v in serde_json::Deserializer::from_str(out).into_iter::<Value>() {
        match v? {
            Value::Array(items) => records.extend(items),
            Value::Null => {}
            other => records.push(other),
        }
    }
    Ok(records)
}

/// Look up the first present key: exact match first, then case-insensitive.
fn field<'a>(v: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    let obj = v.as_object()?;
    for k in keys {
        if let Some(x) = obj.get(*k).filter(|x| !x.is_null()) {
            return Some(x);
        }
    }
    for k in keys {
        if let Some((_, x)) = obj.iter().find(|(name, x)| name.eq_ignore_ascii_case(k) && !x.is_null()) {
            return Some(x);
        }
    }
    None
}

fn scalar(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn s(v: &Value, keys: &[&str]) -> String {
    field(v, keys).and_then(scalar).unwrap_or_default()
}

fn opt_s(v: &Value, keys: &[&str]) -> Option<String> {
    field(v, keys).and_then(scalar).filter(|s| !s.is_empty())
}

fn int(v: &Value, keys: &[&str]) -> Option<i64> {
    match field(v, keys)? {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

fn boolean(v: &Value, keys: &[&str]) -> bool {
    match field(v, keys) {
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => s.eq_ignore_ascii_case("true"),
        _ => false,
    }
}

/// An array of strings, or a comma-separated string.
fn strings(v: &Value, keys: &[&str]) -> Vec<String> {
    match field(v, keys) {
        Some(Value::Array(items)) => items.iter().filter_map(scalar).collect(),
        Some(Value::String(s)) => s.split(',').map(str::trim).filter(|s| !s.is_empty()).map(str::to_string).collect(),
        _ => Vec::new(),
    }
}

/// A `{"k":"v"}` object, or docker's `k=v,k2=v2` string. Commas inside values are ambiguous in
/// the string form; a piece without `=` is treated as a continuation of the previous value.
fn labels(v: &Value, keys: &[&str]) -> Vec<(String, String)> {
    match field(v, keys) {
        Some(Value::Object(m)) => m.iter().map(|(k, v)| (k.clone(), scalar(v).unwrap_or_default())).collect(),
        Some(Value::String(s)) => parse_label_string(s),
        _ => Vec::new(),
    }
}

fn parse_label_string(s: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for piece in s.split(',') {
        match piece.split_once('=') {
            Some((k, v)) if !k.is_empty() && !k.contains(' ') => out.push((k.to_string(), v.to_string())),
            _ => match out.last_mut() {
                Some((_, v)) => {
                    v.push(',');
                    v.push_str(piece);
                }
                None if !piece.is_empty() => out.push((piece.to_string(), String::new())),
                None => {}
            },
        }
    }
    out
}

fn percent(v: &Value, keys: &[&str]) -> Option<f64> {
    match field(v, keys)? {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().trim_end_matches('%').trim().parse().ok(),
        _ => None,
    }
}

fn split_proto(s: &str) -> (&str, String) {
    match s.split_once('/') {
        Some((p, proto)) => (p, proto.to_string()),
        None => (s, "tcp".to_string()),
    }
}

/// `8000-8001` or `80`.
fn port_range(s: &str) -> Option<(u16, u16)> {
    match s.split_once('-') {
        Some((a, b)) => Some((a.trim().parse().ok()?, b.trim().parse().ok()?)),
        None => {
            let p = s.trim().parse().ok()?;
            Some((p, p))
        }
    }
}

/// Parse docker's port column: `0.0.0.0:8080->80/tcp, [::]:8080->80/tcp, 9000/tcp`.
/// Ranges (`0.0.0.0:8000-8001->8000-8001/tcp`) are expanded.
pub fn parse_ports(s: &str) -> Vec<Port> {
    let mut out = Vec::new();
    for item in s.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let (host, cont) = match item.split_once("->") {
            Some((h, c)) => (Some(h), c),
            None => (None, item),
        };
        let (cport, protocol) = split_proto(cont);
        let Some((c0, c1)) = port_range(cport) else { continue };
        let (ip, h) = match host.and_then(|h| h.rsplit_once(':')) {
            Some((ip, hp)) => (Some(ip.trim_start_matches('[').trim_end_matches(']').to_string()), port_range(hp)),
            None => (None, host.and_then(port_range)),
        };
        for i in 0..=(c1.saturating_sub(c0)) {
            out.push(Port {
                host_ip: ip.clone().filter(|s| !s.is_empty()),
                host_port: h.map(|(h0, _)| h0.saturating_add(i)),
                container_port: c0.saturating_add(i),
                protocol: protocol.clone(),
            });
        }
    }
    out
}

/// Ports from a docker string, a podman array (`host_ip`, `host_port`, `container_port`, `range`,
/// `protocol`) or compose `Publishers` (`URL`, `PublishedPort`, `TargetPort`, `Protocol`).
fn ports(v: &Value, keys: &[&str]) -> Vec<Port> {
    match field(v, keys) {
        Some(Value::String(s)) => parse_ports(s),
        Some(Value::Array(items)) => {
            let mut out = Vec::new();
            for p in items {
                let Some(cport) = int(p, &["container_port", "TargetPort", "PrivatePort"]) else { continue };
                let hport = int(p, &["host_port", "PublishedPort", "PublicPort"]).filter(|&h| h > 0);
                let range = int(p, &["range"]).unwrap_or(1).clamp(1, 1024);
                let ip = opt_s(p, &["host_ip", "URL", "IP"]);
                let protocol = opt_s(p, &["protocol", "Type"]).unwrap_or_else(|| "tcp".into());
                for i in 0..range {
                    out.push(Port {
                        host_ip: if hport.is_some() { ip.clone() } else { None },
                        host_port: hport.map(|h| (h + i) as u16),
                        container_port: (cport + i) as u16,
                        protocol: protocol.clone(),
                    });
                }
            }
            out
        }
        _ => Vec::new(),
    }
}

/// Days since 1970-01-01 for a proleptic Gregorian date (Howard Hinnant's algorithm).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Parse `2026-11-08 08:48:36 +0530 IST` (docker) or RFC 3339 `2026-11-08T08:48:36.123+05:30`.
pub(crate) fn parse_timestamp(s: &str) -> Option<i64> {
    let s = s.trim();
    let date = s.get(..10)?;
    let mut dp = date.split('-');
    let (y, mo, d): (i64, i64, i64) = (dp.next()?.parse().ok()?, dp.next()?.parse().ok()?, dp.next()?.parse().ok()?);
    let rest = s.get(11..)?;
    let time = rest.get(..8)?;
    let mut tp = time.split(':');
    let (h, mi, se): (i64, i64, i64) = (tp.next()?.parse().ok()?, tp.next()?.parse().ok()?, tp.next()?.parse().ok()?);
    // Offset: first `+`, `-` or `Z` after the time.
    let after = rest[8..].trim_start_matches(|c: char| c == '.' || c.is_ascii_digit()).trim_start();
    let offset = if after.starts_with('Z') {
        0
    } else if let Some(sign) = after.chars().next().filter(|c| *c == '+' || *c == '-') {
        let digits: String = after[1..].chars().filter(|c| c.is_ascii_digit()).take(4).collect();
        let (oh, om) = (digits.get(..2)?.parse::<i64>().ok()?, digits.get(2..4).unwrap_or("0").parse::<i64>().ok()?);
        let off = oh * 3600 + om * 60;
        if sign == '-' { -off } else { off }
    } else {
        0
    };
    Some(days_from_civil(y, mo, d) * 86_400 + h * 3600 + mi * 60 + se - offset)
}

/// Parse a human size like `964MB`, `1.5GiB`, `0B` into bytes.
pub(crate) fn parse_size(s: &str) -> Option<u64> {
    let s = s.trim();
    let split = s.find(|c: char| !(c.is_ascii_digit() || c == '.')).unwrap_or(s.len());
    let (num, unit) = s.split_at(split);
    let n: f64 = num.parse().ok()?;
    let mult = match unit.trim().to_ascii_lowercase().as_str() {
        "" | "b" => 1.0,
        "kb" | "k" => 1e3,
        "mb" | "m" => 1e6,
        "gb" | "g" => 1e9,
        "tb" | "t" => 1e12,
        "kib" => 1024.0,
        "mib" => 1024.0 * 1024.0,
        "gib" => 1024.0 * 1024.0 * 1024.0,
        "tib" => 1024.0 * 1024.0 * 1024.0 * 1024.0,
        _ => return None,
    };
    Some((n * mult) as u64)
}

/// Format bytes the way docker does (decimal units, 3 significant digits).
pub(crate) fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "kB", "MB", "GB", "TB"];
    let mut v = bytes as f64;
    let mut u = 0;
    while v >= 1000.0 && u < UNITS.len() - 1 {
        v /= 1000.0;
        u += 1;
    }
    if u == 0 {
        format!("{bytes}B")
    } else if v >= 100.0 {
        format!("{v:.0}{}", UNITS[u])
    } else if v >= 10.0 {
        format!("{v:.1}{}", UNITS[u])
    } else {
        format!("{v:.2}{}", UNITS[u])
    }
}

fn container(v: &Value) -> Container {
    let labels = labels(v, &["Labels"]);
    let label = |k: &str| labels.iter().find(|(lk, _)| lk == k).map(|(_, v)| v.clone()).filter(|s| !s.is_empty());
    let mut names = strings(v, &["Names", "Name"]);
    for n in &mut names {
        // The Docker API prefixes names with '/'.
        if let Some(stripped) = n.strip_prefix('/') {
            *n = stripped.to_string();
        }
    }
    let state_s = s(v, &["State"]);
    let status = s(v, &["Status"]);
    let state = if state_s.is_empty() {
        // Very old docker: no State column; derive it from Status.
        let st = status.to_ascii_lowercase();
        if st.starts_with("up") && st.contains("paused") {
            ContainerState::Paused
        } else if st.starts_with("up") {
            ContainerState::Running
        } else if st.starts_with("exited") {
            ContainerState::Exited
        } else if st.starts_with("created") {
            ContainerState::Created
        } else {
            ContainerState::parse(&st)
        }
    } else {
        ContainerState::parse(&state_s)
    };
    // docker: CreatedAt is a timestamp string. podman: Created is Unix seconds, CreatedAt is a
    // relative/human string.
    let created_num = match field(v, &["Created"]) {
        Some(Value::Number(n)) => n.as_i64(),
        _ => None,
    };
    let created = opt_s(v, &["CreatedAt"]).or_else(|| opt_s(v, &["Created"])).unwrap_or_default();
    let health = opt_s(v, &["Health", "HealthStatus"]).filter(|h| h != "none").or_else(|| {
        let st = status.to_ascii_lowercase();
        ["unhealthy", "healthy", "health: starting"]
            .iter()
            .find(|h| st.contains(&format!("({h})")))
            .map(|h| h.trim_start_matches("health: ").to_string())
    });
    let mut command = match field(v, &["Command"]) {
        Some(Value::Array(a)) => a.iter().filter_map(scalar).collect::<Vec<_>>().join(" "),
        Some(x) => scalar(x).unwrap_or_default(),
        None => String::new(),
    };
    if command.len() >= 2 && command.starts_with('"') && command.ends_with('"') {
        command = command[1..command.len() - 1].to_string();
    }
    Container {
        id: s(v, &["ID", "Id"]),
        names,
        image: s(v, &["Image"]),
        command,
        state,
        status,
        ports: {
            let p = ports(v, &["Publishers"]);
            if p.is_empty() { ports(v, &["Ports"]) } else { p }
        },
        created_unix: created_num.or_else(|| parse_timestamp(&created)),
        created,
        health,
        compose_project: opt_s(v, &["Project"])
            .or_else(|| label("com.docker.compose.project"))
            .or_else(|| label("io.podman.compose.project")),
        compose_service: opt_s(v, &["Service"])
            .or_else(|| label("com.docker.compose.service"))
            .or_else(|| label("io.podman.compose.service")),
        labels,
    }
}

/// Parse `ps --format json` (docker lines or podman array). Also accepts `compose ps --format json`.
pub fn parse_containers(out: &str) -> Result<Vec<Container>> {
    Ok(parse_json_records(out)?.iter().map(container).collect())
}

fn split_reference(r: &str) -> (String, String) {
    // The tag separator is the last ':' after the last '/' (registry hosts can have ports).
    let name_start = r.rfind('/').map(|i| i + 1).unwrap_or(0);
    let r = r.split('@').next().unwrap_or(r);
    match r[name_start.min(r.len())..].rfind(':') {
        Some(i) => (r[..name_start + i].to_string(), r[name_start + i + 1..].to_string()),
        None => (r.to_string(), "latest".to_string()),
    }
}

fn image(v: &Value) -> Image {
    let (repository, tag) = match (opt_s(v, &["Repository"]), opt_s(v, &["Tag"])) {
        (Some(r), t) => (r, t.unwrap_or_else(|| "<none>".into())),
        (None, _) => match strings(v, &["RepoTags", "Names"]).first() {
            Some(rt) => split_reference(rt),
            None => ("<none>".into(), "<none>".into()),
        },
    };
    let (size, size_bytes) = match field(v, &["Size"]) {
        Some(Value::Number(n)) => {
            let b = n.as_u64().unwrap_or(0);
            (format_size(b), Some(b))
        }
        Some(Value::String(s)) => (s.clone(), parse_size(s)),
        _ => (String::new(), None),
    };
    let created_num = match field(v, &["Created"]) {
        Some(Value::Number(n)) => n.as_i64(),
        _ => None,
    };
    let created = opt_s(v, &["CreatedAt"]).or_else(|| opt_s(v, &["CreatedSince"])).unwrap_or_default();
    let dangling = match field(v, &["Dangling"]) {
        Some(_) => boolean(v, &["Dangling"]),
        None => repository == "<none>" && tag == "<none>",
    };
    Image {
        id: s(v, &["ID", "Id"]),
        created_unix: created_num.or_else(|| parse_timestamp(&created)),
        created,
        containers: int(v, &["Containers"]).and_then(|c| u64::try_from(c).ok()),
        repository,
        tag,
        size,
        size_bytes,
        dangling,
    }
}

/// Parse `images --format json`.
pub fn parse_images(out: &str) -> Result<Vec<Image>> {
    Ok(parse_json_records(out)?.iter().map(image).collect())
}

/// Parse `volume ls --format json`.
pub fn parse_volumes(out: &str) -> Result<Vec<Volume>> {
    Ok(parse_json_records(out)?
        .iter()
        .map(|v| Volume {
            name: s(v, &["Name"]),
            driver: s(v, &["Driver"]),
            mountpoint: s(v, &["Mountpoint"]),
            scope: opt_s(v, &["Scope"]).unwrap_or_else(|| "local".into()),
            labels: labels(v, &["Labels"]),
        })
        .collect())
}

/// Parse `network ls --format json`.
pub fn parse_networks(out: &str) -> Result<Vec<Network>> {
    Ok(parse_json_records(out)?
        .iter()
        .map(|v| Network {
            id: s(v, &["ID", "Id"]),
            name: s(v, &["Name"]),
            driver: s(v, &["Driver"]),
            scope: opt_s(v, &["Scope"]).unwrap_or_else(|| "local".into()),
            internal: boolean(v, &["Internal"]),
        })
        .collect())
}

/// Parse `stats --no-stream --format json` (docker: `CPUPerc`, `MemUsage`, ...; podman:
/// `cpu_percent`, `mem_usage`, ...).
pub fn parse_stats(out: &str) -> Result<Vec<Stats>> {
    Ok(parse_json_records(out)?
        .iter()
        .map(|v| {
            let id = s(v, &["ID", "id", "ContainerID", "Container"]);
            Stats {
                id,
                name: s(v, &["Name", "name"]),
                cpu_percent: percent(v, &["CPUPerc", "cpu_percent", "CPU"]),
                mem_usage: s(v, &["MemUsage", "mem_usage"]),
                mem_percent: percent(v, &["MemPerc", "mem_percent"]),
                net_io: s(v, &["NetIO", "net_io"]),
                block_io: s(v, &["BlockIO", "block_io"]),
                pids: int(v, &["PIDs", "pids"]).and_then(|p| u64::try_from(p).ok()),
            }
        })
        .collect())
}

/// Parse `inspect <container>` output (an array with one object, or a single object).
pub fn parse_inspect(out: &str) -> Result<Inspect> {
    let records = parse_json_records(out)?;
    let v = records.first().ok_or_else(|| anyhow::anyhow!("no such container"))?;
    let config = field(v, &["Config"]);
    let state = field(v, &["State"]);
    let env = config
        .map(|c| strings_array(c, &["Env"]))
        .unwrap_or_default()
        .into_iter()
        .map(|e| match e.split_once('=') {
            Some((k, val)) => (k.to_string(), val.to_string()),
            None => (e, String::new()),
        })
        .collect();
    let mounts = match field(v, &["Mounts"]) {
        Some(Value::Array(items)) => items
            .iter()
            .map(|m| Mount {
                kind: s(m, &["Type"]),
                name: opt_s(m, &["Name"]),
                source: s(m, &["Source"]),
                destination: s(m, &["Destination", "Target"]),
                read_write: match field(m, &["RW"]) {
                    Some(_) => boolean(m, &["RW"]),
                    None => true,
                },
            })
            .collect(),
        _ => Vec::new(),
    };
    let mut port_list = Vec::new();
    if let Some(Value::Object(map)) = field(v, &["NetworkSettings"]).and_then(|n| field(n, &["Ports"])) {
        for (key, bindings) in map {
            let (cport, protocol) = split_proto(key);
            let Ok(cport) = cport.parse::<u16>() else { continue };
            match bindings {
                Value::Array(bs) if !bs.is_empty() => {
                    for b in bs {
                        port_list.push(Port {
                            host_ip: opt_s(b, &["HostIp"]),
                            host_port: opt_s(b, &["HostPort"]).and_then(|p| p.parse().ok()),
                            container_port: cport,
                            protocol: protocol.clone(),
                        });
                    }
                }
                _ => port_list.push(Port { host_ip: None, host_port: None, container_port: cport, protocol }),
            }
        }
    }
    let health = state.and_then(|st| field(st, &["Health", "Healthcheck"])).and_then(|h| {
        let status = opt_s(h, &["Status"])?;
        let last_output = match field(h, &["Log"]) {
            Some(Value::Array(logs)) => logs.last().and_then(|l| opt_s(l, &["Output"])),
            _ => None,
        };
        Some(Health {
            status,
            failing_streak: int(h, &["FailingStreak"]).and_then(|n| u64::try_from(n).ok()).unwrap_or(0),
            last_output,
        })
    });
    let state_s = state
        .and_then(|st| opt_s(st, &["Status"]))
        .or_else(|| state.and_then(|st| boolean(st, &["Running"]).then(|| "running".to_string())))
        .unwrap_or_default();
    Ok(Inspect {
        raw: serde_json::to_string_pretty(v)?,
        id: s(v, &["Id", "ID"]),
        name: s(v, &["Name"]).trim_start_matches('/').to_string(),
        image: config.and_then(|c| opt_s(c, &["Image"])).unwrap_or_else(|| s(v, &["ImageName", "Image"])),
        state: ContainerState::parse(&state_s),
        env,
        mounts,
        ports: port_list,
        health,
    })
}

/// A JSON array of strings only (no comma splitting: env values may contain commas).
fn strings_array(v: &Value, keys: &[&str]) -> Vec<String> {
    match field(v, keys) {
        Some(Value::Array(items)) => items.iter().filter_map(scalar).collect(),
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests;
