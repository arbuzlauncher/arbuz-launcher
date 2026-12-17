//! Microsoft — вход по коду устройства (device code) + цепочка Xbox Live →
//! XSTS → Minecraft (ТЗ §8.3).
//!
//! Схема взята из открытой библиотеки MinecraftAuth (RaphiMC): используется
//! приложение Microsoft первого лица с title-id `00000000402b5328` в окружении
//! LIVE (`login.live.com/oauth20_*`) и область
//! `service::user.auth.xboxlive.com::MBI_SSL`. Такой client id уже одобрен для
//! Minecraft API, поэтому вход работает без регистрации собственного
//! приложения в Azure. Тикет Xbox Live для такого токена помечается `t=`
//! (для своего Azure-приложения с областью `XboxLive.signin` — `d=`).
//! Свой Azure client id можно задать переменной сборки `ARBUZ_MS_CLIENT_ID`.

use crate::error::{err, AppError, Res};
use crate::models::{Account, AccountKind};
use crate::state::AppState;
use serde_json::{json, Value};
use std::collections::VecDeque;
use tokio::sync::watch;
use uuid::Uuid;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};

/// title-id приложения Minecraft (как в MinecraftAuth). Это не UUID, а
/// «title id» старого образца — отсюда окружение LIVE и тикет `t=`.
const TITLE_CLIENT_ID: &str = "00000000402b5328";
/// Необязательное переопределение своим Azure client id при сборке.
const ENV_CLIENT_ID: Option<&str> = option_env!("ARBUZ_MS_CLIENT_ID");

const SCOPE_TITLE: &str = "service::user.auth.xboxlive.com::MBI_SSL";
const SCOPE_AZURE: &str = "XboxLive.signin offline_access";

/// Страница входа Microsoft, если ответ не содержит `verification_uri`.
const DEFAULT_LINK: &str = "https://www.microsoft.com/link";
/// Столько ждём подтверждения в браузере (устройство живёт 15 минут).
const MAX_POLL_SECS: u64 = 900;

/// Окружение авторизации Microsoft (аналог `MsaEnvironment` из MinecraftAuth).
struct Env {
    device_code_url: &'static str,
    token_url: &'static str,
    scope: &'static str,
    /// true — title id: тикет `t=`, `grant_type=device_code`.
    title: bool,
}

const ENV_LIVE: Env = Env {
    device_code_url: "https://login.live.com/oauth20_connect.srf",
    token_url: "https://login.live.com/oauth20_token.srf",
    scope: SCOPE_TITLE,
    title: true,
};

const ENV_ONLINE: Env = Env {
    device_code_url: "https://login.microsoftonline.com/consumers/oauth2/v2.0/devicecode",
    token_url: "https://login.microsoftonline.com/consumers/oauth2/v2.0/token",
    scope: SCOPE_AZURE,
    title: false,
};

/// Клиентский идентификатор: свой из сборки, иначе встроенный title-id.
fn client_id() -> &'static str {
    ENV_CLIENT_ID
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(TITLE_CLIENT_ID)
}

/// Выбор окружения по виду client id.
fn env_for(id: &str) -> &'static Env {
    if is_dashed_uuid(id) {
        &ENV_ONLINE
    } else {
        &ENV_LIVE
    }
}

fn is_dashed_uuid(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() != 36 {
        return false;
    }
    b.iter().enumerate().all(|(i, c)| match i {
        8 | 13 | 18 | 23 => *c == b'-',
        _ => c.is_ascii_hexdigit(),
    })
}

fn default_interval() -> u64 {
    5
}

#[derive(serde::Serialize, serde::Deserialize, Clone)]
pub struct DeviceCode {
    #[serde(skip_serializing)]
    pub device_code: String,
    pub user_code: String,
    #[serde(default)]
    pub verification_uri: String,
    /// Готовая ссылка для браузера: страница подставит код сама.
    #[serde(default)]
    pub verification_url: String,
    #[serde(default)]
    pub expires_in: u64,
    #[serde(default = "default_interval")]
    pub interval: u64,
}

