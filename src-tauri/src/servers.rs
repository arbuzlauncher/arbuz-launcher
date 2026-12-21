//! Каталог серверов (Б3): свой Server List Ping по TCP, статичный список
//! серверов из JSON по URL из настроек (формат — в README), кэш списка,
//! закреплённые серверы на профиль и добавление в servers.dat.
//!
//! Протокол SLP: TCP → Handshake (version=-1, host, port, next=1) →
//! Status Request → Status Response (JSON с версией, игроках и MOTD).

use crate::error::{err, Res};
use crate::sync::write_bytes_atomic;
use crate::{paths, store};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(4);
const READ_TIMEOUT: Duration = Duration::from_secs(4);
/// Максимум байтов ответа статуса: больше — точно не JSON.
const MAX_STATUS_BYTES: usize = 64 * 1024;

// ---------------------------------------------------------------------------
// VarInt и пакеты
// ---------------------------------------------------------------------------

fn write_varint(out: &mut Vec<u8>, mut v: u32) {
    loop {
        let mut b = (v & 0x7F) as u8;
        v >>= 7;
        if v != 0 {
            b |= 0x80;
        }
        out.push(b);
        if v == 0 {
            break;
        }
    }
}

/// Читает VarInt из буфера. `None` — данных не хватило.
fn read_varint(buf: &[u8], pos: &mut usize) -> Option<u32> {
    let mut result: u32 = 0;
    for i in 0..5 {
        let b = *buf.get(*pos)?;
        *pos += 1;
        result |= ((b & 0x7F) as u32) << (7 * i);
        if b & 0x80 == 0 {
            return Some(result);
        }
    }
    None
}

/// Пакет Handshake: протокол, адрес, порт, следующий статус.
pub(crate) fn handshake_packet(host: &str, port: u16) -> Vec<u8> {
    let mut body = Vec::with_capacity(host.len() + 8);
    write_varint(&mut body, 0); // packet id: Handshake
    write_varint(&mut body, 0); // protocol version: -1 не нужен, 0 тоже валиден
    let hb = host.as_bytes();
    write_varint(&mut body, hb.len() as u32);
    body.extend_from_slice(hb);
    body.extend_from_slice(&port.to_be_bytes());
    write_varint(&mut body, 1); // next state: Status
    let mut out = Vec::with_capacity(body.len() + 5);
    write_varint(&mut out, body.len() as u32);
    out.extend_from_slice(&body);
    out
}

/// Пакет Status Request (пустой).
pub(crate) fn status_request_packet() -> Vec<u8> {
    vec![1, 0] // длина 1, id 0
}

// ---------------------------------------------------------------------------
// Разбор ответа
// ---------------------------------------------------------------------------

/// Вытаскивает текст из компонента чата (строка или {text, extra:[...]}).
pub(crate) fn chat_text(v: &serde_json::Value) -> String {
    match v {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Object(m) => {
            let mut out = m.get("text").and_then(|t| t.as_str()).unwrap_or("").to_string();
            if let Some(extra) = m.get("extra").and_then(|e| e.as_array()) {
                for e in extra {
                    out.push_str(&chat_text(e));
                }
            }
            out
        }
        _ => String::new(),
    }
}

/// Разбирает тело Status Response: после id идёт строка JSON.
pub(crate) fn parse_status_payload(body: &[u8]) -> Option<serde_json::Value> {
    let mut pos = 0usize;
    if read_varint(body, &mut pos)? != 0 { return None; }
    let len = read_varint(body, &mut pos)? as usize;
    if len > MAX_STATUS_BYTES {
        return None;
    }
    let json = body.get(pos..)?;
    if json.len() != len { return None; }
    let value: serde_json::Value = serde_json::from_slice(json).ok()?;
    value.is_object().then_some(value)
}

// ---------------------------------------------------------------------------
// Пинг
// ---------------------------------------------------------------------------

/// Результат пинга одного сервера.
#[derive(Serialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct PingInfo {
    pub host: String,
    pub port: u16,
    pub online: bool,
    pub latency_ms: u64,
    pub version: String,
    pub players_online: i64,
    pub players_max: i64,
    pub motd: String,
}

