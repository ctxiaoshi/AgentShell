use crate::{
    ai,
    files::{self, Change, Job},
    vault::{Host, Model},
};
use anyhow::{Result, bail, ensure};
use russh::{ChannelMsg, client, keys::*};
use russh_sftp::client::SftpSession;
use std::{sync::Arc, time::Duration};
use tokio::{
    sync::{mpsc, oneshot},
    task::{JoinHandle, JoinSet},
    time::timeout,
};

enum Work {
    Mcp(crate::mcp::Call),
    File(Job),
    Attachments(Vec<String>, oneshot::Sender<Result<String>>),
    Suggest(String, bool),
}
pub enum Request {
    Mcp(crate::mcp::Call),
    Project(u64, String),
    Suggest(String, bool),
    Usage(String),
    Data(Vec<u8>),
    Resize(u16, u16),
    Files(Job),
    Ask {
        model: Model,
        question: String,
        history: String,
        paths: Vec<String>,
    },
    Stop,
}
pub enum Event {
    LocalShell(String),
    Project(u64, crate::prompt::Project),
    Candidates(String, bool, Vec<files::Entry>),
    Usage(String, Option<Usage>),
    Trust(String, oneshot::Sender<bool>),
    Ready,
    Output(Vec<u8>),
    Commands(crate::commands::Commands),
    Stats(Stats),
    Files(Change),
    Error(String),
    Delta(String),
    Answer(String),
    AgentError(String),
    Proposal(ai::Command, bool, oneshot::Sender<Option<String>>),
    Transfer(tokio::sync::watch::Receiver<files::Progress>),
    McpTransfer(Result<String, String>),
    Closed,
    End(String),
}
impl Event {
    pub fn answer(result: Result<String>) -> Self {
        match result {
            Ok(text) => Self::Answer(text),
            Err(e) => Self::AgentError(format!("{e:#}")),
        }
    }
}
pub struct Connection {
    pub send: mpsc::UnboundedSender<Request>,
    pub events: mpsc::Receiver<Event>,
    task: JoinHandle<()>,
}
impl Drop for Connection {
    fn drop(&mut self) {
        self.task.abort();
    }
}
impl Connection {
    pub fn new(host: Host) -> Self {
        Self::spawn(move |rx, tx| run(host, rx, tx))
    }
    pub fn local() -> Self {
        Self::spawn(crate::local::run)
    }
    fn spawn<F>(
        run: impl FnOnce(mpsc::UnboundedReceiver<Request>, Tx) -> F + Send + 'static,
    ) -> Self
    where
        F: Future<Output = Result<()>> + Send + 'static,
    {
        let (send, rx) = mpsc::unbounded_channel();
        let (tx, events) = mpsc::channel(128);
        let task = tokio::spawn(async move {
            let msg = match run(rx, tx.clone()).await {
                Ok(()) => Event::Closed,
                Err(e) => Event::End(format!("{e:#}")),
            };
            let _ = tx.send(msg).await;
        });
        Self { send, events, task }
    }
}
pub(super) type Tx = mpsc::Sender<Event>;
struct Handler {
    pin: String,
    tx: Tx,
}
impl client::Handler for Handler {
    type Error = anyhow::Error;
    async fn check_server_key(&mut self, key: &PublicKeyOrCertificate) -> Result<bool> {
        let PublicKeyOrCertificate::PublicKey { key, .. } = key else {
            bail!("暂不支持 SSH 主机证书")
        };
        let fp = key.fingerprint(HashAlg::Sha256).to_string();
        if self.pin.is_empty() {
            let (send, rx) = oneshot::channel();
            let _ = self.tx.send(Event::Trust(fp.clone(), send)).await;
            if !rx.await.unwrap_or(false) {
                return Ok(false);
            }
            self.pin = fp.clone();
        }
        ensure!(
            self.pin == fp,
            "主机指纹变化，已拒绝连接。请向管理员核实。\n当前 {fp}"
        );
        Ok(true)
    }
}
type Ssh = client::Handle<Handler>;
async fn run(h: Host, mut rx: mpsc::UnboundedReceiver<Request>, tx: Tx) -> Result<()> {
    let config = client::Config {
        keepalive_interval: Some(Duration::from_secs(30)),
        ..Default::default()
    };
    let handler = Handler {
        pin: h.pin.clone(),
        tx: tx.clone(),
    };
    let mut ssh = timeout(
        Duration::from_secs(120),
        client::connect(Arc::new(config), (h.addr.as_str(), h.port), handler),
    )
    .await??;
    ensure!(
        h.certificate.is_empty() || !h.keyfile.is_empty(),
        "用户证书需要对应的 SSH 私钥"
    );
    let auth = if h.keyfile.is_empty() {
        ssh.authenticate_password(&h.user, &h.password).await?
    } else {
        let key = load_secret_key(
            &h.keyfile,
            (!h.password.is_empty()).then_some(h.password.as_str()),
        )?;
        if !h.certificate.is_empty() {
            let cert = load_openssh_certificate(&h.certificate)?;
            ensure!(
                cert.public_key() == key.public_key().key_data(),
                "OpenSSH 用户证书与私钥不匹配"
            );
            ssh.authenticate_openssh_cert(&h.user, Arc::new(key), cert)
                .await?
        } else {
            let hash = ssh.best_supported_rsa_hash().await?.flatten();
            ssh.authenticate_publickey(&h.user, PrivateKeyWithHashAlg::new(Arc::new(key), hash))
                .await?
        }
    };
    ensure!(auth.success(), "SSH 认证失败，请检查登录凭据和证书");
    drop(h);
    let ssh = Arc::new(ssh);
    let mut ch = ssh.channel_open_session().await?;
    ch.request_pty(true, "xterm-256color", 90, 30, 0, 0, &[])
        .await?;
    ch.request_shell(true).await?;
    let mut tasks = JoinSet::new();
    let (file_tx, mut file_rx) = mpsc::unbounded_channel();
    let (session, events) = (ssh.clone(), tx.clone());
    tasks.spawn(async move {
        let sftp = timeout(Duration::from_secs(15), async {
            let c = session.channel_open_session().await?;
            c.request_subsystem(true, "sftp").await?;
            Ok::<_, anyhow::Error>(SftpSession::new(c.into_stream()).await?)
        })
        .await
        .ok()
        .and_then(Result::ok);
        while let Some(work) = file_rx.recv().await {
            let job = match work {
                Work::Mcp(call) => {
                    call.files(sftp.as_ref(), &events).await;
                    continue;
                }
                Work::File(j) => j,
                Work::Attachments(paths, mut reply) => {
                    tokio::select! {
                        _=reply.closed()=>{},
                        result=files::attachments(sftp.as_ref(),paths)=>{let _=reply.send(result);}
                    }
                    continue;
                }
                Work::Suggest(path, terminal) => {
                    let entries = if let Some(s) = &sftp {
                        files::list(s, &path)
                            .await
                            .map(|l| l.entries)
                            .unwrap_or_default()
                    } else {
                        vec![]
                    };
                    if events
                        .send(Event::Candidates(path, terminal, entries))
                        .await
                        .is_err()
                    {
                        break;
                    }
                    continue;
                }
            };
            let evt = match files::run(sftp.as_ref(), job, &events).await {
                Ok(change) => Event::Files(change),
                Err(e) => Event::Error(format!("{e:#}")),
            };
            if events.send(evt).await.is_err() {
                break;
            }
        }
    });
    let mut agent: Option<tokio::task::AbortHandle> = None;

    let command_ssh = ssh.clone();
    let command_events = tx.clone();
    tasks.spawn(async move {
        if let Ok(Ok(bytes)) = timeout(
            Duration::from_secs(8),
            collect(&command_ssh, crate::commands::LIST, 1 << 20),
        )
        .await
        {
            let _ = command_events
                .send(Event::Commands(crate::commands::Commands::parse(&bytes)))
                .await;
        }
    });
    let project_ssh = ssh.clone();
    let mut project_task: Option<tokio::task::AbortHandle> = None;
    let usage_ssh = ssh.clone();
    let mut usage_task: Option<tokio::task::AbortHandle> = None;
    let events = tx.clone();
    tasks.spawn(async move {
        loop {
            if let Ok(Ok(stats)) = timeout(Duration::from_secs(10), sample(&ssh)).await
                && events.send(Event::Stats(stats)).await.is_err()
            {
                break;
            }
            tokio::time::sleep(Duration::from_secs(3)).await;
        }
    });
    let _ = tx.send(Event::Ready).await;
    loop {
        tokio::select! {
            msg=ch.wait()=>match msg{
                Some(ChannelMsg::Data{data}|ChannelMsg::ExtendedData{data,..})=>{
                    if tx.send(Event::Output(data.to_vec())).await.is_err(){break}
                }
                Some(ChannelMsg::Failure)=>bail!("主机拒绝分配终端或启动 Shell"),
                Some(ChannelMsg::Eof|ChannelMsg::Close|ChannelMsg::ExitStatus{..})|None=>break,
                _=>{}
            },
            req=rx.recv()=>match req{
                Some(Request::Data(bytes))=>ch.data_bytes(bytes).await?,
                Some(Request::Resize(w,h))=>ch.window_change(w.into(),h.into(),0,0).await?,
                Some(Request::Files(job))=>{let _=file_tx.send(Work::File(job));}
                Some(Request::Mcp(call))=>{let _=file_tx.send(Work::Mcp(call));}
                Some(Request::Suggest(path,term))=>{let _=file_tx.send(Work::Suggest(path,term));}
                Some(Request::Project(id,path))=>{
                    if let Some(old)=project_task.take(){old.abort();}
                    let (ssh,events)=(project_ssh.clone(),tx.clone());
                    project_task=Some(tasks.spawn(async move{
                        tokio::time::sleep(Duration::from_millis(250)).await;
                        if let Some(cmd)=project_command(&path)
                            && let Ok(Ok(data))=timeout(Duration::from_secs(4),collect(&ssh,&cmd,4096)).await {
                            let _=events.send(Event::Project(id,parse_project(&data))).await;
                        }
                    }));
                }
                Some(Request::Usage(path))=>{
                    if let Some(old)=usage_task.take(){old.abort();}
                    let (ssh,events)=(usage_ssh.clone(),tx.clone());
                    usage_task=Some(tasks.spawn(async move{
                        tokio::time::sleep(Duration::from_millis(300)).await;
                        let usage=timeout(Duration::from_secs(12),usage(&ssh,&path)).await.ok().and_then(Result::ok);
                        let _=events.send(Event::Usage(path,usage)).await;
                    }));
                }
                Some(Request::Ask{model,question,history,paths})=>{
                    let files=file_tx.clone();
                    let events=tx.clone();

                    agent=Some(tasks.spawn(async move{
                        let msg=run_agent(&events,model,question,history,paths,files).await;
                        let _=events.send(Event::answer(msg)).await;
                    }));
                }
                Some(Request::Stop)=>{if let Some(a)=agent.take(){a.abort();}},
                None=>break
            },
            _=tasks.join_next(),if !tasks.is_empty()=>{}
        }
    }
    Ok(())
}