/// A distinct lease for each modal attempt. Closing an old modal cannot
/// cancel a newer one. A bounded tombstone list also handles cancel-before-begin IPC.
#[derive(Default)]
pub(crate) struct MsLoginState {
    current: Option<Attempt>,
    cancelled: VecDeque<Uuid>,
}

struct Attempt {
    id: Uuid,
    cancel: watch::Sender<bool>,
    device: Option<(DeviceCode, Instant)>,
    polling: bool,
}

impl MsLoginState {
    fn register(&mut self, id: Uuid) -> Res<watch::Receiver<bool>> {
        if self.cancelled.contains(&id) || self.current.as_ref().is_some_and(|a| a.id == id) {
            return err("Вход отменён");
        }
        if let Some(old) = self.current.take() {
            old.cancel.send_replace(true);
        }
        let (cancel, receiver) = watch::channel(false);
        self.current = Some(Attempt { id, cancel, device: None, polling: false });
        Ok(receiver)
    }

    fn current(&mut self, id: Uuid) -> Res<&mut Attempt> {
        self.current.as_mut().filter(|a| a.id == id)
            .ok_or_else(|| AppError::Msg("Вход отменён".into()))
    }

    fn cancel(&mut self, id: Uuid) {
        if !self.cancelled.contains(&id) {
            if self.cancelled.len() >= 64 {
                self.cancelled.pop_front();
            }
            self.cancelled.push_back(id);
        }
        self.finish(id);
    }

    fn finish(&mut self, id: Uuid) {
        if self.current.as_ref().is_some_and(|a| a.id == id) {
            if let Some(attempt) = self.current.take() {
                attempt.cancel.send_replace(true);
            }
        }
    }
}

fn attempt_id(value: &str) -> Res<Uuid> {
    Uuid::parse_str(value).map_err(|_| AppError::Msg("Некорректная попытка входа".into()))
}

async fn cancelled(receiver: &mut watch::Receiver<bool>) {
    let _ = receiver.wait_for(|flag| *flag).await;
}

/// Результат входа в Minecraft-сервисы.
struct McLogin {
    mc_token: String,
    expires_at: i64,
    uuid: String,
    name: String,
}

/// Текущий этап входа — фронтенд показывает его вместо «ничего не происходит».
#[derive(Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MsStep {
    pub attempt_id: String,
    pub text: String,
}

fn step(app: &AppHandle, attempt_id: Uuid, text: &str) {
    let _ = app.emit("ms-step", MsStep { attempt_id: attempt_id.to_string(), text: text.to_string() });
}

/// Ссылка на страницу входа с уже подставленным кодом (`otc`).
/// Если `otc` уже есть в адресе (его возвращает Azure v2), не дублируем.
fn with_otc(base: &str, code: &str) -> String {
    if base.contains("otc=") {
        return base.to_string();
    }
    let sep = if base.contains('?') { '&' } else { '?' };
    format!("{base}{sep}otc={}", urlencoding::encode(code))
}

/// Шаг 1: запрашиваем код устройства.
pub async fn begin(state: &AppState, id: &str) -> Res<DeviceCode> {
    let id = attempt_id(id)?;
    let mut receiver = state.ms_login.lock().await.register(id)?;
    let result = tokio::select! {
        biased;
        _ = cancelled(&mut receiver) => err("Вход отменён"),
        code = request_code(state) => code,
    };
    let mut login = state.ms_login.lock().await;
    match result {
        Ok(code) => {
            let expires = if code.expires_in == 0 { MAX_POLL_SECS } else { code.expires_in.min(MAX_POLL_SECS) };
            login.current(id)?.device = Some((code.clone(), Instant::now() + Duration::from_secs(expires)));
            Ok(code)
        }
        Err(error) => {
            login.finish(id);
            Err(error)
        }
    }
}

