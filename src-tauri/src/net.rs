//! Игра по сети без ручной настройки роутера.
//!
//! Своего сервера лаунчер не поднимает: он просит пробросить порт сам роутер
//! (SSDP-поиск шлюза, затем SOAP `AddPortMapping` по UPnP IGD). Работает, если
//! в роутере включён UPnP, а провайдер выдаёт «белый» IP; иначе покажем
//! понятную ошибку — порт придётся пробросить вручную.

use crate::error::{err, Res};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use once_cell::sync::Lazy;
use serde::Serialize;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tokio::net::UdpSocket;

const SSDP_ADDR: &str = "239.255.255.250:1900";
const SSDP_ST: &str = "urn:schemas-upnp-org:device:InternetGatewayDevice:1";
/// Подпись проброса в списке роутера.
const DESC: &str = "Arbuz Launcher";
const WAIT_SSDP: Duration = Duration::from_secs(3);
const WAIT_HTTP: Duration = Duration::from_secs(6);

/// Что показываем игроку: куда подключаться друзьям.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Share {
    pub profile_id: String,
    pub port: u16,
    /// Внешний адрес (может быть пустым, если роутер его не сообщил).
    pub host: String,
    /// Адрес внутри сети: `192.168.0.5:25565`.
    pub local: String,
}

/// Найденная служба проброса портов на роутере.
struct Gateway {
    control: String,
    service: String,
}

#[derive(Clone)]
struct Active {
    // A generation identifies the Java process; a ticket identifies one share
    // within it, including close/re-open of the same port.
    profile_id: String,
    owner: u64,
    ticket: u64,
    ip: IpAddr,
    stop: tokio::sync::watch::Sender<bool>,
    expires: Instant,
    port: u16,
    control: String,
    service: String,
    host: String,
    local: String,
}

const LEASE_SECONDS:u64 = 3600;
static TRANSITION:tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
static ACTIVE: Lazy<Mutex<Option<Active>>> = Lazy::new(|| Mutex::new(None));

/// Отдельный клиент: шлюз — это локальная сеть, системный прокси тут не нужен.
fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .connect_timeout(WAIT_HTTP)
        .read_timeout(WAIT_HTTP)
        .build()
        .unwrap_or_default()
}

/// Что-то из тегов описания службы.
fn tag(s: &str, name: &str) -> Option<String> {
    let start = s.find(&format!("<{name}"))?;
    let rest = s.get(start + name.len() + 1..)?;
    let content = rest.split_once('>')?.1;
    let end = content.find(&format!("</{name}>"))?;
    Some(content[..end].trim().to_string())
}

fn header(msg: &str, name: &str) -> Option<String> {
    msg.lines().find_map(|l| {
        let (k, v) = l.split_once(':')?;
        if k.trim().eq_ignore_ascii_case(name) {
            Some(v.trim().to_string())
        } else {
            None
        }
    })
}

// Parse the element tree: <serviceType> and <serviceId> are children of
// <service>, not delimiters. URLBase is optional; relative URLs otherwise
// resolve against the description URL (including its directory).
fn gateway_from_description(xml: &str, location: &str) -> Res<Gateway> {
    use xmltree::{Element, XMLNode};
    let root = Element::parse(xml.as_bytes()).map_err(|e| crate::error::AppError::Msg(format!("Описание UPnP: {e}")))?;
    let document = reqwest::Url::parse(location).map_err(|e| crate::error::AppError::Msg(e.to_string()))?;
    let base = root.get_child("URLBase").and_then(Element::get_text)
        .and_then(|u| document.join(u.trim()).ok()).unwrap_or(document);
    let mut pending = vec![&root];
    while let Some(node) = pending.pop() {
        if node.name == "service" {
            let Some(st) = node.get_child("serviceType").and_then(Element::get_text) else { continue };
            let st = st.trim();
            let Some((kind, version)) = st.rsplit_once(':') else { continue };
            if !matches!(kind, "urn:schemas-upnp-org:service:WANIPConnection" | "urn:schemas-upnp-org:service:WANPPPConnection")
                || version.parse::<u32>().is_err() { continue; }
            let Some(control) = node.get_child("controlURL").and_then(Element::get_text) else { continue };
            let control = control.trim();
            if control.is_empty() { continue; }
            if let Ok(url) = base.join(control) {
                if matches!(url.scheme(), "http" | "https") {
                    return Ok(Gateway { control: url.to_string(), service: st.to_owned() });
                }
            }
        } else {
            pending.extend(node.children.iter().rev().filter_map(XMLNode::as_element));
        }
    }
    err("Роутер не умеет пробрасывать порты: служба UPnP IGD не найдена")
}

