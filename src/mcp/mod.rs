//! Local MCP server. Only the UI thread resolves tab IDs. File work stays on
//! the selected session's existing SFTP queue and never changes its browser.
mod protocol;
mod render;
#[cfg(test)]
mod tests;

use crate::{App, files, remote::Request};
use aes_gcm::aead::{OsRng, rand_core::RngCore};
use anyhow::{Context as _, Result, bail, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use eframe::egui;
use russh_sftp::client::SftpSession;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use tokio::sync::{mpsc, oneshot};
use zeroize::ZeroizeOnDrop;

#[derive(Clone, Serialize, Deserialize, ZeroizeOnDrop, PartialEq)]
pub struct Config {
    pub enabled: bool,
    pub transfers: bool,
    pub port: u16,
    pub token: String,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            enabled: false,
            transfers: false,
            port: 17832,
            token: String::new(),
        }
    }
}
impl Config {
    pub fn rotate(&mut self) {
        let mut bytes = [0; 32];
        OsRng.fill_bytes(&mut bytes);
        self.token = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes);
    }
    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}/mcp", self.port)
    }
    pub fn client_json(&self) -> String {
        serde_json::to_string_pretty(&json!({"mcpServers":{"agentshell":{
            "type":"http","url":self.url(),"headers":{"Authorization":format!("Bearer {}",self.token)}
        }}})).unwrap()
    }
}

type Reply = Result<Value>;
pub struct Call {
    name: String,
    args: Value,
    reply: oneshot::Sender<Reply>,
}

#[derive(Default)]
pub struct Bridge {
    config: Option<Config>,
    task: Option<tokio::task::JoinHandle<()>>,
    rx: Option<mpsc::Receiver<Call>>,
    retry: Option<Instant>,
    pub error: String,
}
impl Drop for Bridge {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}
impl Bridge {
    pub fn running(&self) -> bool {
        self.task.as_ref().is_some_and(|t| !t.is_finished())
    }
    fn sync(&mut self, cfg: &Config, ctx: &egui::Context) {
        if !cfg.enabled {
            if self.config.is_some() {
                *self = Self::default();
            }
            return;
        }
        if self.config.as_ref() != Some(cfg) {
            *self = Self::default();
            self.config = Some(cfg.clone());
        }
        if self.running() || self.retry.is_some_and(|t| Instant::now() < t) {
            return;
        }
        let (tx, rx) = mpsc::channel(16);
        match protocol::listen(cfg.clone(), tx, ctx.clone()) {
            Ok(task) => {
                self.task = Some(task);
                self.rx = Some(rx);
                self.retry = None;
                self.error.clear();
            }
            Err(e) => {
                self.error = format!("无法启动 MCP · {e}");
                self.retry = Some(Instant::now() + Duration::from_secs(2));
                ctx.request_repaint_after(Duration::from_secs(2));
            }
        }
    }
}

impl App {
    pub(super) fn mcp_tick(&mut self, ctx: &egui::Context) {
        let Some(vault) = &self.vault else { return };
        let cfg = &vault.config;
        let failed = !self.mcp.error.is_empty();
        self.mcp.sync(&cfg.mcp, ctx);
        if !failed && !self.mcp.error.is_empty() {
            self.sess.warn(self.mcp.error.clone());
        }
        let Some(rx) = &mut self.mcp.rx else { return };
        // Limit work per frame even if a client floods the bounded queue.
        for _ in 0..4 {
            let Ok(mut call) = rx.try_recv() else { break };
            if call.reply.is_closed() {
                continue;
            }
            let result = match call.name.as_str() {
                "list_hosts" => {
                    let hosts:Vec<_>=cfg.hosts.iter().enumerate().map(|(i,h)|
                        json!({"host_id":i,"name":h.name,"address":h.addr,"port":h.port,"user":h.user})).collect();
                    Ok(json!({"hosts":hosts}))
                }
                "list_tabs" => {
                    let mut tabs:Vec<_>=std::iter::once(&self.sess).chain(&self.background)
                        .filter_map(|s|{
                            if !s.has_tab(){return None;}
                            Some(json!({"tab_id":s.tab,"host_id":s.host,"title":s.title(&cfg.hosts),
                                "kind":if s.local.is_some(){"local"}else{"ssh"},"shell":s.local,
                                "active":s.tab==self.sess.tab,"connected":s.ready,"state":s.status().0,
                                "cwd":s.term.directory(),"file_directory":s.files.as_ref().map(|l|&l.path)}))
                        }).collect();
                    tabs.sort_by_key(|s| s["tab_id"].as_u64());
                    Ok(json!({"tabs":tabs}))
                }
                name => {
                    let id = call.args["tab_id"].as_u64();
                    let Some(s) = std::iter::once(&mut self.sess)
                        .chain(&mut self.background)
                        .find(|s| s.has_tab() && Some(s.tab) == id)
                    else {
                        let _ = call
                            .reply
                            .send(Err(anyhow::anyhow!("标签不存在，请重新调用 list_tabs")));
                        continue;
                    };
                    match name {
                        "get_terminal" => {
                            let lines = call.args["lines"].as_u64().map(|v| v as usize);
                            Ok(json!({"tab_id":s.tab,"text":s.term.screen_text(lines)}))
                        }
                        "screenshot_terminal" => {
                            let snapshot = s.term.snapshot();
                            tokio::task::spawn_blocking(move || {
                                if call.reply.is_closed() {
                                    return;
                                }
                                let result=render::png(snapshot).map(|bytes| json!({"content":[
                                    {"type":"image","data":STANDARD.encode(bytes),"mimeType":"image/png"}
                                ]}));
                                let _ = call.reply.send(result);
                            });
                            continue;
                        }
                        "list_files" | "download_file" | "upload_file" if s.local.is_some() => {
                            Err(anyhow::anyhow!("文件工具需要 SSH 标签"))
                        }
                        "list_files" | "download_file" | "upload_file"
                            if s.ready && (name == "list_files" || cfg.mcp.transfers) =>
                        {
                            if name == "list_files" && call.args.get("path").is_none() {
                                call.args["path"] = json!(s.term.directory().unwrap_or("."));
                            }
                            s.request(Request::Mcp(call));
                            continue;
                        }
                        _ => Err(anyhow::anyhow!("标签未连接或文件传输未授权")),
                    }
                }
            };
            let _ = call.reply.send(result);
        }
        if !rx.is_empty() {
            ctx.request_repaint();
        }
    }
}