const DEFAULT_PORT: u16 = 25565;

/// A bare IPv6 literal is a complete host; only brackets introduce its port.
pub(crate) fn split_addr(raw: &str) -> Res<(String, u16)> {
    use std::net::Ipv6Addr;
    let raw = raw.trim();
    let invalid = || crate::error::AppError::Msg("Некорректный адрес сервера".into());
    let parse_port = |p: &str| {
        if p.is_empty() || !p.bytes().all(|c| c.is_ascii_digit()) { return Err(invalid()); }
        p.parse::<u16>().ok().filter(|n| *n != 0).ok_or_else(invalid)
    };
    if raw.is_empty() || raw.len() > 259 || raw.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(invalid());
    }
    if let Some(rest) = raw.strip_prefix('[') {
        let (host, tail) = rest.split_once(']').ok_or_else(invalid)?;
        host.parse::<Ipv6Addr>().map_err(|_| invalid())?;
        let port = if tail.is_empty() { DEFAULT_PORT } else {
            parse_port(tail.strip_prefix(':').ok_or_else(invalid)?)?
        };
        return Ok((host.into(), port));
    }
    if raw.contains(['[', ']']) { return Err(invalid()); }
    if raw.parse::<Ipv6Addr>().is_ok() { return Ok((raw.into(), DEFAULT_PORT)); }
    let (host, port) = match raw.split_once(':') {
        Some((host, port)) => (host, parse_port(port)?),
        None => (raw, DEFAULT_PORT),
    };
    if host.is_empty() || host == "." { return Err(invalid()); }
    use idna::uts46::{AsciiDenyList, DnsLength, Hyphens, Uts46};
    let ascii = Uts46::new().to_ascii(host.as_bytes(), AsciiDenyList::URL, Hyphens::Allow,
        DnsLength::VerifyAllowRootDot).map_err(|_| invalid())?;
    Ok((ascii.into_owned(), port))
}

/// Only SRV is queried through the configured system nameservers. Ordinary
/// address resolution still uses the OS (including hosts files and split DNS).
/// Do not silently use a public resolver for names entered by the player.
async fn system_srv(name: String) -> Vec<n0_dns_resolver::SrvRecordData> {
    n0_dns_resolver::DnsResolver::builder().use_system_config().build()
        .lookup_srv(name).await.unwrap_or_default()
}

fn srv_destinations(mut records: Vec<n0_dns_resolver::SrvRecordData>) -> Vec<(String, u16)> {
    // A root target advertises that the service isn't available. It must not
    // be replaced with a connection to the A record on port 25565.
    records.retain(|r| r.port != 0 && !r.target.trim_end_matches('.').is_empty());
    records.sort_by_key(|r| r.priority);
    let mut addrs = Vec::new();
    while !records.is_empty() && addrs.len() < 8 {
        let group = records.partition_point(|r| r.priority == records[0].priority);
        let total: u64 = records[..group].iter().map(|r| u64::from(r.weight)).sum();
        let seed = uuid::Uuid::new_v4().as_u128() as u64;
        let index = if total == 0 { (seed % group as u64) as usize } else {
            let pick = seed % total;
            let mut sum = 0;
            records[..group].iter().position(|r| { sum += u64::from(r.weight); sum > pick }).unwrap_or(0)
        };
        let r = records.remove(index);
        let target = r.target.trim_end_matches('.');
        let target = if target.parse::<std::net::IpAddr>().is_ok() { target.to_owned() }
            else { format!("{target}.") };
        addrs.push((target, r.port));
    }
    addrs
}

/// Один Server List Ping. Ошибки не бросаем: online=false в ответе.
pub async fn ping(raw: &str) -> PingInfo { ping_using(raw, system_srv).await }

