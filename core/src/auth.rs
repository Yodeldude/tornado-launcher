//! Accounts: offline names and Microsoft login (device code flow).

use std::{fs, time::Duration};

use anyhow::{anyhow, bail, Context, Result};
use md5::{Digest, Md5};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::{net, now, write_private, Paths, Progress};

const DEVICE_URL: &str = "https://login.microsoftonline.com/consumers/oauth2/v2.0/devicecode";
const TOKEN_URL: &str = "https://login.microsoftonline.com/consumers/oauth2/v2.0/token";
const SCOPE: &str = "XboxLive.signin offline_access";

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum AccountKind {
    Offline,
    Microsoft,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Account {
    pub kind: AccountKind,
    pub name: String,
    pub uuid: String,
    #[serde(default)]
    pub access_token: String,
    #[serde(default)]
    pub refresh_token: String,
    /// Unix seconds when `access_token` stops working.
    #[serde(default)]
    pub expires: u64,
}

impl Account {
    pub fn is_microsoft(&self) -> bool {
        self.kind == AccountKind::Microsoft
    }

    /// Unique key used to pick an account in settings.
    pub fn key(&self) -> String {
        format!("{}:{}", if self.is_microsoft() { "ms" } else { "offline" }, self.uuid)
    }
}

pub fn valid_username(name: &str) -> bool {
    (3..=16).contains(&name.len()) && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// An offline account. The UUID matches what an offline-mode server gives
/// the same name, so player data lines up.
pub fn offline(name: &str) -> Result<Account> {
    if !valid_username(name) {
        bail!("username must be 3-16 letters, digits or underscores");
    }
    let mut h = Md5::new();
    h.update(format!("OfflinePlayer:{name}").as_bytes());
    let mut b: [u8; 16] = h.finalize().into();
    b[6] = (b[6] & 0x0f) | 0x30;
    b[8] = (b[8] & 0x3f) | 0x80;
    Ok(Account {
        kind: AccountKind::Offline,
        name: name.to_string(),
        uuid: hex::encode(b),
        access_token: "0".into(),
        refresh_token: String::new(),
        expires: 0,
    })
}

pub fn load_accounts(paths: &Paths) -> Vec<Account> {
    fs::read(paths.root.join("accounts.json"))
        .ok()
        .and_then(|raw| serde_json::from_slice(&raw).ok())
        .unwrap_or_default()
}

pub fn save_accounts(paths: &Paths, accounts: &[Account]) -> Result<()> {
    write_private(&paths.root.join("accounts.json"), &serde_json::to_vec_pretty(accounts)?)
}

#[derive(Clone, Debug, Deserialize)]
pub struct DeviceCode {
    pub user_code: String,
    pub device_code: String,
    pub verification_uri: String,
    #[serde(default = "five")]
    pub interval: u64,
    #[serde(default)]
    pub expires_in: u64,
}

fn five() -> u64 {
    5
}

/// Step 1 of Microsoft login: get a code for the user to type at
/// `verification_uri`.
pub fn start_device_login(client_id: &str) -> Result<DeviceCode> {
    if client_id.trim().is_empty() {
        bail!("Microsoft login needs an Azure application id; add it in Settings");
    }
    let resp = net::client()
        .post(DEVICE_URL)
        .form(&[("client_id", client_id.trim()), ("scope", SCOPE)])
        .timeout(Duration::from_secs(30))
        .send()?;
    Ok(net::ok(resp)?.json()?)
}

/// Step 2: wait until the user has approved the login, then sign in to
/// Xbox Live and Minecraft.
pub fn finish_device_login(client_id: &str, code: &DeviceCode, p: &Progress) -> Result<Account> {
    let deadline = now() + code.expires_in.max(60);
    let mut interval = code.interval.max(1);
    loop {
        p.check()?;
        if now() > deadline {
            bail!("the login code expired; try again");
        }
        std::thread::sleep(Duration::from_secs(interval));
        let resp = net::client()
            .post(TOKEN_URL)
            .form(&[
                ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                ("client_id", client_id.trim()),
                ("device_code", code.device_code.as_str()),
            ])
            .timeout(Duration::from_secs(30))
            .send()?;
        let body: Value = resp.json()?;
        if let Some(token) = body.get("access_token").and_then(|t| t.as_str()) {
            let refresh = body.get("refresh_token").and_then(|t| t.as_str()).unwrap_or("").to_string();
            p.stage("Signing in to Minecraft");
            return minecraft_login(token, refresh);
        }
        match body.get("error").and_then(|e| e.as_str()) {
            Some("authorization_pending") => {}
            Some("slow_down") => interval += 5,
            Some("authorization_declined") => bail!("the login was declined"),
            Some("expired_token") => bail!("the login code expired; try again"),
            other => bail!(
                "Microsoft login failed: {}",
                body.get("error_description").and_then(|d| d.as_str()).or(other).unwrap_or("unknown error")
            ),
        }
    }
}

/// Gets a fresh Minecraft token for a Microsoft account when the stored one
/// is about to expire. Offline accounts are returned unchanged.
pub fn refresh(client_id: &str, account: &Account) -> Result<Account> {
    if !account.is_microsoft() || account.expires > now() + 300 {
        return Ok(account.clone());
    }
    if account.refresh_token.is_empty() {
        bail!("login for {} expired; sign in again", account.name);
    }
    let resp = net::client()
        .post(TOKEN_URL)
        .form(&[
            ("grant_type", "refresh_token"),
            ("client_id", client_id.trim()),
            ("refresh_token", account.refresh_token.as_str()),
            ("scope", SCOPE),
        ])
        .timeout(Duration::from_secs(30))
        .send()?;
    let body: Value = net::ok(resp).context("login expired; sign in again")?.json()?;
    let token = body["access_token"].as_str().ok_or_else(|| anyhow!("Microsoft sent no token"))?;
    let refresh = body
        .get("refresh_token")
        .and_then(|t| t.as_str())
        .unwrap_or(&account.refresh_token)
        .to_string();
    minecraft_login(token, refresh)
}

fn post_json(url: &str, body: Value) -> Result<Value> {
    let resp = net::client()
        .post(url)
        .header("Accept", "application/json")
        .json(&body)
        .timeout(Duration::from_secs(30))
        .send()?;
    let status = resp.status();
    let value: Value = resp.json().unwrap_or(Value::Null);
    if !status.is_success() {
        // Xbox reports account problems in XErr.
        let hint = match value.get("XErr").and_then(|x| x.as_u64()) {
            Some(2148916233) => "this Microsoft account has no Xbox profile; create one at xbox.com".to_string(),
            Some(2148916235) => "Xbox Live is not available in this account's country".to_string(),
            Some(2148916238) => "this is a child account; an adult must add it to a family".to_string(),
            _ => format!("{status} from {url}"),
        };
        bail!(hint);
    }
    Ok(value)
}

fn minecraft_login(ms_token: &str, refresh_token: String) -> Result<Account> {
    let xbl = post_json(
        "https://user.auth.xboxlive.com/user/authenticate",
        json!({
            "Properties": {"AuthMethod": "RPS", "SiteName": "user.auth.xboxlive.com", "RpsTicket": format!("d={ms_token}")},
            "RelyingParty": "http://auth.xboxlive.com",
            "TokenType": "JWT"
        }),
    )
    .context("Xbox Live sign-in failed")?;
    let xbl_token = xbl["Token"].as_str().ok_or_else(|| anyhow!("Xbox Live sent no token"))?;
    let xsts = post_json(
        "https://xsts.auth.xboxlive.com/xsts/authorize",
        json!({
            "Properties": {"SandboxId": "RETAIL", "UserTokens": [xbl_token]},
            "RelyingParty": "rp://api.minecraftservices.com/",
            "TokenType": "JWT"
        }),
    )
    .context("Xbox security token request failed")?;
    let xsts_token = xsts["Token"].as_str().ok_or_else(|| anyhow!("Xbox sent no security token"))?;
    let uhs = xsts["DisplayClaims"]["xui"][0]["uhs"].as_str().ok_or_else(|| anyhow!("Xbox sent no user hash"))?;
    let mc = post_json(
        "https://api.minecraftservices.com/authentication/login_with_xbox",
        json!({"identityToken": format!("XBL3.0 x={uhs};{xsts_token}")}),
    )
    .context("Minecraft sign-in failed (the Azure application may not be approved for Minecraft yet)")?;
    let mc_token = mc["access_token"].as_str().ok_or_else(|| anyhow!("Minecraft sent no token"))?;
    let expires_in = mc.get("expires_in").and_then(|e| e.as_u64()).unwrap_or(3600);

    let resp = net::client()
        .get("https://api.minecraftservices.com/minecraft/profile")
        .bearer_auth(mc_token)
        .timeout(Duration::from_secs(30))
        .send()?;
    if resp.status().as_u16() == 404 {
        bail!("this Microsoft account does not own Minecraft: Java Edition");
    }
    let profile: Value = net::ok(resp)?.json()?;
    Ok(Account {
        kind: AccountKind::Microsoft,
        name: profile["name"].as_str().unwrap_or("Player").to_string(),
        uuid: profile["id"].as_str().unwrap_or("").to_string(),
        access_token: mc_token.to_string(),
        refresh_token,
        expires: now() + expires_in,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offline_uuid_matches_server() {
        // Same value Java's UUID.nameUUIDFromBytes("OfflinePlayer:Notch") gives.
        let a = offline("Notch").unwrap();
        assert_eq!(a.uuid, "b50ad385829d3141a2167e7d7539ba7f");
        assert!(offline("a b").is_err());
    }
}