async fn service_info(client: &reqwest::Client, location: &str) -> Res<Gateway> {
    let xml = client
        .get(location)
        .timeout(WAIT_HTTP)
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?;
    gateway_from_description(&xml, location)
}

/// Ищет шлюз в локальной сети и возвращает его службу и наш локальный адрес.
async fn discover(client: &reqwest::Client) -> Res<(Gateway, IpAddr)> {
    let sock = UdpSocket::bind("0.0.0.0:0").await?;
    let msg = format!(
        "M-SEARCH * HTTP/1.1\r\nHOST: {SSDP_ADDR}\r\nMAN: \"ssdp:discover\"\r\nMX: 2\r\nST: {SSDP_ST}\r\n\r\n"
    );
    // Без connect: на Windows соединение с multicast-адресом запрещено.
    sock.send_to(msg.as_bytes(), SSDP_ADDR).await?;

    let mut buf = [0u8; 4096];
    let deadline = tokio::time::Instant::now() + WAIT_SSDP;
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        if left.is_zero() {
            break;
        }
        let Ok(Ok((n, from))) = tokio::time::timeout(left, sock.recv_from(&mut buf)).await else {
            break;
        };
        let text = String::from_utf8_lossy(&buf[..n]).to_string();
        let Some(loc) = header(&text, "location") else {
            continue;
        };
        if let Ok(g) = service_info(client, &loc).await {
            // Шлюз ответил — маршрут до него известен, значит и свой адрес тоже.
            return Ok((g, local_ip_for(from)));
        }
    }
    err("Роутер не отвечает по UPnP. Включите UPnP в его настройках или пробросьте порт вручную")
}

/// Свой адрес в сети: запрос «в пустоту» — пакеты не уходят, но маршрут известен.
fn local_ip_for(target: std::net::SocketAddr) -> IpAddr {
    std::net::UdpSocket::bind("0.0.0.0:0")
        .and_then(|s| {
            s.connect(target)?;
            s.local_addr()
        })
        .map(|a| a.ip())
        .unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST))
}

fn soap_error(text: &str) -> String {
    tag(text, "errorDescription")
        .or_else(|| tag(text, "errorCode"))
        .unwrap_or_else(|| text.chars().take(120).collect::<String>().trim().to_string())
}

async fn soap(
    client: &reqwest::Client,
    g: &Gateway,
    action: &str,
    args: &str,
) -> Res<String> {
    let body = format!(
        "<?xml version=\"1.0\"?>\r\n<s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" \
s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\"><s:Body><u:{action} \
xmlns:u=\"{svc}\">{args}</u:{action}></s:Body></s:Envelope>",
        svc = g.service,
    );
    let resp = client
        .post(&g.control)
        .header("Content-Type", "text/xml; charset=\"utf-8\"")
        .header("SOAPAction", format!("\"{}#{action}\"", g.service))
        .timeout(WAIT_HTTP)
        .body(body)
        .send()
        .await?;
    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        // IGD 714: Delete has reached the intended end state.
        if action == "DeletePortMapping" && tag(&text, "errorCode").as_deref() == Some("714") { return Ok(text); }
        let why = soap_error(&text);
        return err(if why.is_empty() {
            format!("Роутер отказался открыть порт (HTTP {status})")
        } else {
            format!("Роутер отказался открыть порт: {why}")
        });
    }
    Ok(text)
}

fn mapping_args(ip: IpAddr, port: u16) -> String {
    format!(
        "<NewRemoteHost></NewRemoteHost><NewExternalPort>{port}</NewExternalPort>\
<NewProtocol>TCP</NewProtocol><NewInternalPort>{port}</NewInternalPort>\
<NewInternalClient>{ip}</NewInternalClient><NewEnabled>1</NewEnabled>\
<NewPortMappingDescription>{DESC}</NewPortMappingDescription><NewLeaseDuration>{LEASE_SECONDS}</NewLeaseDuration>"
    )
}

const RENEW_AFTER: Duration = Duration::from_secs(LEASE_SECONDS / 2);
const RETRY_AFTER: Duration = Duration::from_secs(30);