async fn ping_using<F, Fut>(raw: &str, lookup: F) -> PingInfo
where F: FnOnce(String) -> Fut, Fut: std::future::Future<Output = Vec<n0_dns_resolver::SrvRecordData>> {
    let (host, port) = match split_addr(raw) {
        Ok(v) => v,
        Err(e) => {
            let _ = e;
            return PingInfo {
                host: raw.to_string(),
                port: 0,
                online: false,
                ..PingInfo::default()
            };
        }
    };
    let started = Instant::now();
    let mut info = PingInfo {
        host: host.clone(),
        port,
        ..PingInfo::default()
    };
    let mut destinations = vec![(host.clone(), port)];
    if port == DEFAULT_PORT && host.parse::<std::net::IpAddr>().is_err() {
        let name = format!("_minecraft._tcp.{}.", host.trim_end_matches('.'));
        if let Ok(records) = tokio::time::timeout(Duration::from_secs(2), lookup(name)).await {
            if !records.is_empty() { destinations = srv_destinations(records); }
        }
    }
    let deadline = tokio::time::Instant::now() + CONNECT_TIMEOUT;
    let mut stream = None;
    for (i, (name, p)) in destinations.iter().enumerate() {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() { break; }
        let budget = remaining / (destinations.len() - i) as u32;
        if let Ok(Ok(s)) = tokio::time::timeout(budget, tokio::net::TcpStream::connect((name.as_str(), *p))).await {
            stream = Some(s); break;
        }
    }
    let Some(stream) = stream else { return info; };
    // Handshake the originally requested virtual host, not the SRV target.
    let _ = stream.set_nodelay(true);
    let (mut rd, mut wr) = stream.into_split();

    if wr.write_all(&handshake_packet(&host, port)).await.is_err() {
        return info;
    }
    if wr.write_all(&status_request_packet()).await.is_err() {
        return info;
    }
    if wr.flush().await.is_err() {
        return info;
    }

    // Читаем до полного пакета (length-prefixed) или таймаута.
    let mut buf: Vec<u8> = Vec::with_capacity(512);
    let mut chunk = [0u8; 1024];
    let deadline = tokio::time::Instant::now() + READ_TIMEOUT;
    loop {
        // Пакет уже полный?
        let mut pos = 0usize;
        if let Some(len) = read_varint(&buf, &mut pos) {
            let Some(total) = pos.checked_add(len as usize) else { return info; };
            if total <= MAX_STATUS_BYTES && buf.len() >= total {
                info.latency_ms = started.elapsed().as_millis() as u64;
                if let Some(v) = parse_status_payload(&buf[pos..total]) {
                    info.online = true;
                    info.version = v
                        .pointer("/version/name")
                        .and_then(|x| x.as_str())
                        .unwrap_or("")
                        .chars()
                        .take(60)
                        .collect();
                    info.players_online = v.pointer("/players/online").and_then(|x| x.as_i64()).unwrap_or(0);
                    info.players_max = v.pointer("/players/max").and_then(|x| x.as_i64()).unwrap_or(0);
                    info.motd = chat_text(v.get("description").unwrap_or(&serde_json::Value::Null))
                        .chars()
                        .take(240)
                        .collect();
                }
                return info;
            }
            if total > MAX_STATUS_BYTES {
                return info;
            }
        }
        let remain = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remain.is_zero() {
            return info;
        }
        match tokio::time::timeout(remain, rd.read(&mut chunk)).await {
            Ok(Ok(0)) => return info, // соединение закрыто
            Ok(Ok(n)) => buf.extend_from_slice(&chunk[..n]),
            Ok(Err(_)) | Err(_) => return info,
        }
    }
}

// ---------------------------------------------------------------------------
// Каталог из статичного JSON
// ---------------------------------------------------------------------------

/// Сервер из каталога.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct CatalogServer {
    pub name: String,
    pub ip: String,
    /// Например «1.20.x» — для фильтра.
    pub version: String,
    /// Режим: survival | anarchy | minigames | creative…
    pub mode: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase", default)]
struct CatalogFile {
    fetched_at: i64,
    servers: Vec<CatalogServer>,
}

fn catalog_cache_path() -> PathBuf {
    paths::root().join("cache").join("servers-catalog.json")
}