#[derive(Clone, Copy)]
pub struct Stats {
    pub cpu: f32,
    pub ram: f32,
    pub disk: Option<f32>,
    pub rx: u64,
    pub tx: u64,
    pub gpu: Option<f32>,
}
const SAMPLE: &str = r#"export LC_ALL=C
sample() {
awk '/^cpu /{print $2+$3+$4+$5+$6+$7+$8+$9,$5+$6;exit}' /proc/stat
awk -F'[: ]+' 'NR>2 && $2!="lo"{d+=$3;u+=$11}END{printf "%.0f %.0f\n",d,u}' /proc/net/dev
}
sample
sleep 1
sample
awk '/MemTotal:/{t=$2}/MemAvailable:/{a=$2}END{if(t)print 100*(t-a)/t}' /proc/meminfo
df -P / | awk 'NR==2{gsub(/%/,"",$5);print $5}'
if command -v nvidia-smi >/dev/null 2>&1; then nvidia-smi --query-gpu=utilization.gpu --format=csv,noheader,nounits | head -1
else for f in /sys/class/drm/card*/device/gpu_busy_percent; do if test -r "$f"; then cat "$f";break;fi;done;fi"#;
fn parse(buf: &[u8]) -> Result<Stats> {
    let s = std::str::from_utf8(buf)?;
    let v = s
        .split_whitespace()
        .map(str::parse::<f64>)
        .collect::<Result<Vec<_>, _>>()?;
    ensure!(v.len() >= 10 && v[4] > v[0], "数据不足");
    Ok(Stats {
        cpu: (100. * (1. - (v[5] - v[1]) / (v[4] - v[0]))) as f32,
        ram: v[8] as f32,
        disk: Some(v[9] as f32),
        rx: (v[6] - v[2]) as u64,
        tx: (v[7] - v[3]) as u64,
        gpu: v.get(10).map(|n| *n as f32),
    })
}
async fn sample(ssh: &Ssh) -> Result<Stats> {
    parse(&collect(ssh, SAMPLE, 4096).await?)
}
pub struct Usage {
    pub bytes: u64,
    pub total: u64,
    pub partial: bool,
}
fn usage_command(path: &str) -> Result<String> {
    ensure!(path.starts_with('/') && !path.contains('\0'), "无效目录");
    let literal = path.replace('\'', r"'\''");
    Ok(format!(
        r#"export LC_ALL=C
cd '{literal}' || exit 1
if command -v timeout >/dev/null 2>&1; then timeout 9 du -skx . 2>/dev/null; else du -skx . 2>/dev/null; fi
echo $?
df -Pk . | awk 'NR==2 {{print $2}}'"#
    ))
}
fn parse_usage(data: &[u8]) -> Result<Usage> {
    let mut lines = std::str::from_utf8(data)?.lines();
    let blocks = lines
        .next()
        .and_then(|l| l.strip_suffix('.'))
        .unwrap_or("")
        .trim()
        .parse::<u64>()?;
    let status = lines.next().unwrap_or("").parse::<u32>()?;
    let total = lines.next().unwrap_or("").trim().parse::<u64>()?;
    ensure!(total > 0 && status <= 1, "无法统计");
    Ok(Usage {
        bytes: blocks.saturating_mul(1024),
        total: total.saturating_mul(1024),
        partial: status != 0,
    })
}
async fn usage(ssh: &Ssh, path: &str) -> Result<Usage> {
    parse_usage(&collect(ssh, &usage_command(path)?, 4096).await?)
}
#[test]
fn directory_usage() {
    assert_eq!(
        usage_command("/a'b $(foo)").unwrap().lines().nth(1),
        Some(r"cd '/a'\''b $(foo)' || exit 1")
    );
    assert!(usage_command("..").is_err());
    assert!(parse_usage(b"124\n99999\n").is_err());
    let u = parse_usage(b"512\t.\n1\n1024\n").unwrap();
    assert!(u.partial && u.bytes * 2 == u.total);
}
async fn collect(ssh: &Ssh, command: &str, limit: usize) -> Result<Vec<u8>> {
    let mut ch = ssh.channel_open_session().await?;
    ch.exec(true, command).await?;
    let mut buf = vec![];
    while let Some(msg) = ch.wait().await {
        match msg {
            ChannelMsg::Data { data } => {
                ensure!(buf.len() + data.len() <= limit, "异常采样");
                buf.extend_from_slice(&data);
            }
            ChannelMsg::Eof | ChannelMsg::Close | ChannelMsg::Failure => break,
            _ => {}
        }
    }
    Ok(buf)
}
#[test]
fn stats() {
    let s = parse(b"100 50 10 20 200 120 20 50 45 30 8").unwrap();
    assert_eq!((s.cpu, s.rx, s.tx, s.gpu), (30., 10, 30, Some(8.)));
}