/// Timer is cancelled by an explicit close even if the gateway rejects Delete.
/// Never re-add a mapping after its lease expired or the owning world closed.
async fn maintain(ticket: u64, mut stop: tokio::sync::watch::Receiver<bool>) {
    let mut delay = RENEW_AFTER;
    loop {
        tokio::select! {
            _ = stop.changed() => break,
            _ = tokio::time::sleep(delay) => {}
        }
        let _change = TRANSITION.lock().await;
        if *stop.borrow() { break; }
        match renew_locked(ticket).await {
            Ok(true) => delay = RENEW_AFTER,
            Ok(false) => break,
            Err(_) => delay = RETRY_AFTER,
        }
    }
}

async fn renew_locked(ticket: u64) -> Res<bool> {
    let Some(a) = ACTIVE.lock().unwrap().clone() else { return Ok(false); };
    if a.ticket != ticket || *a.stop.borrow() || a.expires <= Instant::now()
        || owner_of(&a.profile_id, a.port) != Some(a.owner) { return Ok(false); }
    let g = Gateway { control: a.control, service: a.service };
    let acknowledged_until = Instant::now() + Duration::from_secs(LEASE_SECONDS);
    soap(&client(), &g, "AddPortMapping", &mapping_args(a.ip, a.port)).await?;
    if let Some(current) = ACTIVE.lock().unwrap().as_mut() {
        current.expires = acknowledged_until;
    }
    if owner_of(&a.profile_id, a.port) != Some(a.owner) {
        unshare_locked().await?;
        return Ok(false);
    }
    Ok(true)
}

/// Пробрасывает порт на этом компьютере и возвращает адрес для друзей.
pub async fn share(id:&str, port: u16) -> Res<Share> {
    share_with_discovery(id, port, |client| async move { discover(&client).await }).await
}

async fn share_with_discovery<F>(
    id: &str,
    port: u16,
    discover_gateway: impl FnOnce(reqwest::Client) -> F,
) -> Res<Share>
where F: std::future::Future<Output = Res<(Gateway, IpAddr)>> {
    let _change = TRANSITION.lock().await;
    let owner = owner_of(id, port).ok_or_else(||crate::error::AppError::Msg("Этот мир профиля не открыт для сети".into()))?;
    // A profile switch is not consent to disconnect another profile.
    if ACTIVE.lock().unwrap().as_ref().is_some_and(|a| a.profile_id != id && a.expires > Instant::now()) {
        return err("Доступ через роутер открыт для другого профиля. Сначала закройте его.");
    }
    if let Some(current) = active().filter(|a| a.profile_id == id && a.port == port) {
        return Ok(current);
    }
    let client = client();
    // Discovery can fail without changing mappings. Do it before deleting an
    // old same-profile mapping; only proceed while the requested world is live.
    let (g, ip) = discover_gateway(client.clone()).await?;
    if ip.is_unspecified() || ip.is_loopback() {
        return err("Не удалось определить адрес компьютера в локальной сети");
    }
    let args = mapping_args(ip, port);
    if owner_of(id,port) != Some(owner) { return err("Мир закрылся до публикации"); }
    unshare_locked().await?;
    if owner_of(id,port) != Some(owner) { return err("Мир закрылся до публикации"); }
    let local = format!("{ip}:{port}");
    let expires = Instant::now() + Duration::from_secs(LEASE_SECONDS);
    soap(&client, &g, "AddPortMapping", &args).await?;
    let ticket = GENERATION.fetch_add(1, Ordering::Relaxed);
    let (stop, closed) = tokio::sync::watch::channel(false);
    // Record the acknowledged mapping before any additional network wait.
    *ACTIVE.lock().unwrap() = Some(Active {
        profile_id: id.into(), owner, ticket, ip, stop, expires, port,
        control: g.control.clone(),service:g.service.clone(),host:String::new(),local:local.clone(),
    });
    if owner_of(id,port) != Some(owner) { unshare_locked().await?; return err("Мир уже закрыт"); }

    let host = match soap(&client, &g, "GetExternalIPAddress", "").await {
        Ok(text) => tag(&text, "NewExternalIPAddress").unwrap_or_default(),
        Err(_) => String::new(),
    };
    let host = if host == "0.0.0.0" { String::new() } else { host };
    if let Some(a)=ACTIVE.lock().unwrap().as_mut(){ a.host=host.clone(); }
    if owner_of(id,port) != Some(owner) { unshare_locked().await?; return err("Мир уже закрыт"); }
    tokio::spawn(maintain(ticket, closed));
    Ok(Share { profile_id: id.into(), port, host, local })
}