async fn request_code(state: &AppState) -> Res<DeviceCode> {
    let id = client_id();
    let env = env_for(id);

    let mut form: Vec<(&str, &str)> = vec![("client_id", id), ("scope", env.scope)];
    if env.title {
        form.push(("response_type", "device_code"));
    }

    let r = state
        .http
        .post(env.device_code_url)
        .header("Accept", "application/json")
        .form(&form)
        .send()
        .await?;

    let status = r.status();
    let text = r.text().await?;
    let body: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    if !status.is_success() {
        return err(format!(
            "Microsoft не выдал код устройства ({}): {}",
            status.as_u16(),
            describe(&body)
        ));
    }

    let mut dc: DeviceCode = serde_json::from_value(body.clone())
        .map_err(|_| AppError::Msg("Microsoft вернул неожиданный ответ кода устройства".into()))?;
    if dc.device_code.is_empty() || dc.user_code.is_empty() {
        return err("Microsoft не вернул код устройства");
    }
    if dc.interval == 0 {
        dc.interval = default_interval();
    }

    // Ссылка, которую открываем в браузере: код подставится сам.
    let complete = str_of(&body, "verification_uri_complete");
    let base = if !complete.is_empty() {
        complete
    } else if !dc.verification_uri.is_empty() {
        dc.verification_uri.clone()
    } else {
        DEFAULT_LINK.to_string()
    };
    dc.verification_uri = base.clone();
    dc.verification_url = with_otc(&base, &dc.user_code);

    Ok(dc)
}

/// Cancel exactly the attempt that owned the dismissed modal.
pub async fn cancel(state: &AppState, id: &str) -> Res<()> {
    state.ms_login.lock().await.cancel(attempt_id(id)?);
    Ok(())
}

/// Wait for approval and exchange the lease's own code, never a renderer-supplied code.
pub async fn poll(app: &AppHandle, state: &AppState, id: &str) -> Res<Account> {
    let id = attempt_id(id)?;
    let (device, deadline, mut receiver) = {
        let mut login = state.ms_login.lock().await;
        let attempt = login.current(id)?;
        if attempt.polling {
            return err("Эта попытка входа уже выполняется");
        }
        let (device, deadline) = attempt.device.take()
            .ok_or_else(|| AppError::Msg("Код не готов. Начните вход заново.".into()))?;
        attempt.polling = true;
        (device, deadline, attempt.cancel.subscribe())
    };
    crate::plugins::hook("auth.microsoft.poll", json!({ "interval": device.interval }));
    let credentials = tokio::select! {
        biased;
        _ = cancelled(&mut receiver) => err("Вход отменён"),
        result = authenticate(app, state, id, &device, deadline) => result,
    };
    let mut login_state = state.ms_login.lock().await;
    if login_state.current(id).is_err() {
        return err("Вход отменён");
    }
    // Linearization point: either cancel/new begin has already invalidated the
    // lease, or this short commit wins before a later cancel is processed.
    let result = match credentials {
        Ok((login, ms_refresh)) => persist_login(app, id, login, ms_refresh).await,
        Err(error) => Err(error),
    };
    login_state.finish(id);
    result
}