async fn run_agent(
    tx: &Tx,
    m: Model,
    question: String,
    history: String,
    paths: Vec<String>,
    files: mpsc::UnboundedSender<Work>,
) -> Result<String> {
    let attachments = if paths.is_empty() {
        String::new()
    } else {
        let (send, result) = oneshot::channel();
        files
            .send(Work::Attachments(paths, send))
            .map_err(|_| anyhow::anyhow!("文件服务已关闭"))?;
        result.await??
    };
    chat(tx, m, question, history, attachments).await
}
pub(super) async fn chat(
    tx: &Tx,
    m: Model,
    question: String,
    history: String,
    attachments: String,
) -> Result<String> {
    let (m, mut budget, mut prompt) = tokio::task::spawn_blocking(move || -> Result<_> {
        let budget = ai::Budget::new(&m)?;
        let prompt = budget.prepare(&question, &history, &attachments)?;
        Ok((m, budget, prompt))
    })
    .await??;
    for turn in 0..=5 {
        let answer = ai::ask(&m, &mut budget, &prompt, tx).await?;
        let Some((proposal, auto)) = ai::instruction(&answer, m.access) else {
            return Ok(answer);
        };
        if turn == 5 {
            return Ok("已达本轮 5 条命令上限，请检查结果后再继续。".into());
        }
        let cmd = proposal.command.clone();
        let (reply, result) = oneshot::channel();
        if tx
            .send(Event::Proposal(proposal, auto, reply))
            .await
            .is_err()
        {
            bail!("已断开")
        }
        let Some(output) = result.await.unwrap_or(None) else {
            return Ok("已停止本轮操作。".into());
        };
        let clean = ai::redact(&output);
        prompt = budget.follow_up(&prompt, &cmd, &clean)?;
    }
    unreachable!()
}