/// Закрывает проброс, если он был открыт.
pub async fn unshare(id: &str) -> Res<()> {
    let _change = TRANSITION.lock().await;
    if ACTIVE.lock().unwrap().as_ref().is_some_and(|a| a.profile_id != id) {
        return err("Проброс принадлежит другому профилю");
    }
    unshare_locked().await
}

async fn unshare_locked() -> Res<()> {
    let current=ACTIVE.lock().unwrap().clone();
    let Some(a) = current else {
        return Ok(());
    };
    a.stop.send_replace(true);
    if a.expires <= Instant::now() { *ACTIVE.lock().unwrap()=None; return Ok(()); }
    let client = client();
    let g = Gateway {
        control: a.control,
        service: a.service,
    };
    let args = format!(
        "<NewRemoteHost></NewRemoteHost><NewExternalPort>{}</NewExternalPort>\
<NewProtocol>TCP</NewProtocol>",
        a.port
    );
    soap(&client, &g, "DeletePortMapping", &args).await?;
    *ACTIVE.lock().unwrap()=None;
    Ok(())
}

/// Открыт ли проброс прямо сейчас.
pub fn active() -> Option<Share> {
    ACTIVE.lock().unwrap().as_ref().filter(|a| a.expires > Instant::now() && owner_of(&a.profile_id, a.port) == Some(a.owner)).map(|a| Share {
        profile_id: a.profile_id.clone(),
        port: a.port,
        host: a.host.clone(),
        local: a.local.clone(),
    })
}

/// Only lines emitted by the current Java process may publish its port.
static GENERATION: AtomicU64 = AtomicU64::new(1);
static GAMES: Lazy<Mutex<HashMap<String,(u64,Option<u16>)>>> = Lazy::new(||Mutex::new(HashMap::new()));
pub struct GameSession { id:String, pub generation:u64 }
pub fn game_started(id:&str) -> GameSession {
    let generation=GENERATION.fetch_add(1,Ordering::Relaxed);
    GAMES.lock().unwrap().insert(id.into(),(generation,None));
    GameSession { id:id.into(),generation }
}
fn release_mapping(ticket: Option<u64>) {
    let Some(ticket) = ticket else { return; };
    if let Ok(handle)=tokio::runtime::Handle::try_current() {
        handle.spawn(async move {
            let _change=TRANSITION.lock().await;
            let matches=ACTIVE.lock().unwrap().as_ref().is_some_and(|a|a.ticket==ticket);
            if matches {let _=unshare_locked().await;}
        });
    }
}
impl Drop for GameSession {
    fn drop(&mut self) {
        let ticket = {
            let active = ACTIVE.lock().unwrap();
            let mut games = GAMES.lock().unwrap();
            if games.get(&self.id).is_some_and(|(g,_)| *g == self.generation) {
                games.remove(&self.id);
            }
            active.as_ref().filter(|a| a.owner == self.generation).map(|a| a.ticket)
        };
        release_mapping(ticket);
    }
}
pub(crate) fn game_message(line:&str)->Option<&str> {
    let (header,msg)=line.split_once("/INFO]")?;
    let thread=header.rsplit('[').next()?;
    if !matches!(thread,"Server thread"|"Render thread"|"Client thread") {return None;}
    // Vanilla and common Forge log patterns. Do not interpret text inside chat messages.
    if let Some(msg)=msg.strip_prefix(": "){return Some(msg);}
    let (logger,msg)=msg.strip_prefix(" [")?.split_once("]: ")?;
    if logger.contains(']') {return None;}
    Some(msg)
}
pub fn game_line(id:&str,generation:u64,line:&str) {
    let Some(msg)=game_message(line) else {return;};
    let close=matches!(msg.trim(),"Stopping server"|"Stopping integrated server"|"Stopping!");
    let port=lan_message_port(msg);
    if !close && port.is_none(){return;}
    // Capture the exact outstanding mapping while changing world identity.
    // A queued close must not erase a newly acknowledged share in this process.
    let ticket = {
        let active = ACTIVE.lock().unwrap();
        let mut games = GAMES.lock().unwrap();
        let Some((g, old)) = games.get_mut(id) else { return; };
        if *g != generation { return; }
        let next = if close {None} else {port};
        if *old == next {return;}
        let previous = std::mem::replace(old, next);
        active.as_ref().filter(|a| a.owner == generation && Some(a.port) == previous).map(|a| a.ticket)
    };
    release_mapping(ticket);

}
pub fn live_port(id:&str)->Option<u16>{ GAMES.lock().unwrap().get(id).and_then(|(_,p)|*p) }
fn owner_of(id:&str,port:u16)->Option<u64>{
    GAMES.lock().unwrap().get(id).and_then(|(g,p)|(*p==Some(port) && port!=0).then_some(*g))
}
pub async fn lan_port(id:&str)->Res<Option<u16>> { Ok(live_port(id)) }

