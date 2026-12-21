use crate::error::{err, AppError, Res};
use crate::models::{Account, AccountKind};
use serde_json::json;

const AUTH: &str = "https://littleskin.cn/api/yggdrasil/authserver";
pub const INJECTOR_URL: &str = "https://littleskin.cn/api/yggdrasil";

#[derive(serde::Serialize, serde::Deserialize, Clone)]
pub struct Profile {
    id: String,
    name: String,
}

#[derive(serde::Deserialize)]
struct AuthResponse {
    #[serde(rename = "accessToken")]
    access_token: String,
    #[serde(rename = "clientToken")]
    client_token: Option<String>,
    #[serde(rename = "selectedProfile")]
    selected_profile: Option<Profile>,
    #[serde(default, rename = "availableProfiles")]
    available_profiles: Vec<Profile>,
}

fn failure(status: reqwest::StatusCode, body: &serde_json::Value) -> AppError {
    let msg = body
        .get("errorMessage")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .trim();
    if status == reqwest::StatusCode::UNAUTHORIZED {
        return AppError::Msg("Неверный логин или пароль".into());
    }
    if msg.is_empty() {
        AppError::Msg(format!("LittleSkin: ошибка {status}"))
    } else {
        AppError::Msg(msg.to_string())
    }
}

#[derive(serde::Serialize)]
#[serde(untagged)]
pub enum LoginResult {
    Account(Account),
    Choose { profiles: Vec<Profile> },
}

pub async fn login(
    http: &reqwest::Client,
    login: &str,
    password: &str,
    selected: Option<&str>,
) -> Res<LoginResult> {
    let client_token = uuid::Uuid::new_v4().simple().to_string();
    let r = http
        .post(format!("{AUTH}/authenticate"))
        .json(&json!({
            "agent": { "name": "Minecraft", "version": 1 },
            "username": login,
            "password": password,
            "clientToken": client_token,
            "requestUser": true
        }))
        .send()
        .await?;

    let status = r.status();
    let text = r.text().await?;
    let body: serde_json::Value = serde_json::from_str(&text).unwrap_or(serde_json::Value::Null);
    if !status.is_success() {
        return Err(failure(status, &body));
    }

    let mut resp: AuthResponse = serde_json::from_value(body)?;
    let profile = if let Some(profile) = resp.selected_profile.take() {
        if selected.is_some_and(|s| s != profile.id) {
            return err("LittleSkin вернул другого персонажа");
        }
        profile
    } else {
        if selected.is_none() && resp.available_profiles.len() > 1 {
            // Return names and public UUIDs only. No token is exposed to the UI.
            return Ok(LoginResult::Choose {
                profiles: resp.available_profiles,
            });
        }
        let profile = match selected {
            Some(id) => resp.available_profiles.iter().find(|p| p.id == id),
            None => resp.available_profiles.first(),
        }
        .ok_or_else(|| AppError::Msg("В LittleSkin не найден выбранный персонаж".into()))?;
        let expected = profile.id.clone();
        let reply = http.post(format!("{AUTH}/refresh")).json(&json!({
            "accessToken": &resp.access_token, "clientToken": resp.client_token.as_ref().unwrap_or(&client_token),
            "selectedProfile": profile, "requestUser": true
        })).send().await?.error_for_status()?;
        resp = reply.json().await?;
        resp.selected_profile
            .take()
            .filter(|p| p.id == expected)
            .ok_or_else(|| AppError::Msg("LittleSkin не подтвердил выбранного персонажа".into()))?
    };

    let secret = json!({
        "accessToken": resp.access_token,
        "clientToken": resp.client_token.unwrap_or(client_token)
    });

    let acc = Account {
        id: profile.id,
        kind: AccountKind::Littleskin,
        name: profile.name,
        note: "littleskin.cn".to_string(),
        plugin_provider: None,
        game_uuid: None,
        plugin_owner: None,
    };
    Ok(LoginResult::Account(
        super::save_login(acc, Some(&secret)).await?,
    ))
}

pub async fn token(http: &reqwest::Client, acc: &Account) -> Res<String> {
    let _identity = super::lock_live(acc).await?;
    let secret = super::secret_get_checked(&acc.id)?
        .ok_or_else(|| AppError::AuthExpired("Нет данных входа LittleSkin — войдите заново".into()))?;

    let access = secret
        .get("accessToken")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    if access.is_empty() {
        return Err(AppError::AuthExpired("Нет данных входа LittleSkin — войдите заново".into()));
    }

    let validate = http
        .post(format!("{AUTH}/validate"))
        .json(&json!({ "accessToken": access }))
        .send()
        .await?;
    if validate.status() == reqwest::StatusCode::NO_CONTENT {
        return Ok(access);
    }
    if !matches!(validate.status(), reqwest::StatusCode::UNAUTHORIZED | reqwest::StatusCode::FORBIDDEN) {
        validate.error_for_status()?;
        return err("Неожиданный ответ при проверке сессии");
    }

    let client = secret
        .get("clientToken")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    let r = http
        .post(format!("{AUTH}/refresh"))
        .json(&json!({
            "accessToken": access,
            "clientToken": client,
            "requestUser": true
        }))
        .send()
        .await?;

    if matches!(r.status(), reqwest::StatusCode::UNAUTHORIZED | reqwest::StatusCode::FORBIDDEN) {
        return Err(AppError::AuthExpired("Сессия LittleSkin истекла — войдите заново".into()));
    }
    let r = r.error_for_status()?;
    let resp: AuthResponse = r.json().await?;
    let token = resp.access_token;
    super::secret_set(
        &acc.id,
        &json!({
            "accessToken": token,
            "clientToken": resp.client_token.unwrap_or(client)
        }),
    )?;
    Ok(token)
}