#[tokio::test]
async fn attachment_picker_routes_keys_before_the_terminal() -> Result<()> {
    use eframe::egui::{Context, Event as Input, Key, Modifiers, Pos2, RawInput, Rect, vec2};
    let dir = tempfile::tempdir()?;
    let mut app = crate::App::new(dir.path().join("test.json"));
    let (send, mut requests) = mpsc::unbounded_channel();
    let (events, rx) = mpsc::channel(8);
    app.sess.conn = Some(Connection {
        send,
        events: rx,
        task: tokio::spawn(async {}),
    });
    app.sess.local = Some("PowerShell 7".into());
    app.sess.ready = true;
    app.sess.term.output(b"PS C:\\demo> ");
    let ctx = Context::default();
    let frame = |app: &mut crate::App, events| {
        let mut output = ctx.run_ui(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1150., 760.))),
                events,
                ..Default::default()
            },
            |ui| app.panels(ui),
        );
        output.textures_delta.clear();
    };
    let press = |key| {
        vec![Input::Key {
            key,
            modifiers: Modifiers::NONE,
            physical_key: None,
            pressed: true,
            repeat: false,
        }]
    };
    let listing = || files::Listing {
        path: "C:/demo".into(),
        entries: [
            "docs",
            "folder",
            "link",
            "file one.txt",
            "last.txt",
            "报告.md",
        ]
        .map(|name| files::Entry {
            name: name.into(),
            dir: matches!(name, "docs" | "folder"),
            link: name == "link",
            size: 10,
        })
        .into(),
    };
    frame(&mut app, vec![]);
    frame(&mut app, vec![Input::Text("分析 @".into())]);
    assert!(app.sess.term.picking && app.sess.working);
    frame(&mut app, press(Key::Enter));
    assert!(app.sess.term.picking && app.sess.dialog.is_none());
    events
        .send(Event::Files(Change::Listed(listing(), true)))
        .await
        .unwrap();
    app.pump();
    frame(&mut app, press(Key::ArrowUp));
    frame(&mut app, press(Key::ArrowDown));
    frame(&mut app, press(Key::ArrowDown));
    frame(&mut app, vec![Input::Text("OLD".into())]);
    frame(&mut app, press(Key::ArrowRight));
    assert!(app.sess.working);
    assert_eq!(app.sess.term.line, "分析 @");
    events
        .send(Event::Files(Change::Listed(
            files::Listing {
                path: "C:/demo/folder".into(),
                entries: vec![],
            },
            true,
        )))
        .await
        .unwrap();
    app.pump();
    frame(&mut app, press(Key::ArrowUp));
    frame(&mut app, press(Key::Enter));
    assert!(app.sess.term.picking && app.sess.term.refs.is_empty());
    frame(&mut app, press(Key::ArrowLeft));
    assert!(app.sess.working);
    events
        .send(Event::Files(Change::Listed(listing(), true)))
        .await
        .unwrap();
    app.pump();
    // Returning highlights "folder" again. Down skips the symlink and Right
    // on a regular file leaves the draft and cursor untouched.
    frame(&mut app, press(Key::ArrowDown));
    frame(&mut app, press(Key::ArrowRight));
    assert!(!app.sess.working && app.sess.term.picking);
    frame(&mut app, press(Key::Enter));
    assert_eq!(app.sess.term.refs, ["C:/demo/file one.txt"]);
    assert!(!app.sess.term.picking);
    app.sess.files = Some(listing());
    frame(&mut app, vec![Input::Text("和 @".into())]);
    frame(&mut app, press(Key::Enter));
    assert_eq!(
        app.sess.term.line,
        "分析 @C:/demo/file one.txt 和 @C:/demo/docs "
    );
    frame(&mut app, vec![Input::Text("@".into())]);
    frame(&mut app, press(Key::Escape));
    assert!(!app.sess.term.picking && app.sess.dialog.is_none());
    assert_eq!(app.sess.term.refs.len(), 2);
    frame(&mut app, vec![Input::Text("看 @".into())]);
    frame(&mut app, vec![Input::Text("TXT".into())]);
    frame(&mut app, press(Key::ArrowDown));
    frame(&mut app, press(Key::Enter));
    assert_eq!(app.sess.term.refs.last().unwrap(), "C:/demo/last.txt");
    assert!(app.sess.term.line.ends_with("看 @C:/demo/last.txt "));
    frame(&mut app, vec![Input::Text("@".into())]);
    frame(&mut app, press(Key::Backspace));
    assert!(!app.sess.term.picking);
    app.sess.term.reset_line();
    app.sess.term.line = "请分析谢谢".into();
    app.sess.term.cursor_target = Some(3);
    frame(&mut app, vec![Input::Text("@报错".into())]);
    frame(&mut app, press(Key::Enter));
    assert!(app.sess.term.picking && app.sess.term.refs.is_empty());
    frame(&mut app, press(Key::Backspace));
    let mut confirm = vec![Input::Text("告".into())];
    confirm.extend(press(Key::Enter));
    frame(&mut app, confirm);
    assert_eq!(app.sess.term.refs, ["C:/demo/报告.md"]);
    assert_eq!(app.sess.term.line, "请分析@C:/demo/报告.md 谢谢");
    let mut dirs = vec![];
    while let Ok(request) = requests.try_recv() {
        match request {
            Request::Files(Job::List(p, true)) => dirs.push(p),
            Request::Ask { .. } | Request::Data(_) => panic!("unexpected command or AI request"),
            _ => {}
        }
    }
    assert_eq!(dirs, [".", "C:/demo/folder", "C:/demo"]);
    Ok(())
}