async fn authenticate(
    app: &AppHandle,
    state: &AppState,
    attempt: Uuid,
    device: &DeviceCode,
    deadline: Instant,
) -> Res<(McLogin, String)> {
    let id = client_id();
    let env = env_for(id);
    let mut interval = device.interval.clamp(1, 15);
    let mut net_errors = 0u32;

    step(app, attempt, "Ожидание подтверждения в браузере");
    let (ms_access, ms_refresh) = loop {
        if Instant::now() >= deadline {
            return err("Код устройства истёк. Войдите заново.");
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        tokio::time::sleep(Duration::from_secs(interval).min(remaining)).await;
        if Instant::now() >= deadline {
            return err("Код устройства истёк. Войдите заново.");
        }

        let r = match state
            .http
            .post(env.token_url)
            .header("Accept", "application/json")
            .form(&[
                ("client_id", id),
                ("grant_type", grant_type(env)),
                ("device_code", device.device_code.as_str()),
            ])
            .send()
            .await
        {
            Ok(r) => r,
            Err(e) => {
                // Сеть отвалилась — это не отказ входа, продолжаем ждать.
                net_errors += 1;
                if net_errors > 10 {
                    return err(format!("Нет связи с Microsoft: {e}"));
                }
                continue;
            }
        };

        let status = r.status();
        let text = r.text().await?;
        let body: Value = serde_json::from_str(&text).unwrap_or(Value::Null);

        if status.is_success() {
            let access = str_of(&body, "access_token");
            let refresh = str_of(&body, "refresh_token");
            break (access, refresh);
        }

        match str_of(&body, "error").as_str() {
            "authorization_pending" => continue,
            "slow_down" => {
                interval += 5;
                continue;
            }
            other => return Err(AppError::Msg(oauth_message(other, &body))),
        }
    };

    if ms_access.is_empty() {
        return err("Microsoft не вернул токен доступа");
    }

    step(app, attempt, "Авторизация в Xbox Live");
    let login = mc_login_quiet(&state.http, env, &ms_access).await?;
    Ok((login, ms_refresh))
}

async fn persist_login(app: &AppHandle, attempt: Uuid, login: McLogin, ms_refresh: String) -> Res<Account> {
    step(app, attempt, "Сохранение аккаунта");
    super::secret_set(
        &login.uuid,
        &json!({
            "msRefresh": ms_refresh,
            "mcToken": login.mc_token,
            "expiresAt": login.expires_at
        }),
    )?;

    let acc = Account {
        id: login.uuid,
        kind: AccountKind::Microsoft,
        name: login.name,
        note: "Microsoft".to_string(),
        plugin_provider: None,
    };
    if super::list().await?.iter().all(|a| a.id != acc.id) {
        super::add(acc.clone()).await?;
    }
    super::set_active(&acc.id).await?;
    Ok(acc)
}

/// Актуальный Minecraft-токен: при истечении обновляем MS-токен и проходим
/// цепочку заново (ТЗ §7.5, шаг 6).
pub async fn token(http: &reqwest::Client, acc: &Account) -> Res<String> {
    let secret = super::secret_get_checked(&acc.id)?
        .ok_or_else(|| AppError::AuthExpired("Нет данных входа Microsoft — войдите заново".into()))?;

    let mc = secret
        .get("mcToken")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    let expires = secret
        .get("expiresAt")
        .and_then(|x| x.as_i64())
        .unwrap_or(0);
    if !mc.is_empty() && expires > chrono::Utc::now().timestamp() + 60 {
        return Ok(mc);
    }

    let refresh = secret
        .get("msRefresh")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    if refresh.is_empty() {
        return Err(AppError::AuthExpired("Нет данных входа Microsoft — войдите заново".into()));
    }

    let id = client_id();
    let env = env_for(id);
    let r = http
        .post(env.token_url)
        .header("Accept", "application/json")
        .form(&[
            ("client_id", id),
            ("scope", env.scope),
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh.as_str()),
        ])
        .send()
        .await?;

    let status = r.status();
    let text = r.text().await?;
    let body: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    if !status.is_success() {
        let code = str_of(&body, "error");
        let message = oauth_message(&code, &body);
        if matches!(code.as_str(), "invalid_grant" | "invalid_token" | "interaction_required") {
            return Err(AppError::AuthExpired(format!("Сессия Microsoft истекла — войдите заново ({message})")));
        }
        return err(format!("Не удалось обновить сессию Microsoft: {message}"));
    }

    let ms_access = str_of(&body, "access_token");
    if ms_access.is_empty() {
        return err("Microsoft не вернул новый токен");
    }
    let new_refresh = {
        let s = str_of(&body, "refresh_token");
        if s.is_empty() {
            refresh
        } else {
            s
        }
    };

    let login = mc_login_quiet(http, env, &ms_access).await?;
    super::secret_set(
        &acc.id,
        &json!({
            "msRefresh": new_refresh,
            "mcToken": login.mc_token,
            "expiresAt": login.expires_at
        }),
    )?;
    Ok(login.mc_token)
}

