use aes_gcm::{
    Aes256Gcm, KeyInit, Nonce,
    aead::{Aead, OsRng, rand_core::RngCore},
};
use anyhow::{Context, Result, ensure};
use argon2::{Algorithm, Argon2, Params, Version};
use serde::{Deserialize, Serialize};
use std::{
    io::Write,
    path::{Path, PathBuf},
};
use zeroize::{ZeroizeOnDrop, Zeroizing};

#[derive(Default, Clone, Serialize, Deserialize, ZeroizeOnDrop)]
pub struct Host {
    pub name: String,
    pub addr: String,
    pub port: u16,
    pub user: String,
    pub password: String,
    pub keyfile: String,
    #[serde(default)]
    pub certificate: String,
    pub pin: String,
}
#[derive(Default, Clone, Serialize, Deserialize, ZeroizeOnDrop)]
pub struct Model {
    #[serde(default)]
    #[zeroize(skip)]
    pub access: crate::ai::Access,
    // Old profiles stored a character limit. It cannot be interpreted as tokens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u32>,
    pub url: String,
    pub key: String,
    pub name: String,
}
#[derive(Default, Clone, Serialize, Deserialize)]
pub struct Config {
    pub hosts: Vec<Host>,
    pub model: Model,
    pub idle_minutes: u32,
    #[serde(default)]
    pub font_size: u8,
    #[serde(default)]
    pub prompt: crate::prompt::Options,
    #[serde(default)]
    pub mcp: crate::mcp::Config,
}
impl Config {
    pub fn terminal_size(&self) -> u8 {
        if self.font_size == 0 {
            14
        } else {
            self.font_size.clamp(10, 28)
        }
    }
}
#[derive(Serialize, Deserialize)]
enum Store {
    Plain(Config),
    V1 {
        salt: [u8; 16],
        nonce: [u8; 12],
        data: Vec<u8>,
    },
}

pub struct Key {
    salt: [u8; 16],
    bytes: Zeroizing<[u8; 32]>,
}
impl Key {
    fn derive(password: &str, salt: [u8; 16]) -> Result<Self> {
        let mut bytes = Zeroizing::new([0u8; 32]);
        let params = Params::new(65536, 3, 1, None).map_err(|e| anyhow::anyhow!("{e}"))?;
        Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
            .hash_password_into(password.as_bytes(), &salt, &mut *bytes)
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        Ok(Self { salt, bytes })
    }
    fn cipher(&self) -> Aes256Gcm {
        Aes256Gcm::new((&*self.bytes).into())
    }
}
pub struct Vault {
    pub config: Config,
    key: Option<Key>,
    path: PathBuf,
}
impl Vault {
    pub fn load(path: &Path, password: Option<&str>) -> Result<Option<Self>> {
        let store = match std::fs::read(path) {
            Ok(b) => serde_json::from_slice(&Zeroizing::new(b)).context("配置损坏，已停止读取")?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && password.is_none() => {
                Store::Plain(Config::default())
            }
            Err(e) => return Err(e.into()),
        };
        let (config, key) = match store {
            Store::Plain(cfg) => {
                ensure!(password.is_none(), "加密配置已被替换");
                (cfg, None)
            }
            Store::V1 { salt, nonce, data } => {
                let Some(p) = password else { return Ok(None) };
                let key = Key::derive(p, salt)?;
                let plain = Zeroizing::new(
                    key.cipher()
                        .decrypt(Nonce::from_slice(&nonce), data.as_slice())
                        .map_err(|_| anyhow::anyhow!("主密码错误，或配置已被修改"))?,
                );
                (serde_json::from_slice(&plain)?, Some(key))
            }
        };
        Ok(Some(Self {
            config,
            key,
            path: path.to_owned(),
        }))
    }
    pub fn protected(&self) -> bool {
        self.key.is_some()
    }
    pub fn save(&mut self, mut cfg: Config, new_password: Option<&str>) -> Result<()> {
        let replacement = if let Some(p) = new_password {
            let mut salt = [0; 16];
            OsRng
                .try_fill_bytes(&mut salt)
                .map_err(|e| anyhow::anyhow!("{e}"))?;
            Some(Key::derive(p, salt)?)
        } else {
            None
        };
        let store = if let Some(k) = replacement.as_ref().or(self.key.as_ref()) {
            let mut nonce = [0; 12];
            OsRng
                .try_fill_bytes(&mut nonce)
                .map_err(|e| anyhow::anyhow!("{e}"))?;
            let plain = Zeroizing::new(serde_json::to_vec(&cfg)?);
            let data = k
                .cipher()
                .encrypt(Nonce::from_slice(&nonce), plain.as_slice())
                .map_err(|_| anyhow::anyhow!("加密失败"))?;
            Store::V1 {
                salt: k.salt,
                nonce,
                data,
            }
        } else {
            cfg.idle_minutes = 0;
            Store::Plain(cfg.clone())
        };
        let dir = self.path.parent().context("没有配置目录")?;
        std::fs::create_dir_all(dir)?;
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        file.write_all(&Zeroizing::new(serde_json::to_vec(&store)?))?;
        file.as_file().sync_all()?;
        file.persist(&self.path)?;
        if replacement.is_some() {
            self.key = replacement;
        }
        self.config = cfg;
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn protect_existing_and_reopen() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let p = dir.path().join("config");
        let mut v = Vault::load(&p, None)?.unwrap();
        let mut c = Config::default();
        let mut host = Host::default();
        host.addr = "secret.host".into();
        c.hosts.push(host);
        c.model.key = "secret.key".into();
        v.save(c.clone(), None)?;
        assert!(!Vault::load(&p, None)?.unwrap().protected());
        v.save(c.clone(), Some("passphrase"))?;
        let raw = std::fs::read_to_string(&p)?;
        assert!(!raw.contains("secret"));
        assert!(Vault::load(&p, None)?.is_none());
        assert!(Vault::load(&p, Some("wrong")).is_err());
        v.save(c, None)?;
        assert_ne!(raw, std::fs::read_to_string(&p)?);
        assert_eq!(
            Vault::load(&p, Some("passphrase"))?
                .unwrap()
                .config
                .model
                .key,
            "secret.key"
        );
        Ok(())
    }
}

#[test]
fn read_old_profile_without_certificate_or_font() {
    let data = r#"{"hosts":[{"name":"dev","addr":"localhost","port":22,"user":"test","password":"","keyfile":"","pin":""}],"model":{"url":"","key":"","name":""},"idle_minutes":0}"#;
    let mut cfg: Config = serde_json::from_str(data).unwrap();
    assert!(cfg.hosts[0].certificate.is_empty());
    assert_eq!(cfg.font_size, 0);
    cfg.hosts[0].certificate = "demo-cert.pub".into();
    cfg.font_size = 19;
    let restored: Config = serde_json::from_slice(&serde_json::to_vec(&cfg).unwrap()).unwrap();
    assert_eq!(restored.font_size, 19);
    assert_eq!(restored.hosts[0].certificate, "demo-cert.pub");
}