impl Call {
    pub async fn files(mut self, sftp: Option<&SftpSession>, events: &crate::remote::Tx) {
        tokio::select! {
            biased;
            _=self.reply.closed()=>{},
            result=file_call(&self.name,&self.args,sftp,events)=>{
                if matches!(self.name.as_str(), "upload_file" | "download_file") {
                    let action = if self.name == "upload_file" {"上传"} else {"下载"};
                    let status = match &result {
                        Ok(_) => Ok(format!("MCP · {action}完成")),
                        Err(e) => Err(format!("MCP · {action}失败 · {e:#}")),
                    };
                    let _ = events.send(crate::remote::Event::McpTransfer(status)).await;
                }
                let _=self.reply.send(result);
            }
        }
    }
}

fn local_path(path: &str) -> Result<PathBuf> {
    let p = Path::new(path);
    ensure!(
        p.is_absolute() && p.file_name().is_some(),
        "请提供完整本地路径"
    );
    #[cfg(windows)]
    ensure!(
        matches!(p.components().next(),Some(std::path::Component::Prefix(prefix)) if matches!(prefix.kind(),std::path::Prefix::Disk(_)))
            && !path[2..].contains(':'),
        "仅支持本地磁盘普通路径"
    );
    Ok(p.to_owned())
}
async fn file_call(
    name: &str,
    args: &Value,
    sftp: Option<&SftpSession>,
    events: &crate::remote::Tx,
) -> Reply {
    let s = sftp.context("此主机没有可用的 SFTP 服务")?;
    let arg = |key: &str| args[key].as_str().context("缺少路径参数");
    let remote = |key: &str| -> Result<&str> {
        let path = arg(key)?;
        ensure!(path.starts_with('/'), "请提供远程绝对路径");
        Ok(path)
    };
    match name {
        "list_files" => {
            let path = arg("path")?;
            let listing = files::list(s, path).await?;
            let start = args["offset"].as_u64().unwrap_or(0) as usize;
            let limit = args["limit"].as_u64().unwrap_or(100) as usize;
            let entries: Vec<_> = listing
                .entries
                .iter()
                .skip(start)
                .take(limit)
                .map(|e| json!({"name":e.name,"is_dir":e.dir,"is_link":e.link,"size":e.size}))
                .collect();
            let end = start + entries.len();
            let count = listing.entries.len();
            Ok(
                json!({"path":listing.path,"entries":entries,"total":count,"next_offset":(end<count).then_some(end)}),
            )
        }
        "upload_file" => {
            let dir = remote("remote_dir")?;
            let local = local_path(arg("local_path")?)?;
            let meta = tokio::fs::symlink_metadata(&local).await?;
            ensure!(meta.is_dir() || meta.is_file(), "仅支持普通文件或文件夹");
            let dest = files::join(
                dir,
                local
                    .file_name()
                    .unwrap()
                    .to_str()
                    .context("路径不是 UTF-8")?,
            );
            let progress = files::Progress::uploading(events, std::slice::from_ref(&local)).await;
            files::upload(s, dir, local, &progress).await?;
            Ok(json!({"uploaded":dest}))
        }
        "download_file" => {
            let remote = remote("remote_path")?;
            let local = local_path(arg("local_path")?)?;
            ensure!(!tokio::fs::try_exists(&local).await?, "本地文件已存在");
            files::download(s, remote, local, false, events).await?;
            Ok(json!({"downloaded":arg("local_path")?}))
        }
        _ => bail!("未知文件操作"),
    }
}