/// Xbox Live → XSTS → Minecraft → профиль.
async fn mc_login_quiet(http: &reqwest::Client, env: &Env, ms_access: &str) -> Res<McLogin> {
    // 1. Xbox Live. Для title id тикет помечается `t=`, для Azure — `d=`.
    let ticket = if env.title {
        format!("t={ms_access}")
    } else {
        format!("d={ms_access}")
    };
    let r = http
        .post("https://user.auth.xboxlive.com/user/authenticate")
        .header("x-xbl-contract-version", "1")
        .header("Accept", "application/json")
        .json(&json!({
            "Properties": {
                "AuthMethod": "RPS",
                "SiteName": "user.auth.xboxlive.com",
                "RpsTicket": ticket
            },
            "RelyingParty": "http://auth.xboxlive.com",
            "TokenType": "JWT"
        }))
        .send()
        .await?;

    let status = r.status();
    let text = r.text().await?;
    let v: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    if !status.is_success() {
        return err(xbox_message(&v, status.as_u16()));
    }

    let xbl = str_of(&v, "Token");
    let uhs = v
        .pointer("/DisplayClaims/xui/0/uhs")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    if xbl.is_empty() || uhs.is_empty() {
        return err("Xbox Live не вернул токен");
    }

    // 2. XSTS.
    let r = http
        .post("https://xsts.auth.xboxlive.com/xsts/authorize")
        .header("x-xbl-contract-version", "1")
        .header("Accept", "application/json")
        .json(&json!({
            "Properties": { "SandboxId": "RETAIL", "UserTokens": [xbl] },
            "RelyingParty": "rp://api.minecraftservices.com/",
            "TokenType": "JWT"
        }))
        .send()
        .await?;

    let status = r.status();
    let text = r.text().await?;
    let v: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    if !status.is_success() {
        return err(xbox_message(&v, status.as_u16()));
    }
    let xsts = str_of(&v, "Token");
    if xsts.is_empty() {
        return err("XSTS не вернул токен");
    }

    // 3. Minecraft.
    let r = http
        .post("https://api.minecraftservices.com/authentication/login_with_xbox")
        .header("Accept", "application/json")
        .json(&json!({ "identityToken": format!("XBL3.0 x={uhs};{xsts}") }))
        .send()
        .await?;
    let status = r.status();
    let text = r.text().await?;
    let v: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    if !status.is_success() {
        let reason = str_of(&v, "errorMessage");
        if reason.is_empty() {
            let c = str_of(&v, "error");
            return err(format!(
                "Minecraft отклонил вход ({}{})",
                status.as_u16(),
                if c.is_empty() {
                    String::new()
                } else {
                    format!(": {c}")
                }
            ));
        }
        return err(format!("Minecraft отклонил вход: {reason}"));
    }

    let mc_token = str_of(&v, "access_token");
    if mc_token.is_empty() {
        return err("Minecraft не вернул токен доступа");
    }
    let expires_in = v.get("expires_in").and_then(|x| x.as_i64()).unwrap_or(86_400);
    let expires_at = chrono::Utc::now().timestamp() + expires_in;

    // 4. Профиль.
    let r = http
        .get("https://api.minecraftservices.com/minecraft/profile")
        .header("Accept", "application/json")
        .bearer_auth(&mc_token)
        .send()
        .await?;
    if r.status() == reqwest::StatusCode::NOT_FOUND {
        return err("На аккаунте нет лицензии Minecraft");
    }
    let status = r.status();
    let text = r.text().await?;
    let v: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    if !status.is_success() {
        return err(format!("Minecraft не вернул профиль игрока ({})", status.as_u16()));
    }

    let uuid = str_of(&v, "id");
    let name = str_of(&v, "name");
    if uuid.is_empty() || name.is_empty() {
        return err("Minecraft не вернул профиль игрока");
    }

    Ok(McLogin {
        mc_token,
        expires_at,
        uuid,
        name,
    })
}