/// Список серверов из кэша; при `refresh` или пустом кэше — скачивание по
/// URL из настроек. Без URL — ошибка с понятным сообщением.
pub async fn catalog(http: &reqwest::Client, url: &str, refresh: bool) -> Res<Vec<CatalogServer>> {
    let cache = catalog_cache_path();
    if !refresh {
        let cached: CatalogFile = store::read_json(&cache).await.unwrap_or_default();
        if !cached.servers.is_empty() {
            return Ok(cached.servers);
        }
    }
    if url.trim().is_empty() {
        // URL не задан, но кэш мог быть — отдаём что есть.
        let cached: CatalogFile = store::read_json(&cache).await.unwrap_or_default();
        if !cached.servers.is_empty() {
            return Ok(cached.servers);
        }
        return err("URL списка серверов не задан в настройках");
    }
    let text = http
        .get(url.trim())
        .timeout(Duration::from_secs(15))
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?;
    if text.len() > 4 * 1024 * 1024 {
        return err("Список серверов слишком большой");
    }
    // Формат допускает и {"servers":[...]}, и голый массив.
    let servers: Vec<CatalogServer> = if text.trim_start().starts_with('[') {
        serde_json::from_str(&text)?
    } else {
        let v: serde_json::Value = serde_json::from_str(&text)?;
        serde_json::from_value(v.get("servers").cloned().unwrap_or(serde_json::Value::Array(Vec::new())))?
    };
    let mut servers = servers;
    servers.retain(|s| !s.name.is_empty() && !s.ip.is_empty() && s.name.len() <= 100 && s.ip.len() <= 260);
    for s in &mut servers {
        s.version = s.version.chars().take(30).collect();
        s.mode = s.mode.chars().take(30).collect();
    }
    servers.truncate(500);
    let file = CatalogFile {
        fetched_at: chrono::Utc::now().timestamp(),
        servers: servers.clone(),
    };
    store::write_json_atomic(&cache, &file).await?;
    Ok(servers)
}

