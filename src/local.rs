//! Interactive local sessions share the terminal and event queue with SSH.
//! Blocking PTY reads and writes run independently so resizing/closing cannot
//! stall the UI or starve the pipe that drains console output.
use crate::{
    commands::Commands,
    remote::{self, Event, Request},
};
use anyhow::{Context, Result};
use portable_pty::{CommandBuilder, PtySize, native_pty_system};
use std::{
    env,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::mpsc as blocking,
    thread,
    time::Duration,
};
use tokio::{sync::mpsc, task::JoinSet};

struct Shell {
    program: PathBuf,
    name: String,
}
impl Shell {
    fn candidates() -> Vec<Self> {
        #[cfg(windows)]
        {
            let root = env::var_os("SystemRoot")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
            let mut candidates = Vec::new();
            for key in ["ProgramW6432", "ProgramFiles"] {
                if let Some(p) = env::var_os(key) {
                    candidates.push((
                        PathBuf::from(p).join(r"PowerShell\7\pwsh.exe"),
                        "PowerShell 7",
                    ));
                }
            }
            if let Some(path) = env::var_os("PATH") {
                candidates.extend(
                    env::split_paths(&path)
                        .filter(|dir| dir.is_absolute())
                        .map(|dir| (dir.join("pwsh.exe"), "PowerShell 7")),
                );
            }
            candidates.push((
                root.join(r"System32\WindowsPowerShell\v1.0\powershell.exe"),
                "Windows PowerShell",
            ));
            candidates.push((root.join(r"System32\cmd.exe"), "CMD"));
            let mut seen = std::collections::HashSet::new();
            candidates
                .into_iter()
                .filter(|(p, _)| p.is_absolute() && seen.insert(p.clone()) && p.is_file())
                .map(|(program, name)| Self {
                    program,
                    name: name.to_owned(),
                })
                .collect()
        }
        #[cfg(not(windows))]
        {
            use std::os::unix::fs::PermissionsExt;
            let default = if cfg!(target_os = "macos") {
                "/bin/zsh"
            } else {
                "/bin/bash"
            };
            let mut seen = std::collections::HashSet::new();
            env::var_os("SHELL")
                .map(PathBuf::from)
                .into_iter()
                .chain([PathBuf::from(default), PathBuf::from("/bin/sh")])
                .filter(|p| {
                    p.is_absolute()
                        && seen.insert(p.clone())
                        && p.metadata()
                            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
                })
                .map(|program| {
                    let name = program
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned();
                    Self { program, name }
                })
                .collect()
        }
    }
    fn command(&self) -> CommandBuilder {
        let mut cmd = CommandBuilder::new(&self.program);
        if cfg!(windows) && self.name != "CMD" {
            cmd.arg("-NoLogo");
        }
        if cfg!(target_os = "macos") && matches!(self.name.as_str(), "bash" | "zsh") {
            cmd.arg("-l");
        }
        if let Some(home) = dirs::home_dir().filter(|p| p.is_dir()) {
            cmd.cwd(home);
        }
        cmd.env("TERM", "xterm-256color");
        cmd.env("TERM_PROGRAM", "AgentShell");
        cmd
    }
}