/// `grant_type` для опроса токена: у LIVE — короткое значение.
fn grant_type(env: &Env) -> &'static str {
    if env.title {
        "device_code"
    } else {
        "urn:ietf:params:oauth:grant-type:device_code"
    }
}

fn str_of(v: &Value, key: &str) -> String {
    v.get(key)
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string()
}

/// Русский текст для ошибок Xbox Live / XSTS.
fn xbox_message(v: &Value, status: u16) -> String {
    match v.get("XErr").and_then(|x| x.as_u64()) {
        Some(2148916233) => return "У аккаунта нет Xbox-профиля".to_string(),
        Some(2148916238) => return "Детский аккаунт: нужен семейный доступ".to_string(),
        _ => {}
    }
    match status {
        401 => "Xbox Live отклонил вход: проверьте учётную запись".to_string(),
        403 => "Xbox Live отклонил вход (403): нет доступа к Minecraft".to_string(),
        _ => format!("Xbox Live отклонил вход ({status})"),
    }
}

/// Русский текст для ошибок OAuth device code.
fn oauth_message(code: &str, body: &Value) -> String {
    match code {
        "" => describe(body),
        "authorization_declined" => "Вход отклонён в браузере".to_string(),
        "expired_token" | "code_expired" => "Код устройства истёк. Войдите заново.".to_string(),
        "bad_verification_code" => "Неверный код устройства. Войдите заново.".to_string(),
        "invalid_client" => {
            "Приложение не зарегистрировано в Microsoft. Проверьте ARBUZ_MS_CLIENT_ID".to_string()
        }
        "unauthorized_client" => {
            "Приложение не разрешено для входа. Проверьте ARBUZ_MS_CLIENT_ID".to_string()
        }
        _ => describe(body),
    }
}

/// Человекочитаемый текст ошибки OAuth из тела ответа.
fn describe(body: &Value) -> String {
    if let Some(d) = body.get("error_description").and_then(|x| x.as_str()) {
        if !d.is_empty() {
            return d.to_string();
        }
    }
    match body.get("error").and_then(|x| x.as_str()) {
        Some(e) if !e.is_empty() => {
            if let Some(d) = body.get("error_description").and_then(|x| x.as_str()) {
                format!("{e}: {d}")
            } else {
                format!("Microsoft: {e}")
            }
        }
        _ => body
            .get("message")
            .and_then(|x| x.as_str())
            .unwrap_or("неизвестная ошибка Microsoft")
            .to_string(),
    }
}
#[cfg(test)]
mod attempt_tests {
    use super::*;

    #[tokio::test]
    async fn stale_cancel_does_not_invalidate_new_lease() {
        let mut state = MsLoginState::default();
        let older = Uuid::new_v4();
        let newer = Uuid::new_v4();
        let mut displaced = state.register(older).unwrap();
        let surviving = state.register(newer).unwrap();
        tokio::time::timeout(Duration::from_secs(1), cancelled(&mut displaced)).await.unwrap();
        state.cancel(older);
        assert!(!*surviving.borrow());
        assert!(state.current(newer).is_ok());
        assert!(state.current(older).is_err());
    }

    #[tokio::test]
    async fn close_invalidates_network_wait_and_rejects_late_begin() {
        let mut state = MsLoginState::default();
        let current = Uuid::new_v4();
        let mut receiver = state.register(current).unwrap();
        state.cancel(current);
        tokio::time::timeout(Duration::from_secs(1), cancelled(&mut receiver)).await.unwrap();
        assert!(state.register(current).is_err());
        let next = Uuid::new_v4();
        state.cancel(next);
        assert!(state.register(next).is_err());
    }
}