#[tokio::test]
async fn enter_sends_question_once_without_review() -> Result<()> {
    use crate::{Action, App, Route};
    let dir = tempfile::tempdir()?;
    let mut app = App::new(dir.path().join("vault.json"));
    let model = &mut app.vault.as_mut().unwrap().config.model;
    model.url = "https://example.com/v1".into();
    model.name = "test".into();
    let (send, mut rx) = mpsc::unbounded_channel();
    app.sess.conn = Some(Connection {
        send,
        events: mpsc::channel(1).1,
        task: tokio::spawn(async {}),
    });
    app.sess.ready = true;
    app.sess.term.output(b"recent error\r\nroot@host:~# ");
    app.sess.term.line = "检查 @/tmp/app.log".into();
    app.sess.term.refs.push("/tmp/app.log".into());
    app.action(Action::Submit(Route::Ask));
    assert!(app.sess.term.busy && app.sess.term.line.is_empty());
    let visible = app.sess.term.context(4096);
    assert_eq!(visible.matches("检查 @/tmp/app.log").count(), 1);
    let Request::Ask {
        question,
        history,
        paths,
        model,
    } = rx.try_recv()?
    else {
        panic!("wrong route")
    };
    assert_eq!(model.name, "test");
    assert_eq!(question, "检查 @/tmp/app.log");
    assert!(history.contains("recent error") && !history.contains(&question));
    assert_eq!(paths, ["/tmp/app.log"]);
    app.action(Action::Submit(Route::Ask));
    assert!(rx.try_recv().is_err());
    app.sess.term.stop();
    assert_eq!(app.sess.term.context(4096).matches(&question).count(), 1);
    Ok(())
}