/// Строка с портом LAN. Версии и моды пишут по-разному:
/// `Published LAN server on port 56770` (1.20+),
/// `Starting Minecraft server on *:54321` (выделенный сервер),
/// `Started serving on 54321` (одиночная игра в других версиях),
/// `Started on port 54321` (старые версии).
fn lan_message_port(line: &str) -> Option<u16> {
    for key in [
        "Published LAN server on port",
        "LAN server on port",
        "Starting Minecraft server on",
        "Started serving on",
        "Started on port",
        "hosted on port",
    ] {
        let Some(tail)=line.strip_prefix(key).and_then(|t|t.strip_prefix(' ')) else {continue;};
        let tail = tail.trim().trim_end_matches('.');
        let port = tail.rsplit_once(':').map(|(_, p)| p).unwrap_or(tail);
        let Ok(port) = port.trim().parse::<u16>() else {
            continue;
        };
        if port > 0 {
            return Some(port);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lan_line(line: &str) -> Option<u16> {
        game_message(line).and_then(lan_message_port)
    }

    static GATEWAY_TEST: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    #[tokio::test]
    async fn only_current_requested_live_lease_is_renewed() {
        use tokio::io::{AsyncReadExt,AsyncWriteExt};
        let _fixture = GATEWAY_TEST.lock().await;
        let listener=tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr=listener.local_addr().unwrap();
        let router=tokio::spawn(async move {
            let (mut client,_) = listener.accept().await.unwrap();
            let mut request=Vec::new(); let mut buf=[0;512];
            while !request.windows(13).any(|s|s==b"</s:Envelope>"){
                let n=client.read(&mut buf).await.unwrap();
                assert!(n>0);request.extend_from_slice(&buf[..n]);assert!(request.len()<8192);
            }
            let request = String::from_utf8_lossy(&request);
            assert!(request.contains("AddPortMapping") && request.contains("<NewLeaseDuration>3600</NewLeaseDuration>"));
            client.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await.unwrap();
        });
        let id = "renew-fixture";
        let session = game_started(id);
        game_line(id,session.generation,"[Render thread/INFO]: Published LAN server on port 31313");
        let (stop, _) = tokio::sync::watch::channel(false);
        *ACTIVE.lock().unwrap() = Some(Active{profile_id:id.into(), owner:session.generation,ticket:42,
            stop:stop.clone(),ip:"127.0.0.1".parse().unwrap(),expires:Instant::now()+Duration::from_secs(2),
            port:31313,control:format!("http://{addr}/igd"),service:"fixture".into(),host:String::new(),local:"127.0.0.1:31313".into()});
        assert!(!renew_locked(41).await.unwrap());
        assert!(renew_locked(42).await.unwrap());
        router.await.unwrap();
        assert!(ACTIVE.lock().unwrap().as_ref().unwrap().expires > Instant::now()+Duration::from_secs(3000));
        stop.send_replace(true);
        assert!(!renew_locked(42).await.unwrap());
        assert!(unshare("other-profile").await.is_err());
        ACTIVE.lock().unwrap().as_mut().unwrap().expires=Instant::now();
        assert!(active().is_none());
        unshare(id).await.unwrap();
        assert!(!renew_locked(42).await.unwrap());
    }
    #[test]
    fn reads_lan_port_from_log_line() {
        let line = "[12:00:00] [Server thread/INFO]: Starting Minecraft server on *:54321";
        assert_eq!(lan_line(line), Some(54321));
        let ip = "[12:00:00] [Server thread/INFO]: Starting Minecraft server on 0.0.0.0:25565";
        assert_eq!(lan_line(ip), Some(25565));
        // Одиночная игра: «Открыть для сети» (реальная строка из лога 1.20.1).
        let published = "[10:16:12] [Render thread/INFO]: Published LAN server on port 56770";
        assert_eq!(lan_line(published), Some(56770));
        let serving = "[18:20:31] [Render thread/INFO]: Started serving on 54545";
        assert_eq!(lan_line(serving), Some(54545));
        // Старые версии.
        assert_eq!(lan_line("[12:00:00] [Server thread/INFO]: Started on port 25566"), Some(25566));
        // Чат e4mc: домен вместо порта — не наш случай.
        assert_eq!(lan_line("[CHAT] Local game hosted on domain [verdict-steep.de.e4mc.link]"), None);
        assert_eq!(lan_line("что-то другое"), None);
        assert_eq!(lan_line("Started serving on 0"), None);
    }

    #[test]
    fn only_current_process_can_publish_its_own_world() {
        let a=game_started("net-fixture-a"); let b=game_started("net-fixture-b");
        let line="[12:00:00] [Render thread/INFO]: Published LAN server on port 51444";
        game_line("net-fixture-a",a.generation,line);
        assert_eq!(live_port("net-fixture-a"),Some(51444));
        assert_eq!(live_port("net-fixture-b"),None);
        game_line("net-fixture-b",b.generation,"[Render thread/INFO]: [CHAT] Published LAN server on port 1234");
        assert_eq!(live_port("net-fixture-b"),None);
        game_line("net-fixture-a",a.generation,"[Server thread/INFO]: Stopping server");
        assert_eq!(live_port("net-fixture-a"),None);
        let new=game_started("net-fixture-a");
        game_line("net-fixture-a",a.generation,line);
        assert_eq!(live_port("net-fixture-a"),None);
        drop(a); game_line("net-fixture-a",new.generation,line);
        assert_eq!(live_port("net-fixture-a"),Some(51444));
        drop(new); assert_eq!(live_port("net-fixture-a"),None);
    }

    #[tokio::test]
    async fn failed_gateway_delete_is_retryable_then_ack_releases_ownership() {
        let _fixture = GATEWAY_TEST.lock().await;
        use tokio::io::{AsyncReadExt,AsyncWriteExt};
        let listener=tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr=listener.local_addr().unwrap();
        let router=tokio::spawn(async move {
            for status in ["503 Service Unavailable","200 OK"] {
                let (mut client,_)=listener.accept().await.unwrap();
                let mut request=Vec::new(); let mut buf=[0;512];
                while !request.windows(13).any(|s|s==b"</s:Envelope>"){
                    let n=client.read(&mut buf).await.unwrap();
                    assert!(n>0);request.extend_from_slice(&buf[..n]);assert!(request.len()<8192);
                }
                assert!(String::from_utf8_lossy(&request).contains("DeletePortMapping"));
                let response=format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                client.write_all(response.as_bytes()).await.unwrap();
            }
        });
        let session = game_started("delete-fixture");
        game_line("delete-fixture",session.generation,"[Render thread/INFO]: Published LAN server on port 31000");
        *ACTIVE.lock().unwrap()=Some(Active{profile_id:"delete-fixture".into(),owner:session.generation,ticket:1,ip:"127.0.0.1".parse().unwrap(),stop:tokio::sync::watch::channel(false).0,expires:Instant::now()+Duration::from_secs(60),
            control:format!("http://{addr}/igd"),service:"fixture".into(),port:31000,host:String::new(),local:"127.0.0.1:31000".into()});
        assert!(unshare("delete-fixture").await.is_err());
        assert_eq!(active().unwrap().port,31000);
        unshare("delete-fixture").await.unwrap(); assert!(active().is_none()); router.await.unwrap();
    }

    #[tokio::test]
    async fn router_share_does_not_replace_other_owners_or_delete_before_failed_discovery() {
        let _fixture = GATEWAY_TEST.lock().await;
        let a = game_started("router-owner-a");
        let b = game_started("router-owner-b");
        game_line("router-owner-a", a.generation, "[Render thread/INFO]: Published LAN server on port 31200");
        game_line("router-owner-b", b.generation, "[Render thread/INFO]: Published LAN server on port 31201");
        let (stop, _) = tokio::sync::watch::channel(false);
        *ACTIVE.lock().unwrap() = Some(Active {
            profile_id: "router-owner-a".into(), owner: a.generation, ticket: 273,
            stop: stop.clone(), ip: IpAddr::V4(Ipv4Addr::LOCALHOST), expires: Instant::now() + Duration::from_secs(60),
            control: String::new(), service: "fixture".into(), port: 31200, host: String::new(), local: "127.0.0.1:31200".into(),
        });
        let unused = |_| async { panic!("no discovery for a refused or already-active share"); };
        let other = share_with_discovery("router-owner-b", 31201, unused).await;
        assert!(other.err().unwrap().to_string().contains("другого профиля"));
        assert_eq!(share_with_discovery("router-owner-a", 31200, unused).await.unwrap().port, 31200);
        assert!(!*stop.borrow());

        // Emulate the same profile reporting a new live port while this
        // still-owned router mapping awaits cleanup. No router/test network.
        GAMES.lock().unwrap().insert("router-owner-a".into(), (a.generation, Some(31202)));
        let failure = share_with_discovery("router-owner-a", 31202, |_| async {
            err("fixture discovery unavailable")
        }).await;
        assert_eq!(failure.err().unwrap().to_string(), "fixture discovery unavailable");
        assert_eq!(ACTIVE.lock().unwrap().as_ref().unwrap().ticket, 273);
        assert!(!*stop.borrow());
        *ACTIVE.lock().unwrap() = None;
    }

    #[test]
    fn tag_and_header_parsing() {
        let xml = "<service><serviceType>urn:schemas-upnp-org:service:WANIPConnection:1</serviceType><controlURL>/ctl</controlURL></service>";
        assert_eq!(
            tag(xml, "controlURL").as_deref(),
            Some("/ctl")
        );
        let ssdp = "HTTP/1.1 200 OK\r\nLOCATION: http://192.168.0.1:1900/igd.xml\r\n";
        assert_eq!(
            header(ssdp, "location").as_deref(),
            Some("http://192.168.0.1:1900/igd.xml")
        );
    }

    #[tokio::test]
    async fn description_fetch_recognizes_exact_wan_service_elements() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = tokio::spawn(async move {
            for (name, base) in [
                ("WANIPConnection", String::new()),
                ("WANPPPConnection", format!("<UPnP:URLBase>http://{addr}/custom/</UPnP:URLBase>")),
            ] {
                let xml = format!(r#"
                    <UPnP:root xmlns:UPnP="urn:schemas-upnp-org:device-1-0">
                      {base}<UPnP:device><UPnP:deviceList><UPnP:device><UPnP:serviceList>
                        <UPnP:service>
                            <UPnP:serviceType>urn:schemas-upnp-org:service:WANCommonInterfaceConfig:1</UPnP:serviceType>
                            <UPnP:controlURL>unrelated</UPnP:controlURL>
                        </UPnP:service>
                        <UPnP:service>
                            <UPnP:serviceType>urn:schemas-upnp-org:service:{name}:1</UPnP:serviceType>
                            <UPnP:serviceId>urn:upnp-org:serviceId:Connection</UPnP:serviceId>
                            <UPnP:controlURL>ctl?first=1&amp;second=2</UPnP:controlURL>
                        </UPnP:service>
                      </UPnP:serviceList></UPnP:device></UPnP:deviceList></UPnP:device>
                    </UPnP:root>"#);
                let (mut client, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                let mut buf = [0; 512];
                while !request.windows(4).any(|s| s == b"\r\n\r\n") {
                    let n = client.read(&mut buf).await.unwrap();
                    assert!(n > 0);
                    request.extend_from_slice(&buf[..n]);
                    assert!(request.len() < 4096);
                }
                assert!(request.starts_with(b"GET /fixtures/igd.xml "));
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{xml}",
                    xml.len(),
                );
                client.write_all(response.as_bytes()).await.unwrap();
            }
        });
        let client = reqwest::Client::builder().no_proxy().timeout(Duration::from_secs(3)).build().unwrap();
        for (name, path) in [("WANIPConnection", "fixtures"), ("WANPPPConnection", "custom")] {
            let gateway = service_info(&client, &format!("http://{addr}/fixtures/igd.xml")).await.unwrap();
            assert_eq!(gateway.service, format!("urn:schemas-upnp-org:service:{name}:1"));
            assert_eq!(gateway.control, format!("http://{addr}/{path}/ctl?first=1&second=2"));
        }
        router.await.unwrap();
    }
}