type Tx = mpsc::Sender<Event>;
enum Input {
    Data(Vec<u8>),
    Resize(u16, u16),
}
fn size(cols: u16, rows: u16) -> PtySize {
    PtySize {
        cols,
        rows,
        pixel_width: 0,
        pixel_height: 0,
    }
}
fn serve(
    started: tokio::sync::oneshot::Sender<String>,
    rx: blocking::Receiver<Input>,
    tx: &Tx,
) -> Result<()> {
    let pair = native_pty_system()
        .openpty(size(90, 30))
        .context("无法创建本地伪终端")?;
    let mut reader = pair.master.try_clone_reader()?;
    let mut writer = pair.master.take_writer()?;
    let output = tx.clone();
    thread::Builder::new()
        .name("local-output".into())
        .spawn(move || {
            let mut bytes = [0u8; 16384];
            loop {
                match reader.read(&mut bytes) {
                    Ok(0) => break,
                    Ok(n) => {
                        if output
                            .blocking_send(Event::Output(bytes[..n].to_vec()))
                            .is_err()
                        {
                            break;
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
        })?;
    // Windows Store aliases can exist even when the registered app is gone.
    // Only fall back on spawn failure, never when the user exits a working shell.
    let mut last_error = anyhow::anyhow!("找不到可用的本地 Shell");
    let (mut child, name) = Shell::candidates()
        .into_iter()
        .find_map(|shell| match pair.slave.spawn_command(shell.command()) {
            Ok(child) => Some((child, shell.name)),
            Err(e) => {
                last_error = e.context(format!("无法启动 {}", shell.name));
                None
            }
        })
        .ok_or(last_error)?;
    drop(pair.slave);
    let _ = started.send(name);
    let mut run = || -> Result<()> {
        loop {
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(Input::Data(bytes)) => {
                    writer.write_all(&bytes)?;
                    writer.flush()?;
                }
                Ok(Input::Resize(w, h)) => pair.master.resize(size(w, h))?,
                Err(blocking::RecvTimeoutError::Disconnected) => break,
                Err(blocking::RecvTimeoutError::Timeout) => {}
            }
            if child.try_wait()?.is_some() {
                break;
            }
        }
        Ok(())
    };
    let result = run();
    if child.try_wait()?.is_none() {
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}

fn commands() -> Commands {
    let mut names = String::new();
    if cfg!(windows) {
        names.push_str("Get-ChildItem\nSet-Location\nGet-Location\nGet-Date\nGet-Process\nGet-Command\nGet-Content\nGet-Help\nGet-Service\nGet-Item\nGet-Member\nWhere-Object\nSelect-Object\nNew-Item\nCopy-Item\nMove-Item\nRemove-Item\nWrite-Output\nWrite-Host\nTest-Path\nClear-Host\ncls\nmkdir\ndir\ntype\nwhere\ncopy\ndel\nren\n");
    }
    for dir in
        env::split_paths(&env::var_os("PATH").unwrap_or_default()).filter(|d| d.is_absolute())
    {
        let Ok(items) = std::fs::read_dir(dir) else {
            continue;
        };
        for e in items.flatten() {
            let path = e.path();
            let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if cfg!(windows) {
                let Some((stem, ext)) = name.rsplit_once('.') else {
                    continue;
                };
                if !matches!(
                    ext.to_ascii_lowercase().as_str(),
                    "exe" | "com" | "cmd" | "bat" | "ps1"
                ) {
                    continue;
                }
                names.push_str(stem);
                names.push('\n');
            } else {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    if !path
                        .metadata()
                        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
                    {
                        continue;
                    }
                }
            }
            names.push_str(name);
            names.push('\n');
            if names.len() > 512 * 1024 {
                break;
            }
        }
    }
    Commands::local(&names)
}

pub async fn run(mut rx: mpsc::UnboundedReceiver<Request>, tx: Tx) -> Result<()> {
    let (input, reader) = blocking::channel();
    let output = tx.clone();
    let (started, shell) = tokio::sync::oneshot::channel();
    let (end, done) = tokio::sync::oneshot::channel();
    thread::Builder::new()
        .name("local-shell".into())
        .spawn(move || {
            let _ = end.send(serve(started, reader, &output));
        })?;
    let Ok(name) = shell.await else {
        return done.await?;
    };
    if tx.send(Event::LocalShell(name.clone())).await.is_err()
        || tx.send(Event::Ready).await.is_err()
    {
        return Ok(());
    }
    let mut tasks = JoinSet::new();
    let events = tx.clone();
    tasks.spawn(async move {
        if let Ok(names) = tokio::task::spawn_blocking(commands).await {
            let _ = events.send(Event::Commands(names)).await;
        }
    });
    let mut agent: Option<tokio::task::AbortHandle> = None;
    tokio::pin!(done);
    loop {
        tokio::select! {
            result=&mut done=>return result?,
            _=tasks.join_next(),if !tasks.is_empty()=>{},
            req=rx.recv()=>match req {
                Some(Request::Data(b))=>{let _=input.send(Input::Data(b));}
                Some(Request::Resize(w,h))=>{let _=input.send(Input::Resize(w,h));}
                Some(Request::Stop)=>{if let Some(a)=agent.take(){a.abort();}}
                Some(Request::Ask{model,question,history,paths})=>{
                    let events=tx.clone();
                    let question=format!("本地终端环境：{} / {}\n{}",env::consts::OS,name,question);
                    agent=Some(tasks.spawn(async move {
                        let result=async{
                            let text=tokio::task::spawn_blocking(move||crate::files::local_attachments(paths)).await??;
                            remote::chat(&events,model,question,history,text).await
                        }.await.unwrap_or_else(|e|format!("AI · {e:#}"));
                        let _=events.send(Event::Answer(result)).await;
                    }));
                }
                Some(req)=>{
                    let events=tx.clone();
                    tasks.spawn(async move{
                        if let Ok(Some(event))=tokio::task::spawn_blocking(move||local_request(req)).await{
                            let _=events.send(event).await;
                        }
                    });
                }
                None=>return Ok(()),
            }
        }
    }
}
fn local_request(req: Request) -> Option<Event> {
    match req {
        Request::Files(job) => Some(match crate::files::local_job(job) {
            Ok(change) => Event::Files(change),
            Err(e) => Event::Error(format!("{e:#}")),
        }),
        Request::Suggest(path, terminal) => {
            let entries = crate::files::local_list(&path)
                .map(|v| v.entries)
                .unwrap_or_default();
            Some(Event::Candidates(path, terminal, entries))
        }
        Request::Project(id, path) => {
            let head =
                std::fs::read_to_string(Path::new(&path).join(".git/HEAD")).unwrap_or_default();
            let branch = head
                .trim()
                .strip_prefix("ref: refs/heads/")
                .unwrap_or_default()
                .to_owned();
            Some(Event::Project(
                id,
                crate::prompt::Project {
                    branch,
                    ..Default::default()
                },
            ))
        }
        _ => None,
    }
}