// ---------------------------------------------------------------------------
// servers.dat: добавление сервера
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
struct DatServer {
    pub name: String,
    pub ip: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hidden: Option<i8>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
struct DatRoot {
    servers: Vec<DatServer>,
}

/// Сервер из servers.dat профиля (то, что игрок добавил в самой игре).
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct ServerEntry {
    pub name: String,
    pub ip: String,
}

/// Missing is a valid empty list. A damaged or unreadable file is not.
fn read_dat(path: &Path) -> Res<Option<Vec<u8>>> {
    match std::fs::read(path) {
        Ok(b) => Ok(Some(b)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn dat_error(e: fastnbt::error::Error) -> crate::error::AppError {
    crate::error::AppError::Msg(format!("Не удалось прочитать servers.dat: {e}"))
}

/// Keep wire types (a compound is not a positional tuple). Never copy a
/// partially parsed root or reconstruct a synced file from our display DTO.
fn decode_dat(bytes: &[u8]) -> Res<std::collections::HashMap<String, fastnbt::Value>> {
    use fastnbt::Value as Nbt;
    let mut input = std::io::Cursor::new(bytes);
    // No well-formed list in this document can have more elements than the
    // file has bytes; cap lengths before allocating from incomplete metadata.
    let opts = fastnbt::DeOpts::new().max_seq_len(bytes.len().min(1_048_576));
    let root: std::collections::HashMap<String, Nbt> =
        fastnbt::from_reader_with_opts(&mut input, opts).map_err(dat_error)?;
    if input.position() != bytes.len() as u64 {
        return err("Некорректный servers.dat: данные после конца документа.");
    }
    let Some(Nbt::List(entries)) = root.get("servers") else {
        return err("Некорректный servers.dat: отсутствует список серверов.");
    };
    for entry in entries {
        let Nbt::Compound(fields) = entry else {
            return err("Некорректная запись servers.dat: ожидался NBT-компаунд.");
        };
        if !matches!(fields.get("name"), Some(Nbt::String(_))) ||
            !matches!(fields.get("ip"), Some(Nbt::String(_))) ||
            !matches!(fields.get("hidden"), None | Some(Nbt::Byte(_))) {
            return err("Некорректные поля записи в servers.dat.");
        }
    }
    Ok(root)
}

pub(crate) fn validate_servers_bytes(bytes: &[u8]) -> Res<()> {
    decode_dat(bytes).map(|_| ())
}

pub(crate) fn read_servers_dat(path: &Path) -> Res<Vec<ServerEntry>> {
    let Some(bytes) = read_dat(path)? else {return Ok(Vec::new());};
    let document = fastnbt::Value::Compound(decode_dat(&bytes)?);
    let root: DatRoot = fastnbt::from_value(&document).map_err(dat_error)?;
    Ok(root.servers.into_iter()
        .filter(|s| s.hidden.unwrap_or(0) == 0 && !s.ip.trim().is_empty())
        .map(|s| ServerEntry { name: s.name, ip: s.ip })
        .collect())
}

pub async fn list_servers(id: &str) -> Res<Vec<ServerEntry>> {
    let profile = store::read_instance(id).await?;
    let game = paths::instance_minecraft_dir(id);
    tokio::task::spawn_blocking(move || {
        crate::gamedir::require_readable_game_binding(&game, profile.game_dir.as_deref())?;
        read_servers_dat(&game.join("servers.dat"))
    }).await?
}

/// Edit the actual NBT document, not the small DTO used to display it. This
/// keeps unknown version-specific root and server fields, including NBT arrays.
pub(crate) fn build_servers_dat(path: &Path, name: &str, ip: &str) -> Res<Vec<u8>> {
    use fastnbt::Value as Nbt;
    use std::collections::HashMap;
    if name.trim().is_empty() || ip.trim().is_empty() || name.len() > 100 || ip.len() > 260 {
        return err("Некорректные имя или адрес сервера");
    }
    let mut root: HashMap<String, Nbt> = match read_dat(path)? {
        Some(bytes) => decode_dat(&bytes)?,
        None => HashMap::from([("servers".into(), Nbt::List(Vec::new()))]),
    };
    let Some(Nbt::List(items)) = root.get_mut("servers") else {
        return err("Некорректный servers.dat: отсутствует список серверов. Файл не изменён.");
    };
    let mut found = false;
    for item in items.iter_mut() {
        let Nbt::Compound(server) = item else {return err("Некорректная запись servers.dat. Файл не изменён.");};
        if !found && matches!(server.get("ip"), Some(Nbt::String(address)) if address == ip) {
            server.insert("name".into(), Nbt::String(name.into()));
            // Adding a formerly hidden entry explicitly makes it visible.
            if matches!(server.get("hidden"),Some(Nbt::Byte(flag)) if *flag != 0) {
                server.insert("hidden".into(), Nbt::Byte(0));
            }
            found = true;
        }
    }
    if !found {
        items.push(Nbt::Compound(HashMap::from([
            ("name".into(), Nbt::String(name.into())), ("ip".into(), Nbt::String(ip.into())),
        ])));
    }
    fastnbt::to_bytes(&root).map_err(|e| crate::error::AppError::Msg(format!("NBT: {e}")))
}

/// Добавляет сервер в servers.dat профиля.
pub async fn add_server(id: &str, name: &str, ip: &str) -> Res<()> {
    crate::paths::validate_instance_id(id)?;
    let path = paths::instance_minecraft_dir(id).join("servers.dat");
    let bytes = build_servers_dat(&path, name, ip)?;
    write_bytes_atomic(&path, &bytes).await
}

// ---------------------------------------------------------------------------
// Закреплённые серверы на профиль
// ---------------------------------------------------------------------------

/// Закреплённый сервер.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct PinnedServer {
    pub name: String,
    pub ip: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase", default)]
struct PinnedFile {
    pinned: Vec<PinnedServer>,
}

fn pinned_path(id: &str) -> PathBuf {
    paths::instance_dir(id).join("servers.json")
}

/// Список закреплённых серверов профиля.
pub async fn pinned_list(id: &str) -> Res<Vec<PinnedServer>> {
    crate::paths::validate_instance_id(id)?;
    let f: PinnedFile = store::read_json(&pinned_path(id)).await.unwrap_or_default();
    Ok(f.pinned)
}

/// Закрепляет сервер на профиле (или снимает закрепление по адресу).
pub async fn pin(id: &str, name: &str, ip: &str, on: bool) -> Res<()> {
    crate::paths::validate_instance_id(id)?;
    if ip.is_empty() || ip.len() > 260 || name.len() > 100 {
        return err("Некорректные имя или адрес сервера");
    }
    let mut f: PinnedFile = store::read_json(&pinned_path(id)).await.unwrap_or_default();
    f.pinned.retain(|p| p.ip != ip);
    if on {
        f.pinned.push(PinnedServer {
            name: name.to_string(),
            ip: ip.to_string(),
        });
    }
    f.pinned.truncate(50);
    store::write_json_atomic(&pinned_path(id), &f).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn servers_dat_keeps_hidden_and_unknown_fields_without_replacing_corruption() {
        use fastnbt::Value as N;
        use std::collections::HashMap;
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("servers.dat");
        let entry = |ip: &str, hidden: i8| N::Compound(HashMap::from([
            ("ip".into(),N::String(ip.into())), ("name".into(),N::String("fixture".into())),
            ("hidden".into(),N::Byte(hidden)), ("acceptedCodeOfConduct".into(),N::Long(123)),
        ]));
        let hidden = entry("hidden.invalid",1);
        let doc = HashMap::from([("future".to_string(),N::Int(7)), ("servers".to_string(), N::List(vec![
            hidden.clone(), entry("shown.invalid",0),
        ]))]);
        std::fs::write(&path, fastnbt::to_bytes(&doc).unwrap()).unwrap();
        let list = read_servers_dat(&path).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].ip,"shown.invalid");
        let updated: HashMap<String,N> = fastnbt::from_bytes(&build_servers_dat(&path,"new","shown.invalid").unwrap()).unwrap();
        assert_eq!(updated["future"], N::Int(7));
        let N::List(items) = &updated["servers"] else {panic!()};
        assert_eq!(items[0],hidden);
        let N::Compound(item) = &items[1] else { panic!() };
        assert_eq!(item["acceptedCodeOfConduct"],N::Long(123));
        assert_eq!(item["name"],N::String("new".into()));
        std::fs::write(&path,b"broken").unwrap();
        assert!(build_servers_dat(&path,"new","new.invalid").is_err());
        assert_eq!(std::fs::read(&path).unwrap(),b"broken");
        assert!(read_servers_dat(&path).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn varint_round_trip() {
        for v in [0u32, 1, 127, 128, 255, 25565, 0xFFFF, u32::MAX - 5] {
            let mut out = Vec::new();
            write_varint(&mut out, v);
            let mut pos = 0;
            assert_eq!(read_varint(&out, &mut pos), Some(v));
            assert_eq!(pos, out.len());
        }
        assert_eq!(read_varint(&[], &mut 0), None);
    }

    #[test]
    fn handshake_bytes_are_prefix_free() {
        let p = handshake_packet("mc.hypixel.net", 25565);
        let mut pos = 0;
        let len = read_varint(&p, &mut pos).unwrap();
        assert_eq!(len as usize + pos, p.len(), "длина пакета совпадает с содержимым");
        let status = status_request_packet();
        assert_eq!(status, vec![1, 0]);
    }

    #[test]
    fn status_payload_parses_json() {
        let mut body = Vec::new();
        write_varint(&mut body, 0); // packet id
        let json = r#"{"version":{"name":"1.21.4"},"players":{"online":5,"max":100},"description":{"text":"Привет ","extra":[{"text":"мир"}]}}"#.as_bytes();
        write_varint(&mut body, json.len() as u32);
        body.extend_from_slice(json);
        let v = parse_status_payload(&body).expect("json");
        assert_eq!(v.pointer("/version/name").and_then(|x| x.as_str()), Some("1.21.4"));
        assert_eq!(v.pointer("/players/max").and_then(|x| x.as_i64()), Some(100));
        let motd = chat_text(v.get("description").unwrap());
        assert_eq!(motd, "Привет мир");
    }

    #[tokio::test]
    async fn framed_local_status_is_parsed_through_ping() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr=listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            let (mut client, _) = listener.accept().await.unwrap();
            let handshake = handshake_packet("127.0.0.1", addr.port());
            let mut input=vec![0;handshake.len()+2];
            client.read_exact(&mut input).await.unwrap();
            assert_eq!(input[..handshake.len()],handshake);
            let json = serde_json::to_vec(&serde_json::json!({"version":{"name":"Fixture"},"players":{"online":2,"max":7},"description":{"text":"Привет".repeat(36)}})).unwrap();
            let mut body=vec![0]; write_varint(&mut body,json.len() as u32);body.extend(json);
            let mut frame=vec![]; write_varint(&mut frame,body.len() as u32);frame.extend(body);
            client.write_all(&frame).await.unwrap();
        });
        let result=ping_using(&addr.to_string(), |_| async { panic!("IP literals do not query SRV") }).await;
        task.await.unwrap();
        assert!(result.online);
        assert_eq!((result.version.as_str(),result.players_online,result.players_max),("Fixture",2,7));
        assert!(result.motd.starts_with("Привет"));
    }

    #[test]
    fn chat_text_accepts_plain_string() {
        let v: serde_json::Value = serde_json::from_str("\"просто motd\"").unwrap();
        assert_eq!(chat_text(&v), "просто motd");
        assert_eq!(chat_text(&serde_json::Value::Null), "");
    }

    #[test]
    fn addr_split_variants() {
        assert_eq!(split_addr("mc.example.net").unwrap(), ("mc.example.net".into(), 25565));
        assert_eq!(split_addr("mc.example.net:25577").unwrap(), ("mc.example.net".into(), 25577));
        assert_eq!(split_addr("[::1]:25565").unwrap(), ("::1".into(), 25565));
        assert_eq!(split_addr("  spaced.ru  ").unwrap(), ("spaced.ru".into(), 25565));
        assert!(split_addr("host:порт").is_err());
        assert!(split_addr("").is_err());
    }

    #[test]
    fn ipv6_literal_is_not_a_port_and_explicit_ports_are_strict() {
        for ip in ["::1", "2001:db8::1", "2001:db8::255", "::ffff:192.0.2.1"] {
            assert_eq!(split_addr(ip).unwrap(), (ip.to_owned(), DEFAULT_PORT));
            assert_eq!(split_addr(&format!("[{ip}]")).unwrap(), (ip.to_owned(), DEFAULT_PORT));
            assert_eq!(split_addr(&format!("[{ip}]:1234")).unwrap(), (ip.to_owned(), 1234));
        }
        assert_eq!(split_addr("mc.example.").unwrap(), ("mc.example.".into(), DEFAULT_PORT));
        assert_eq!(split_addr("tést.example").unwrap(), ("xn--tst-bma.example".into(), DEFAULT_PORT));
        for bad in ["[::1]:wrong", "[::1]:", "[::1]x", "[::1]:0", "[host]:123", "host:1:2", ":1", "host:65536"] {
            assert!(split_addr(bad).is_err(), "{bad}");
        }
    }

    #[tokio::test]
    async fn srv_redirect_reaches_loopback_while_handshake_keeps_virtual_host() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (mut client, _) = listener.accept().await.unwrap();
            let handshake = handshake_packet("virtual.example.invalid", DEFAULT_PORT);
            let mut input = vec![0; handshake.len() + 2];
            client.read_exact(&mut input).await.unwrap();
            assert_eq!(&input[..handshake.len()], handshake);
            assert_eq!(&input[handshake.len()..], status_request_packet());
            let json = br#"{"version":{"name":"SRV fixture"}}"#;
            let mut body = vec![0]; write_varint(&mut body, json.len() as u32); body.extend(json);
            let mut frame = vec![]; write_varint(&mut frame, body.len() as u32); frame.extend(body);
            client.write_all(&frame).await.unwrap();
        });
        // A separate loopback UDP fixture exercises the actual SRV resolver,
        // not an assumed textual record format or the machine's public DNS.
        use n0_dns_resolver::{DnsProtocol, DnsResolver, Nameserver};
        use simple_dns::{rdata::{RData, SRV}, Name, Packet, PacketFlag, ResourceRecord, CLASS};
        let udp = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let ns = udp.local_addr().unwrap();
        let dns = tokio::spawn(async move {
            let mut buf = [0; 1024];
            let (n, src) = udp.recv_from(&mut buf).await.unwrap();
            let q = Packet::parse(&buf[..n]).unwrap();
            let owner = &q.questions[0].qname;
            assert_eq!(owner.to_string(), "_minecraft._tcp.virtual.example.invalid");
            let mut answer = Packet::new_reply(q.id());
            answer.set_flags(PacketFlag::RECURSION_AVAILABLE);
            answer.questions = q.questions.clone();
            answer.answers.push(ResourceRecord::new(owner.clone(), CLASS::IN, 15, RData::SRV(SRV {
                priority: 1, weight: 0, port, target: Name::new("127.0.0.1").unwrap(),
            })));
            udp.send_to(&answer.build_bytes_vec().unwrap(), src).await.unwrap();
        });
        let resolver = DnsResolver::builder().nameserver(Nameserver::new(ns, DnsProtocol::Udp)).build();
        let result = ping_using("virtual.example.invalid", |query| async move {
            resolver.lookup_srv(query).await.unwrap()
        }).await;
        assert!(result.online);
        assert_eq!((result.host.as_str(), result.port, result.version.as_str()), ("virtual.example.invalid", DEFAULT_PORT, "SRV fixture"));
        dns.await.unwrap();
        server.await.unwrap();
    }

    #[tokio::test]
    async fn srv_not_queried_for_nondefault_ports_or_ip_literals_and_root_means_no_service() {
        // A loopback server accepts then closes without a status payload.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = format!("localhost:{}", listener.local_addr().unwrap().port());
        let client = tokio::spawn(async move { let _ = listener.accept().await.unwrap(); });
        assert!(!ping_using(&addr, |_| async { panic!("unexpected SRV query") }).await.online);
        client.await.unwrap();
        // No real connection or DNS for an explicitly unavailable service.
        let result = ping_using("unavailable.invalid", |_| async {
            vec![n0_dns_resolver::SrvRecordData {priority:0,weight:0,port:0,target:".".into()}]
        }).await;
        assert!(!result.online);
    }

    #[test]
    fn servers_dat_add_updates_and_creates() {
        let dir = std::env::temp_dir().join(format!("arbuz-srvdat-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("servers.dat");

        std::fs::write(&path, build_servers_dat(&path, "Первый", "one.example.net").unwrap()).unwrap();
        let two = build_servers_dat(&path, "Второй", "two.example.net:25577").unwrap();
        std::fs::write(&path, &two).unwrap();
        let upd = build_servers_dat(&path, "Первый (обновлён)", "one.example.net").unwrap();
        std::fs::write(&path, &upd).unwrap();

        let raw = std::fs::read(&path).unwrap();
        let root: DatRoot = fastnbt::from_bytes(&raw).unwrap();
        assert_eq!(root.servers.len(), 2, "дубль по ip обновляется, не добавляется");
        assert_eq!(root.servers[0].name, "Первый (обновлён)");
        assert_eq!(root.servers[1].ip, "two.example.net:25577");

        let list = read_servers_dat(&path).unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].name, "Первый (обновлён)");
        assert_eq!(list[1].ip, "two.example.net:25577");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Живой пинг публичного сервера — только вручную.
    #[tokio::test]
    #[ignore = "ходит в сеть"]
    async fn live_ping_works() {
        let info = ping("mc.hypixel.net").await;
        println!("{info:?}");
        assert!(info.online, "сервер должен ответить");
    }
}