// The path originates in untrusted terminal text. Accept only an absolute or
// home-relative path and pass it as a single literal argument, never as code.
fn project_command(path: &str) -> Option<String> {
    if path.len() > 2048 || path.contains(char::is_control) {
        return None;
    }
    let quote = |p: &str| format!("'{}'", p.replace('\'', r"'\''"));
    let dir = if path == "~" {
        r#""$HOME""#.into()
    } else if let Some(s) = path.strip_prefix("~/") {
        format!(r#""$HOME"/{}"#, quote(s))
    } else if path.starts_with('/') {
        quote(path)
    } else {
        return None;
    };
    Some(format!(
        r#"cd {dir} 2>/dev/null || exit 1
export LC_ALL=C GIT_OPTIONAL_LOCKS=0 GIT_NO_LAZY_FETCH=1
for f in .python-version .nvmrc .node-version rust-toolchain; do
  if [ -f "$f" ] && [ ! -L "$f" ]; then
    printf '%s ' "$f"; head -c 48 "$f" 2>/dev/null | head -n 1; printf '\n'; break
  fi
done
if command -v git >/dev/null 2>&1; then
  git --no-optional-locks -c core.fsmonitor=false -c core.untrackedCache=false status --porcelain=v1 --branch --ignore-submodules=all 2>/dev/null | head -n 2 | cut -c 1-180
fi"#
    ))
}

fn parse_project(bytes: &[u8]) -> crate::prompt::Project {
    let mut info = crate::prompt::Project::default();
    let data = String::from_utf8_lossy(bytes);
    let mut lines = data.lines();
    while let Some(line) = lines.next() {
        if let Some(branch) = line.strip_prefix("## ") {
            let branch = branch
                .trim_start_matches("No commits yet on ")
                .trim_start_matches("Initial commit on ")
                .split("...")
                .next()
                .unwrap_or("");
            if !branch.contains(char::is_control) && !branch.contains(['\u{202d}', '\u{202e}']) {
                info.branch = branch.to_string();
                info.changed = lines.next().is_some_and(|l| !l.is_empty());
            }
            break;
        }
        if let Some((file, version)) = line.split_once(' ') {
            let name = match file {
                ".nvmrc" | ".node-version" => "Node",
                ".python-version" => "Python",
                "rust-toolchain" => "Rust",
                _ => continue,
            };
            let v = version.trim();
            if !v.is_empty()
                && v.len() <= 32
                && v.chars()
                    .all(|c| c.is_ascii_alphanumeric() || ".-_".contains(c))
            {
                info.version = format!("{name} {v}");
            }
        }
    }
    info
}

#[test]
fn project_details_are_read_only_and_scoped() {
    assert!(project_command("here").is_none());
    assert!(project_command("/tmp\nwhoami").is_none());
    let cmd = project_command("~/test's $(echo foo)").unwrap();
    assert_eq!(
        cmd.lines().next(),
        Some(r#"cd "$HOME"/'test'\''s $(echo foo)' 2>/dev/null || exit 1"#)
    );
    assert!(cmd.contains("--no-optional-locks"));
    let p = parse_project(b".nvmrc 22.10.0\n\n## main...origin/main [ahead 1]\n M app.js\n");
    assert_eq!(p.branch, "main");
    assert_eq!(p.version, "Node 22.10.0");
    assert!(p.changed);
    assert_eq!(parse_project(b""), Default::default());
}

#[tokio::test]
async fn exit_only_closes_its_own_terminated_shell() -> Result<()> {
    use crate::{Action, App, Route, Session};
    let temp = tempfile::tempdir()?;
    let mut app = App::new(temp.path().join("config.json"));
    for (line, extra, end, close) in [
        ("exit", "", Event::Closed, true),
        ("exit 1", "", Event::Closed, true),
        ("logout", "", Event::Closed, true),
        ("exit", "outer@host:~$ ", Event::Closed, false),
        ("exit", "", Event::End("network error".into()), false),
        ("echo exit", "", Event::Closed, false),
        ("exit && pwd", "", Event::Closed, false),
    ] {
        let (send, mut rx) = mpsc::unbounded_channel();
        let (tx, events) = mpsc::channel(8);
        app.sess = Session {
            host: Some(0),
            tab: 1,
            ready: true,
            conn: Some(Connection {
                send,
                events,
                task: tokio::spawn(async {}),
            }),
            ..Default::default()
        };
        app.background = vec![Session {
            tab: 2,
            local: Some("test".into()),
            ..Default::default()
        }];
        app.sess.term.output(b"dev@box:~$ ");
        app.sess.term.line = line.into();
        app.action(Action::Submit(Route::Shell));
        assert!(matches!(rx.try_recv(), Ok(Request::Data(_))));
        app.pump();
        assert!(app.sess.ready);
        app.select(2);
        tx.send(Event::Output(format!("{line}\r\n{extra}").into_bytes()))
            .await
            .unwrap();
        tx.send(end).await.unwrap();
        app.pump();
        assert_eq!(app.sess.tab, 2);
        assert_eq!(app.session(1).is_none(), close, "{line} {extra}");
        if !close {
            let session = app.session_mut(1).unwrap();
            assert!(!session.ready && !session.notices.is_empty());
            assert!(session.term.context(4096).contains(line));
        }
    }
    Ok(())
}

#[tokio::test]
async fn ai_messages_and_commands_return_to_their_own_tab() -> Result<()> {
    use crate::{Action, App, Route, Session};
    let temp = tempfile::tempdir()?;
    let mut app = App::new(temp.path().join("config.json"));
    let model = &mut app.vault.as_mut().unwrap().config.model;
    model.name = "example".into();
    model.url = "https://example.com/v1".into();
    let mock = |i: usize| {
        let (send, rx) = mpsc::unbounded_channel();
        let (tx, events) = mpsc::channel(16);
        let conn = Connection {
            send,
            events,
            task: tokio::spawn(async {}),
        };
        (
            Session {
                tab: i as u64 + 1,
                host: Some(i),
                ready: true,
                conn: Some(conn),
                ..Default::default()
            },
            tx,
            rx,
        )
    };
    let (a, ta, mut ra) = mock(0);
    let (b, tb, mut rb) = mock(1);
    app.sess = a;
    app.background.push(b);
    for (i, name, other, rx) in [(0, "alpha", "beta", &mut ra), (1, "beta", "alpha", &mut rb)] {
        app.select(i + 1);
        app.sess
            .term
            .output(format!("log-{name}\r\ndev@box:~$ ").as_bytes());
        app.sess.term.line = format!("question-{name}");
        app.sess.term.refs.push(format!("/{name}"));
        app.action(Action::Submit(Route::Ask));
        let Request::Ask {
            question,
            history,
            paths,
            ..
        } = rx.try_recv()?
        else {
            panic!("expected Ask")
        };
        assert_eq!(question, format!("question-{name}"));
        assert_eq!(paths, [format!("/{name}")]);
        assert!(history.contains(name) && !history.contains(other));
    }
    tb.send(Event::Answer("reply-beta".into())).await.unwrap();
    ta.send(Event::Answer("reply-alpha".into())).await.unwrap();
    app.pump();
    let b = app.sess.term.context(4096);
    let a = app.background[0].term.context(4096);
    assert!(b.contains("reply-beta") && !b.contains("alpha"));
    assert!(a.contains("reply-alpha") && !a.contains("beta"));
    let (reply, _result) = oneshot::channel();
    app.background[0].term.busy = true;
    ta.send(Event::Proposal(
        ai::Command {
            command: "pwd".into(),
            markdown: "dir".into(),
        },
        false,
        reply,
    ))
    .await
    .unwrap();
    app.pump();
    assert!(app.background[0].term.awaiting() && !app.sess.term.awaiting());
    assert!(ra.try_recv().is_err() && rb.try_recv().is_err());
    app.select(1);
    app.sess
        .term
        .decide(&app.sess.conn.as_ref().unwrap().send, true);
    assert!(matches!(ra.try_recv(),Ok(Request::Data(b)) if b==b"pwd\r"));
    assert!(rb.try_recv().is_err());
    // An authorized automatic command must target B even while A is visible.
    // A locked window must wait until its configuration is available again.
    app.vault.as_mut().unwrap().config.model.access = ai::Access::Auto;
    let vault = app.vault.take();
    let (reply, _auto_result) = oneshot::channel();
    app.background[0].term.busy = true;
    tb.send(Event::Proposal(
        ai::Command {
            command: "date".into(),
            markdown: "time".into(),
        },
        true,
        reply,
    ))
    .await
    .unwrap();
    app.pump();
    assert!(ra.try_recv().is_err() && rb.try_recv().is_err());
    app.vault = vault;
    app.pump();
    assert!(matches!(rb.try_recv(), Ok(Request::Data(b)) if b==b"date\r"));
    assert!(ra.try_recv().is_err());
    app.select(2);
    app.sess.term.stop();
    ta.send(Event::End("lost alpha".into())).await.unwrap();
    app.pump();
    assert!(app.sess.ready && app.sess.notices.is_empty() && !app.background[0].ready);
    app.sess.term.clear();
    assert!(!app.sess.term.context(4096).contains("reply-beta"));
    assert!(app.background[0].term.context(4096).contains("reply-alpha"));
    Ok(())
}

#[tokio::test]
async fn opening_follows_the_prompt_but_refresh_keeps_the_browsed_directory() -> Result<()> {
    let (send, mut requests) = mpsc::unbounded_channel();
    let (events, rx) = mpsc::channel(8);
    let mut s = crate::Session {
        conn: Some(Connection {
            send,
            events: rx,
            task: tokio::spawn(async {}),
        }),
        ..Default::default()
    };
    s.set_files_open(true);
    events.send(Event::Ready).await.unwrap();
    s.pump();
    assert!(matches!(requests.try_recv(), Ok(Request::Resize(..))));
    assert!(requests.try_recv().is_err());
    events
        .send(Event::Output(b"dev@box:/srv/first$ ".to_vec()))
        .await
        .unwrap();
    s.pump();
    assert!(
        matches!(requests.try_recv(),Ok(Request::Files(Job::List(p,false))) if p=="/srv/first")
    );
    let listing = |p: &str| {
        Event::Files(Change::Listed(
            files::Listing {
                path: p.into(),
                entries: vec![],
            },
            false,
        ))
    };
    events.send(listing("/srv/first")).await.unwrap();
    s.pump();
    assert!(matches!(requests.try_recv(), Ok(Request::Usage(_))));
    s.job(Job::List("/manual".into(), false));
    assert!(matches!(requests.try_recv(),Ok(Request::Files(Job::List(p,false))) if p=="/manual"));
    events.send(listing("/manual")).await.unwrap();
    events
        .send(Event::Output(
            b"cd /srv/second\r\ndev@box:/srv/second$ ".to_vec(),
        ))
        .await
        .unwrap();
    s.pump();
    assert!(matches!(requests.try_recv(), Ok(Request::Usage(_))));
    assert!(requests.try_recv().is_err());
    s.refresh();
    assert!(matches!(requests.try_recv(),Ok(Request::Files(Job::List(p,false))) if p=="/manual"));
    s.set_files_open(false);
    s.set_files_open(true);
    events.send(listing("/manual")).await.unwrap();
    s.pump();
    assert!(matches!(requests.try_recv(), Ok(Request::Usage(_))));
    assert!(
        matches!(requests.try_recv(),Ok(Request::Files(Job::List(p,false))) if p=="/srv/second")
    );
    Ok(())
}
