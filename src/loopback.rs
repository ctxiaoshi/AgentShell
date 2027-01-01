use super::*;
use anyhow::Result;
use russh::{
    Channel, ChannelId,
    keys::{Algorithm, PrivateKey},
    server::{self, Auth, Msg, Session as Peer},
};
use russh_sftp::protocol::{File, FileAttributes, Handle, Name, SftpHandle, Status, StatusCode};
use std::sync::Arc;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};
#[derive(Default)]
struct Files(bool, Vec<u8>);
impl russh_sftp::server::Handler for Files {
    type Error = StatusCode;
    fn unimplemented(&self) -> StatusCode {
        StatusCode::OpUnsupported
    }
    async fn realpath(&mut self, id: u32, path: String) -> Result<Name, StatusCode> {
        Ok(Name {
            id,
            files: vec![File::dummy(if path.starts_with("/demo/") {
                &path
            } else {
                "/demo"
            })],
        })
    }
    async fn opendir(&mut self, id: u32, path: String) -> Result<Handle, StatusCode> {
        self.0 = false;
        Ok(Handle {
            id,
            handle: path.into(),
        })
    }
    async fn readdir(&mut self, id: u32, _: SftpHandle) -> Result<Name, StatusCode> {
        if self.0 {
            return Err(StatusCode::Eof);
        }
        self.0 = true;
        Ok(Name {
            id,
            files: vec![File::new("README.md", FileAttributes::default())],
        })
    }
    async fn open(
        &mut self,
        id: u32,
        path: String,
        flags: russh_sftp::protocol::OpenFlags,
        _: FileAttributes,
    ) -> Result<Handle, StatusCode> {
        use russh_sftp::protocol::OpenFlags;
        if path != "/demo/target/payload.bin" {
            return Err(StatusCode::NoSuchFile);
        }
        if flags.contains(OpenFlags::WRITE) {
            assert!(flags.contains(OpenFlags::EXCLUDE));
            if !self.1.is_empty() {
                return Err(StatusCode::Failure);
            }
        }
        Ok(Handle {
            id,
            handle: path.into(),
        })
    }
    async fn lstat(
        &mut self,
        id: u32,
        path: String,
    ) -> Result<russh_sftp::protocol::Attrs, StatusCode> {
        if path != "/demo/target/payload.bin" {
            return Err(StatusCode::NoSuchFile);
        }
        Ok(russh_sftp::protocol::Attrs {
            id,
            attrs: FileAttributes {
                permissions: Some(0o100600),
                size: Some(self.1.len() as u64),
                ..FileAttributes::empty()
            },
        })
    }
    async fn write(
        &mut self,
        id: u32,
        _: SftpHandle,
        offset: u64,
        data: Vec<u8>,
    ) -> Result<Status, StatusCode> {
        assert_eq!(offset as usize, self.1.len());
        self.1.extend(data);
        Ok(Uploads::ok(id))
    }
    async fn read(
        &mut self,
        id: u32,
        _: SftpHandle,
        offset: u64,
        len: u32,
    ) -> Result<russh_sftp::protocol::Data, StatusCode> {
        let start = offset as usize;
        if start >= self.1.len() {
            return Err(StatusCode::Eof);
        }
        Ok(russh_sftp::protocol::Data {
            id,
            data: self.1[start..(start + len as usize).min(self.1.len())].to_vec(),
        })
    }
    async fn close(&mut self, id: u32, _: SftpHandle) -> Result<Status, StatusCode> {
        Ok(Status {
            id,
            status_code: StatusCode::Ok,
            error_message: String::new(),
            language_tag: String::new(),
        })
    }
}
#[derive(Default)]
pub(super) struct Server(
    std::collections::HashMap<ChannelId, Channel<Msg>>,
    Option<ChannelId>,
);
impl server::Handler for Server {
    type Error = anyhow::Error;
    async fn auth_openssh_certificate(
        &mut self,
        user: &str,
        cert: &russh::keys::Certificate,
    ) -> Result<Auth> {
        assert_eq!(user, "cert-user");
        assert_eq!(cert.valid_principals(), &["cert-user"]);
        cert.verify_signature()?;
        Ok(Auth::Accept)
    }
    async fn auth_password(&mut self, u: &str, p: &str) -> Result<Auth> {
        assert_eq!((u, p), ("tester", "dummy"));
        Ok(Auth::Accept)
    }
    async fn channel_open_session(
        &mut self,
        ch: Channel<Msg>,
        reply: server::ChannelOpenHandle,
        _: &mut Peer,
    ) -> Result<()> {
        self.0.insert(ch.id(), ch);
        reply.accept().await;
        Ok(())
    }
    async fn subsystem_request(&mut self, id: ChannelId, name: &str, s: &mut Peer) -> Result<()> {
        assert_eq!(name, "sftp");
        s.channel_success(id)?;
        let stream = self.0.remove(&id).unwrap().into_stream();
        tokio::spawn(async move {
            russh_sftp::server::run(stream, Files::default()).await;
        });
        Ok(())
    }
    async fn shell_request(&mut self, id: ChannelId, s: &mut Peer) -> Result<()> {
        s.channel_success(id)?;
        self.1 = Some(id);
        s.data(id, b"test@demo:~$ ".to_vec())?;
        Ok(())
    }
    async fn data(&mut self, id: ChannelId, data: &[u8], s: &mut Peer) -> Result<()> {
        if self.0.contains_key(&id) {
            assert_eq!(self.1, Some(id));
            if data == b"pwd\r" {
                s.data(id, b"pwd\r\n/working-dir\r\ntest@demo:~$ ".to_vec())?;
            } else {
                s.data(id, data.to_vec())?;
            }
        }
        Ok(())
    }
    async fn exec_request(&mut self, id: ChannelId, cmd: &[u8], s: &mut Peer) -> Result<()> {
        s.channel_success(id)?;
        if cmd == b"pwd" {
            panic!("model command used a separate exec channel")
        } else if cmd == crate::commands::LIST.as_bytes() {
            s.data(id, b"ls\nmy-remote-cli\n".to_vec())?;
        } else if String::from_utf8_lossy(cmd).contains("du -skx") {
            s.data(id, b"128\t.\n0\n512\n".to_vec())?
        } else {
            s.data(id, b"1 2 3 4 11 7 8 9 80 35".to_vec())?
        }
        s.exit_status_request(id, 0)?;
        s.eof(id)?;
        s.close(id)?;
        Ok(())
    }
}
#[tokio::test]
async fn ssh_sftp_and_assistant() -> Result<()> {
    let tcp = TcpListener::bind("127.0.0.1:0").await?;
    let mut h = Host::default();
    h.addr = "127.0.0.1".into();
    h.user = "tester".into();
    h.password = "dummy".into();
    h.port = tcp.local_addr()?.port();
    let config = server::Config {
        keys: vec![PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519)?],
        ..Default::default()
    };
    tokio::spawn(async move {
        let (socket, _) = tcp.accept().await.unwrap();
        server::run_stream(Arc::new(config), socket, Server::default())
            .await
            .unwrap()
            .await
            .unwrap();
    });
    let http = TcpListener::bind("127.0.0.1:0").await?;
    let mut model = Model::default();
    model.url = format!("http://{}/v1", http.local_addr()?);
    model.name = "test".into();
    let mock = tokio::spawn(async move {
        for result in [r#"{"command":"pwd"}"#, "done"] {
            let (mut socket, _) = http.accept().await.unwrap();
            let mut buf = [0; 8192];
            let n = socket.read(&mut buf).await.unwrap();
            let body = String::from_utf8_lossy(&buf[..n]);
            assert!(body.starts_with("POST /v1/chat/completions"));
            assert!(body.contains("test prompt") && body.contains("recent terminal output"));
            if result == "done" {
                assert!(body.contains("/working-dir"))
            }
            let res = serde_json::json!({"choices":[{"message":{"content":result}}]}).to_string();
            socket
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{res}",
                        res.len()
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
        }
    });
    let mut conn = Connection::new(h.clone());
    let mut flags: u16 = 0;
    let mut term = Terminal::default();
    tokio::time::timeout(Duration::from_secs(12), async {
        while let Some(e) = conn.events.recv().await {
            match e {
                Message::Trust(fp, reply) => {
                    assert!(fp.starts_with("SHA256:"));
                    reply.send(true).unwrap();
                    flags |= 1;
                }
                Message::Ready => {
                    conn.send
                        .send(Request::Data(b"hello\r\ntest@demo:~$ ".to_vec()))
                        .unwrap();
                    conn.send
                        .send(Request::Files(Job::List(".".into(), false)))
                        .unwrap();
                    conn.send.send(Request::Usage("/demo".into())).unwrap();
                    conn.send.send(Request::Suggest("~/".into(), true)).unwrap();
                    conn.send
                        .send(Request::Ask {
                            model: model.clone(),
                            question: "test prompt".into(),
                            history: "recent terminal output".into(),
                            paths: vec![],
                        })
                        .unwrap();
                }
                Message::Output(v) => {
                    term.output(&v);
                    if String::from_utf8_lossy(&v).contains("/working-dir") {
                        tokio::time::sleep(Duration::from_millis(300)).await;
                        term.tick();
                        flags |= 32;
                    }
                    if v.windows(5).any(|s| s == b"hello") {
                        flags |= 2;
                    }
                }
                Message::Commands(names) => {
                    let job = names.job("my-remote-cli --arg", 14.);
                    assert_ne!(job.sections[0].format.color, INK);
                    flags |= 512;
                }
                Message::Stats(s) => {
                    assert_eq!(s.ram, 80.);
                    flags |= 4;
                }
                Message::Files(Change::Listed(d, _)) => {
                    assert_eq!(d.entries[0].name, "README.md");
                    flags |= 8;
                }
                Message::Usage(path, Some(usage)) => {
                    assert_eq!(path, "/demo");
                    assert_eq!(usage.bytes * 4, usage.total);
                    flags |= 128;
                }
                Message::Candidates(dir, true, entries) => {
                    assert_eq!(dir, "~/");
                    assert_eq!(entries[0].name, "README.md");
                    flags |= 256;
                }
                Message::Proposal(cmd, auto, reply) => {
                    assert!(!auto);
                    assert_eq!(cmd.command, "pwd");
                    term.begin_question("所在目录");
                    term.propose(cmd, auto, reply);
                    assert!(term.awaiting());
                    click_execute(&mut term, &conn.send);
                    assert!(!term.awaiting(), "one inline click must finish approval");
                    flags |= 16;
                }
                Message::Answer(a) => {
                    assert_eq!(a, "done");
                    flags |= 64;
                }
                Message::Error(e) | Message::End(e) => panic!("{e}"),
                _ => {}
            }
            if flags == 1023 {
                break;
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("observed events mask: {flags}"));
    assert_eq!(flags, 1023);
    mock.await?;
    // Lock while the authenticated SSH connection is live. The remote peer accepts only one connection.
    let dir = tempfile::tempdir()?;
    let mut app = App::new(dir.path().join("vault.json"));
    assert!(!app.sess.files_open);
    let v = app.vault.as_mut().unwrap();
    let mut cfg = v.config.clone();
    cfg.hosts.push(h);
    v.save(cfg, Some("example"))?;
    app.sess.conn = Some(conn);
    app.sess.host = Some(0);
    app.sess.ready = true;
    app.sess.term.output(b"retained\r\n");
    app.sess.dialog = Some(Dialog::Document(Document::Text {
        path: "/test".into(),
        editor: editor::Editor::new("unsaved".into()),
        discard: false,
    }));
    app.sess.request(Request::Data(b"during-lock".to_vec()));
    app.lock(&Context::default());
    assert!(app.vault.is_none());
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            app.pump();
            if app.sess.term.context(1000).contains("during-lock") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await?;
    let ctx = Context::default();
    theme(&ctx);
    let unlock = |app: &mut App, password: &str| {
        let mut frame = ctx.run_ui(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(900., 600.))),
                events: if password.is_empty() {
                    vec![]
                } else {
                    vec![
                        Event::Paste(password.into()),
                        Event::Key {
                            key: Key::Enter,
                            physical_key: None,
                            pressed: true,
                            repeat: false,
                            modifiers: Modifiers::NONE,
                        },
                    ]
                },
                ..Default::default()
            },
            |ui| {
                if app.vault.is_none() {
                    app.unlock_ui(ui)
                }
            },
        );
        frame.textures_delta.clear();
    };
    unlock(&mut app, "");
    unlock(&mut app, "wrong");
    assert!(app.unlock_failed && app.password.is_empty() && app.vault.is_none());
    unlock(&mut app, "example");
    assert!(!app.unlock_failed && app.password.is_empty() && app.vault.is_some());
    assert!(app.sess.ready && app.sess.term.context(1000).contains("retained"));
    assert!(
        matches!(app.sess.dialog,Some(Dialog::Document(Document::Text{ref editor,..})) if editor.contents()=="unsaved")
    );
    Ok(())
}

#[test]
fn settings_and_lock_render() -> Result<()> {
    fn collect(shape: &eframe::egui::epaint::Shape, out: &mut String) {
        match shape {
            Shape::Text(t) => out.push_str(&t.galley.job.text),
            Shape::Vec(shapes) => {
                for s in shapes {
                    collect(s, out)
                }
            }
            _ => {}
        }
    }
    let path = tempfile::tempdir()?;
    let mut app = App::new(path.path().join("config"));
    let ctx = Context::default();
    theme(&ctx);
    let render = |app: &mut App| {
        let mut labels = String::new();
        for _ in 0..4 {
            let mut output = ctx.run_ui(
                RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1320., 820.))),
                    ..Default::default()
                },
                |ui| {
                    if app.vault.is_some() {
                        app.panels(ui);
                        app.modal(ui.ctx())
                    } else {
                        app.unlock_ui(ui)
                    }
                },
            );
            labels.clear();
            for s in &output.shapes {
                collect(&s.shape, &mut labels)
            }
            output.textures_delta.clear();
        }
        labels
    };
    let home = render(&mut app);
    assert!(home.contains("主机列表") && home.contains("SSH 主机") && home.contains("本地终端"));
    for (page, expected) in [
        (Page::Display, "实时预览"),
        (Page::Theme, "Powerline"),
        (Page::Model, "模型名称"),
        (Page::Access, "完全控制"),
        (Page::Mcp, "允许直接上传和下载"),
        (Page::Security, "自动锁定"),
    ] {
        app.settings(page);
        let settings = render(&mut app);
        assert!(
            settings.contains("保存设置") && settings.contains(expected),
            "{settings}"
        );
    }
    app.vault = None;
    let locked = render(&mut app);
    assert!(
        locked.contains("解锁") && !locked.contains("主机列表") && !locked.contains("保存设置"),
        "{locked}"
    );
    Ok(())
}

fn click_execute(term: &mut Terminal, tx: &tokio::sync::mpsc::UnboundedSender<Request>) {
    fn find(s: &Shape) -> Option<Pos2> {
        match s {
            Shape::Text(t) if t.galley.job.text == "立即执行" => Some(t.pos + vec2(8., 8.)),
            Shape::Vec(v) => v.iter().find_map(find),
            _ => None,
        }
    }
    let ctx = Context::default();
    theme(&ctx);
    let mut draw = |events| {
        let mut frame = ctx.run_ui(
            RawInput {
                events,
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(900., 600.))),
                ..Default::default()
            },
            |ui| {
                term.show(ui, tx, true);
            },
        );
        frame.textures_delta.clear();
        frame.shapes.iter().find_map(|s| find(&s.shape))
    };
    draw(vec![]);
    let pos = draw(vec![]).expect("inline execution button");
    for pressed in [true, false] {
        draw(vec![
            Event::PointerMoved(pos),
            Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            },
        ]);
    }
}

#[tokio::test]
async fn openssh_user_certificate() -> Result<()> {
    use russh::keys::ssh_key::{LineEnding, certificate::Builder};
    let dir = tempfile::tempdir()?;
    let user = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519)?;
    let issuer = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519)?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_secs();
    let mut builder = Builder::new_with_random_nonce(
        &mut rand::rng(),
        user.public_key().key_data().clone(),
        now - 60,
        now + 3600,
    )?;
    builder.valid_principal("cert-user")?;
    let cert = builder.sign(&issuer)?;
    let mut h = Host::default();
    h.keyfile = dir.path().join("id_ed25519").to_string_lossy().into_owned();
    h.certificate = format!("{}-cert.pub", h.keyfile);
    std::fs::write(&h.keyfile, user.to_openssh(LineEnding::LF)?.as_bytes())?;
    std::fs::write(&h.certificate, cert.to_openssh()?)?;
    let tcp = TcpListener::bind("127.0.0.1:0").await?;
    h.user = "cert-user".into();
    h.addr = "127.0.0.1".into();
    h.port = tcp.local_addr()?.port();
    let config = server::Config {
        keys: vec![PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519)?],
        ..Default::default()
    };
    tokio::spawn(async move {
        let (socket, _) = tcp.accept().await.unwrap();
        let _ = server::run_stream(Arc::new(config), socket, Server::default())
            .await
            .unwrap()
            .await;
    });
    let mut conn = Connection::new(h);
    tokio::time::timeout(Duration::from_secs(8), async {
        while let Some(e) = conn.events.recv().await {
            match e {
                Message::Trust(_, tx) => tx.send(true).unwrap(),
                Message::Ready => return,
                Message::End(e) => panic!("{e}"),
                _ => {}
            }
        }
        panic!("no SSH session")
    })
    .await?;
    Ok(())
}

#[derive(Default, Clone)]
struct Uploads(Arc<std::sync::Mutex<Vec<String>>>);
impl Uploads {
    fn ok(id: u32) -> Status {
        Status {
            id,
            status_code: StatusCode::Ok,
            error_message: String::new(),
            language_tag: String::new(),
        }
    }
}
impl russh_sftp::server::Handler for Uploads {
    type Error = StatusCode;
    fn unimplemented(&self) -> StatusCode {
        StatusCode::OpUnsupported
    }
    async fn mkdir(
        &mut self,
        id: u32,
        path: String,
        _: FileAttributes,
    ) -> Result<Status, StatusCode> {
        self.0.lock().unwrap().push(path);
        Ok(Self::ok(id))
    }
    async fn open(
        &mut self,
        id: u32,
        path: String,
        flags: russh_sftp::protocol::OpenFlags,
        _: FileAttributes,
    ) -> Result<Handle, StatusCode> {
        assert!(flags.contains(russh_sftp::protocol::OpenFlags::EXCLUDE));
        if path.ends_with("conflict") {
            return Err(StatusCode::Failure);
        }
        Ok(Handle {
            id,
            handle: path.into(),
        })
    }
    async fn write(
        &mut self,
        id: u32,
        handle: SftpHandle,
        _: u64,
        data: Vec<u8>,
    ) -> Result<Status, StatusCode> {
        self.0.lock().unwrap().push(format!(
            "{}={}",
            String::from_utf8_lossy(handle.as_ref()),
            String::from_utf8_lossy(&data)
        ));
        Ok(Self::ok(id))
    }
    async fn close(&mut self, id: u32, _: SftpHandle) -> Result<Status, StatusCode> {
        Ok(Self::ok(id))
    }
}
#[tokio::test]
async fn sftp_transfer_reports_bytes_and_persists_complete_download() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let src = dir.path().join("payload.bin");
    let dest = dir.path().join("result.bin");
    let payload = vec![0x4b; 170_301];
    std::fs::write(&src, &payload)?;
    let (a, b) = tokio::io::duplex(65536);
    tokio::spawn(async move {
        russh_sftp::server::run(b, Files::default()).await;
    });
    // Require a server round trip between chunks so a fast loopback transfer
    // cannot coalesce all intermediate watch updates into the final value.
    let session = russh_sftp::client::SftpSession::new_with_config(
        a,
        russh_sftp::client::Config {
            max_packet_len: 32 * 1024,
            max_concurrent_reads: 1,
            max_concurrent_writes: 1,
            ..Default::default()
        },
    )
    .await?;
    let (events, mut rx) = tokio::sync::mpsc::channel(1);
    for (upload, job) in [
        (true, Job::Upload("/demo/target".into(), vec![src])),
        (
            false,
            Job::Download("/demo/target/payload.bin".into(), dest.clone()),
        ),
    ] {
        let observe = async {
            let Some(Message::Transfer(mut progress)) = rx.recv().await else {
                panic!("missing transfer")
            };
            let mut previous = 0;
            let mut intermediate = false;
            while progress.changed().await.is_ok() {
                let p = progress.borrow_and_update();
                assert_eq!(p.upload, upload);
                assert!(p.bytes >= previous && p.bytes <= payload.len() as u64);
                intermediate |= p.bytes > 0 && p.bytes < payload.len() as u64;
                previous = p.bytes;
            }
            assert!(intermediate);
            assert_eq!(progress.borrow().total, Some(payload.len() as u64));
            assert_eq!(progress.borrow().bytes, payload.len() as u64);
        };
        let ((), result) = tokio::join!(biased; observe, files::run(Some(&session), job, &events));
        assert!(matches!(result?, Change::Done(_)));
    }
    assert_eq!(std::fs::read(dest)?, payload);
    Ok(())
}

#[tokio::test]
async fn mixed_folder_upload() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().join("project");
    let single = dir.path().join("log.txt");
    let conflict = dir.path().join("conflict");
    std::fs::create_dir_all(root.join("empty"))?;
    std::fs::write(root.join("README"), "ok")?;
    std::fs::write(&single, "log")?;
    std::fs::write(&conflict, "old")?;
    let (a, b) = tokio::io::duplex(65536);
    let server = Uploads::default();
    let records = server.0.clone();
    tokio::spawn(async move {
        russh_sftp::server::run(b, server).await;
    });
    let session = russh_sftp::client::SftpSession::new(a).await?;
    let (events, mut rx) = tokio::sync::mpsc::channel(1);
    let result = files::run(
        Some(&session),
        Job::Upload("/remote".into(), vec![conflict, root, single]),
        &events,
    )
    .await?;
    assert!(matches!(result,Change::Partial(s) if s.contains("2 项") && s.contains("1 项未完成")));
    let Some(Message::Transfer(progress)) = rx.recv().await else {
        panic!("missing upload progress")
    };
    assert_eq!(progress.borrow().bytes, 5);
    assert_eq!(progress.borrow().total, Some(8));
    assert!(progress.has_changed().is_err());
    let mut received = records.lock().unwrap().clone();
    received.sort();
    assert_eq!(
        received,
        [
            "/remote/log.txt=log",
            "/remote/project",
            "/remote/project/README=ok",
            "/remote/project/empty"
        ]
    );
    Ok(())
}

#[test]
fn trust_only_after_explicit_click() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let mut app = App::new(temp.path().join("test.json"));
    let mut h = Host::default();
    h.name = "开发环境".into();
    h.user = "dev".into();
    h.addr = "192.0.2.14".into();
    h.port = 22;
    app.vault.as_mut().unwrap().config.hosts.push(h);
    app.sess.host = Some(0);
    let ctx = Context::default();
    theme(&ctx);
    let fp = "SHA256:Yw5GdGfoSYGdOei8Z5gQp2p8McA3FnKjIUdE9TzVD2Q";
    let click = |app: &mut App, name: &str| click_modal(&ctx, app, name);
    let (reply, mut result) = oneshot::channel();
    app.sess.dialog = Some(Dialog::Trust(fp.into(), reply));
    let out = click(&mut app, "复制指纹");
    assert!(
        out.platform_output
            .commands
            .iter()
            .any(|c| matches!(c,OutputCommand::CopyText(s) if s==fp))
    );
    assert!(matches!(
        result.try_recv(),
        Err(oneshot::error::TryRecvError::Empty)
    ));
    click(&mut app, "取消连接");
    assert!(!result.try_recv()?);
    assert!(
        app.sess.dialog.is_none() && app.vault.as_ref().unwrap().config.hosts[0].pin.is_empty()
    );
    let (reply, mut result) = oneshot::channel();
    app.sess.dialog = Some(Dialog::Trust(fp.into(), reply));
    click(&mut app, "信任并连接");
    assert!(result.try_recv()?);
    assert_eq!(
        Vault::load(&app.store, None)?.unwrap().config.hosts[0].pin,
        fp
    );
    // Another handshake queued before this tab saved the fingerprint.
    for (other, trusted) in [(fp, true), ("SHA256:different", false)] {
        let (reply, mut result) = oneshot::channel();
        app.sess.dialog = Some(Dialog::Trust(other.into(), reply));
        draw_modal(&ctx, &mut app, vec![]);
        assert_eq!(result.try_recv()?, trusted);
        assert_eq!(app.vault.as_ref().unwrap().config.hosts[0].pin, fp);
    }
    Ok(())
}
fn draw_modal(ctx: &Context, app: &mut App, events: Vec<Event>) -> FullOutput {
    let mut f = ctx.run_ui(
        RawInput {
            events,
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(990., 660.))),
            ..Default::default()
        },
        |ui| app.modal(ui.ctx()),
    );
    f.textures_delta.clear();
    f
}
fn click_modal(ctx: &Context, app: &mut App, name: &str) -> FullOutput {
    for _ in 0..3 {
        draw_modal(ctx, app, vec![]);
    }
    let frame = draw_modal(ctx, app, vec![]);
    let pos = frame
        .shapes
        .iter()
        .find_map(|shape| match &shape.shape {
            Shape::Text(t) if t.galley.job.text == name => Some(t.pos + vec2(6., 7.)),
            _ => None,
        })
        .expect("visible action");
    let pointer = |pressed| {
        vec![
            Event::PointerMoved(pos),
            Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            },
        ]
    };
    draw_modal(ctx, app, pointer(true));
    draw_modal(ctx, app, pointer(false))
}
#[test]
fn editor_protects_unsaved_changes_at_minimum_size() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut app = App::new(dir.path().join("vault.json"));
    let ctx = Context::default();
    theme(&ctx);
    let path = "/home/dev/config.toml";
    app.sess.dialog = Some(Dialog::Document(Document::Text {
        path: path.into(),
        editor: {
            let mut e = editor::Editor::new("old".into());
            *e.page() = format!("{}\n{}", "abc".repeat(500), "第二行\n".repeat(200));
            e
        },
        discard: false,
    }));
    let copy = click_modal(&ctx, &mut app, "复制路径");
    assert!(
        copy.platform_output
            .commands
            .iter()
            .any(|cmd| matches!(cmd,OutputCommand::CopyText(p) if p==path))
    );
    click_modal(&ctx, &mut app, "取消");
    assert!(matches!(
        app.sess.dialog,
        Some(Dialog::Document(Document::Text { discard: true, .. }))
    ));
    click_modal(&ctx, &mut app, "继续编辑");
    app.sess.ready = true;
    let key = Event::Key {
        key: Key::S,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: Modifiers::COMMAND,
    };
    draw_modal(&ctx, &mut app, vec![key]);
    assert!(app.sess.working && app.sess.dialog.is_some());
    app.sess.working = false;
    app.sess.warn("远端文件已变化");
    click_modal(&ctx, &mut app, "取消");
    click_modal(&ctx, &mut app, "放弃修改");
    assert!(app.sess.dialog.is_none());
    Ok(())
}
#[tokio::test]
async fn fenced_powershell_reply_renders_one_inline_action() -> Result<()> {
    let cmd = "Get-CimInstance Win32_OperatingSystem | Select-Object @{n='Total(GB)';e={[math]::Round($_.TotalVisibleMemorySize/1MB,2)}}; Get-Process | Sort-Object WS -Descending | Select-Object -First 15 Name, Id | Format-Table -AutoSize";
    let description = "读取物理内存总量，按工作集列出前 15 个进程。";
    let object = serde_json::json!({"markdown":description, "command":cmd});
    let content = format!("```json\n{object}\n```");
    let server = TcpListener::bind("127.0.0.1:0").await?;
    let mut m = Model::default();
    m.url = format!("http://{}/v1", server.local_addr()?);
    m.name = "test".into();
    let mock = tokio::spawn(async move {
        let (mut socket, _) = server.accept().await.unwrap();
        let mut buf = [0; 4096];
        let mut request = Vec::new();
        loop {
            let n = socket.read(&mut buf).await.unwrap();
            assert_ne!(n, 0);
            request.extend_from_slice(&buf[..n]);
            if let Some(j) = request.windows(4).position(|s| s == b"\r\n\r\n")
                && serde_json::from_slice::<serde_json::Value>(&request[j + 4..]).is_ok()
            {
                break;
            }
        }
        let response =
            serde_json::json!({"choices":[{"message":{"content":content},"finish_reason":"stop"}]});
        socket
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",
                    response.to_string().len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
    });
    let (events, mut rx) = tokio::sync::mpsc::channel(8);
    let task = tokio::spawn(async move {
        remote::chat(
            &events,
            m,
            "分析一下内存占用情况".into(),
            String::new(),
            String::new(),
        )
        .await
    });
    let Some(Message::Proposal(proposal, auto, reply)) =
        tokio::time::timeout(Duration::from_secs(10), rx.recv()).await?
    else {
        panic!("expected a command card, not a raw JSON answer");
    };
    assert!(!auto);
    assert_eq!(proposal.markdown, description);
    assert_eq!(proposal.command, cmd);
    let (tx, mut requests) = tokio::sync::mpsc::unbounded_channel();
    let mut term = Terminal::default();
    term.output(b"PS C:\\Users\\demo> ");
    term.begin_question("分析一下内存占用情况");
    term.propose(proposal, auto, reply);
    assert!(term.awaiting() && requests.try_recv().is_err());
    let text = term.context(8192);
    assert!(text.contains(description) && !text.contains("\"markdown\""));
    click_execute(&mut term, &tx);
    let commands: Vec<_> = std::iter::from_fn(|| requests.try_recv().ok())
        .filter_map(|r| {
            if let Request::Data(b) = r {
                Some(b)
            } else {
                None
            }
        })
        .collect();
    assert_eq!(commands, [format!("{cmd}\r").into_bytes()]);
    term.stop();
    task.await??;
    mock.await?;
    Ok(())
}

#[tokio::test]
async fn streaming_reply_is_visible_before_http_finishes() -> Result<()> {
    let server = TcpListener::bind("127.0.0.1:0").await?;
    let mut m = Model::default();
    m.url = format!("http://{}/v1", server.local_addr()?);
    m.name = "test".into();
    let (resume, wait) = oneshot::channel();
    let mock = tokio::spawn(async move {
        let (mut socket, _) = server.accept().await.unwrap();
        let mut request = Vec::new();
        while !request.windows(13).any(|s| s == br#""stream":true"#) {
            let mut buf = [0; 4096];
            let n = socket.read(&mut buf).await.unwrap();
            assert_ne!(n, 0);
            request.extend_from_slice(&buf[..n]);
        }
        socket.write_all("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\ndata: {\"choices\":[{\"delta\":{\"content\":\"**第一段\"}}]}\n\n".as_bytes()).await.unwrap();
        wait.await.unwrap();
        socket.write_all("data: {\"choices\":[{\"delta\":{\"content\":\"完成**\"},\"finish_reason\":\"stop\"}]}\r\n\r\ndata: [DONE]\r\n\r\n".as_bytes()).await.unwrap();
    });
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    let task = tokio::spawn(async move {
        remote::chat(&tx, m, "test".into(), String::new(), String::new()).await
    });
    let mut t = Terminal::default();
    t.output(b"dev@host:~$ ");
    t.begin_question("提问");
    assert!(t.context(4096).contains("提问"));
    let Some(Message::Delta(first)) =
        tokio::time::timeout(Duration::from_secs(10), rx.recv()).await?
    else {
        panic!("missing first delta")
    };
    t.append_answer(&first);
    assert!(t.busy && t.context(4096).contains("**第一段") && !task.is_finished());
    resume.send(()).unwrap();
    let Some(Message::Delta(second)) = rx.recv().await else {
        panic!("missing second delta")
    };
    t.append_answer(&second);
    t.answer(&task.await??);
    mock.await?;
    let result = t.context(4096);
    assert_eq!(result.matches("提问").count(), 1);
    assert_eq!(result.matches("**第一段完成**").count(), 1);
    Ok(())
}

#[tokio::test]
async fn model_retries_rejected_limits_and_preserves_long_answers() -> Result<()> {
    let server = TcpListener::bind("127.0.0.1:0").await?;
    let mut m = Model::default();
    m.url = format!("http://{}/v1", server.local_addr()?);
    m.name = "custom".into();
    m.output_tokens = Some(8192);
    let mock = tokio::spawn(async move {
        let mut previous = 0;
        for i in 0..4 {
            let (mut stream, _) = server.accept().await.unwrap();
            let mut buf = Vec::new();
            let body = loop {
                let mut block = [0; 4096];
                let n = stream.read(&mut block).await.unwrap();
                assert_ne!(n, 0);
                buf.extend_from_slice(&block[..n]);
                if let Some(j) = buf.windows(4).position(|s| s == b"\r\n\r\n")
                    && let Ok(body) = serde_json::from_slice::<serde_json::Value>(&buf[j + 4..])
                {
                    break body;
                }
            };
            let len = body["messages"][1]["content"].as_str().unwrap().len();
            assert_eq!(body.get("stream").is_some(), i == 0);
            let (status, reply) = match i {
                0 => ("400 Bad Request", "stream not supported".into()),
                1 => {
                    assert_eq!(body["max_tokens"], 8192);
                    (
                        "400 Bad Request",
                        "unsupported parameter max_tokens".to_string(),
                    )
                }
                2 => {
                    assert_eq!(body["max_completion_tokens"], 8192);
                    previous = len;
                    ("400 Bad Request", "context_length_exceeded".to_string())
                }
                _ => {
                    assert!(len < previous);
                    assert_eq!(body["max_completion_tokens"], 8192);
                    ("200 OK",serde_json::json!({"choices":[{"message":{"content":"abcde ".repeat(6000)}}]}).to_string())
                }
            };
            stream.write_all(format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",reply.len()).as_bytes()).await.unwrap();
        }
    });
    let mut b = ai::Budget::new(&m)?;
    let (tx, _rx) = tokio::sync::mpsc::channel(8);
    let text = ai::ask(&m, &mut b, &"hello world ".repeat(300), &tx).await?;
    mock.await?;
    assert_eq!(text.len(), 36000);
    Ok(())
}

#[tokio::test]
async fn context_menus_target_one_ssh_tab_even_when_the_host_is_shared() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let mut app = App::new(temp.path().join("test.json"));
    let tcp = TcpListener::bind("127.0.0.1:0").await?;
    let key = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519)?;
    let mut h = Host::default();
    h.name = "a long host name that will not fit inside the tab".into();
    h.addr = "127.0.0.1".into();
    h.user = "tester".into();
    h.password = "dummy".into();
    h.port = tcp.local_addr()?.port();
    h.pin = key
        .public_key()
        .fingerprint(russh::keys::HashAlg::Sha256)
        .to_string();
    app.vault.as_mut().unwrap().config.hosts.push(h);
    let config = Arc::new(server::Config {
        keys: vec![key],
        ..Default::default()
    });
    tokio::spawn(async move {
        for _ in 0..3 {
            let (socket, _) = tcp.accept().await.unwrap();
            let config = config.clone();
            tokio::spawn(async move {
                let _ = server::run_stream(config, socket, Server::default())
                    .await
                    .unwrap()
                    .await;
            });
        }
    });
    async fn wait_ready(app: &mut App) -> Result<()> {
        tokio::time::timeout(Duration::from_secs(10), async {
            while !app.sessions().all(|s| s.ready) {
                app.pump();
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await?;
        Ok(())
    }
    let ctx = Context::default();
    theme(&ctx);
    let draw = |app: &mut App, events| {
        let mut out = ctx.run_ui(
            RawInput {
                events,
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1320., 820.))),
                ..Default::default()
            },
            |ui| app.panels(ui),
        );
        out.textures_delta.clear();
        out
    };
    let click = |app: &mut App, pos, button| {
        for pressed in [true, false] {
            draw(
                app,
                vec![
                    Event::PointerMoved(pos),
                    Event::PointerButton {
                        pos,
                        button,
                        pressed,
                        modifiers: Modifiers::NONE,
                    },
                ],
            );
        }
    };
    let choose = |app: &mut App, pos, label: &str| {
        for _ in 0..3 {
            draw(app, vec![]);
        }
        click(app, pos, PointerButton::Secondary);
        for _ in 0..3 {
            draw(app, vec![]);
        }
        let menu = draw(app, vec![]);
        let target = menu
            .shapes
            .iter()
            .find_map(|s| match &s.shape {
                Shape::Text(t) if t.galley.job.text == label => Some(t.pos + vec2(7., 7.)),
                _ => None,
            })
            .unwrap_or_else(|| panic!("missing menu item {label}"));
        click(app, target, PointerButton::Primary);
    };
    choose(&mut app, pos2(60., 124.), "在新标签页中打开");
    let overlay = |out: &FullOutput| {
        out.shapes.iter().find_map(|s| match &s.shape {
            Shape::Text(t) if t.galley.job.text.starts_with("正在连接 ") => {
                Some(t.pos + t.galley.size() * 0.5)
            }
            _ => None,
        })
    };
    let connecting = draw(&mut app, vec![]);
    let center = overlay(&connecting).expect("terminal connection overlay");
    assert!(
        (center.x - 777.).abs() < 40. && (center.y - 410.).abs() < 40.,
        "{center:?}"
    );
    let viewport = app.sess.term.viewport;
    wait_ready(&mut app).await?;
    assert!(overlay(&draw(&mut app, vec![])).is_none());
    assert_eq!(viewport, app.sess.term.viewport);
    let first = app.sess.conn.as_ref().unwrap().send.clone();
    app.sess.term.line = "original draft".into();
    app.sess.term.begin_question("question");
    app.sess.term.answer("original reply");
    let tab = pos2(285., 23.);
    choose(&mut app, tab, "复制标签页");
    assert_eq!(app.sess.tab, 2);
    assert_eq!(app.sess.host, Some(0));
    assert_eq!(app.sess.instance, 2);
    assert!(
        app.sess.term.line.is_empty() && !app.sess.term.context(2048).contains("original reply")
    );
    wait_ready(&mut app).await?;
    let second = app.sess.conn.as_ref().unwrap().send.clone();
    assert!(!first.same_channel(&second) && !first.is_closed());
    let frame = draw(&mut app, vec![]);
    assert!(
        frame
            .shapes
            .iter()
            .any(|s| matches!(&s.shape, Shape::Text(t) if t.galley.job.text == "#2"))
    );
    click(&mut app, tab, PointerButton::Primary);
    assert_eq!(app.sess.tab, 1);
    click(&mut app, pos2(443., 23.), PointerButton::Primary);
    assert_eq!(app.sess.tab, 2);
    choose(&mut app, tab, "重新连接");
    assert_eq!(app.sess.tab, 2);
    wait_ready(&mut app).await?;
    let original = app.session_mut(1).unwrap();
    assert!(original.term.context(4096).contains("original reply"));
    assert_eq!(original.term.line, "original draft");
    assert!(!first.same_channel(&original.conn.as_ref().unwrap().send));
    assert!(second.same_channel(&app.sess.conn.as_ref().unwrap().send));
    choose(&mut app, tab, "断开连接");
    assert!(app.session(1).unwrap().conn.is_none() && app.sess.ready);
    choose(&mut app, pos2(60., 124.), "删除主机");
    assert!(app.sess.dialog.is_none());
    app.connect(0);
    assert_eq!(app.sess.tab, 2);
    choose(&mut app, tab, "关闭标签页");
    assert!(matches!(app.sess.dialog, Some(Dialog::CloseTab(1))));
    click_modal(&ctx, &mut app, "关闭标签");
    assert!(app.background.is_empty() && app.sess.tab == 2 && !second.is_closed());
    Ok(())
}

#[tokio::test]
async fn simultaneous_tabs_keep_ssh_and_sftp_isolated() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let mut app = App::new(temp.path().join("test.json"));
    for name in ["one", "two"] {
        let tcp = TcpListener::bind("127.0.0.1:0").await?;
        let mut h = Host::default();
        h.name = name.into();
        h.addr = "127.0.0.1".into();
        h.user = "tester".into();
        h.password = "dummy".into();
        h.port = tcp.local_addr()?.port();
        app.vault.as_mut().unwrap().config.hosts.push(h);
        let config = server::Config {
            keys: vec![PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519)?],
            ..Default::default()
        };
        tokio::spawn(async move {
            let (socket, _) = tcp.accept().await.unwrap();
            let _ = server::run_stream(Arc::new(config), socket, Server::default())
                .await
                .unwrap()
                .await;
        });
    }
    app.connect(0);
    app.connect(1);
    let first = app.session(1).unwrap().conn.as_ref().unwrap().send.clone();
    tokio::time::timeout(Duration::from_secs(12), async {
        loop {
            app.pump();
            for s in std::iter::once(&mut app.sess).chain(&mut app.background) {
                if let Some(Dialog::Trust(_, reply)) = s.waiting.pop_front() {
                    reply.send(true).unwrap();
                }
            }
            if app.sessions().all(|s| s.ready) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        for (id, name) in [(0, "alpha"), (1, "beta")] {
            app.connect(id);
            app.sess.term.line = format!("draft-{name}");
            app.sess.request(Request::Data(
                format!("output-{name}\r\ntest@demo:/demo/{name}$ ").into_bytes(),
            ));
        }
        assert_eq!(app.background.len(), 1);
        loop {
            app.pump();
            if app
                .sessions()
                .all(|s| s.term.directory().is_some_and(|p| p.starts_with("/demo/")))
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        app.sess.set_files_open(true);
        app.background[0].set_files_open(true);
        loop {
            app.pump();
            if app.sess.files.is_some()
                && app.background[0].files.is_some()
                && app.sess.term.context(2048).contains("output-beta")
                && app.background[0]
                    .term
                    .context(2048)
                    .contains("output-alpha")
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await?;
    app.sess.set_files_open(false);
    assert!(!app.sess.files_open && app.sess.ready);
    assert_eq!(app.sess.path, "/demo/beta");
    assert!(!app.sess.term.context(2048).contains("output-alpha"));
    let ctx = Context::default();
    theme(&ctx);
    let click_tab = |app: &mut App, x| {
        let pos = pos2(x, 24.);
        for pass in 0..4 {
            let events = if pass < 2 {
                vec![]
            } else {
                vec![
                    Event::PointerMoved(pos),
                    Event::PointerButton {
                        pos,
                        button: PointerButton::Primary,
                        pressed: pass == 2,
                        modifiers: Modifiers::NONE,
                    },
                ]
            };
            let mut out = ctx.run_ui(
                RawInput {
                    events,
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1320., 820.))),
                    ..Default::default()
                },
                |ui| app.panels(ui),
            );
            out.textures_delta.clear();
        }
    };
    click_tab(&mut app, 280.);
    assert!(app.sess.files_open && app.sess.ready);
    assert!(first.same_channel(&app.sess.conn.as_ref().unwrap().send));
    assert_eq!(app.sess.path, "/demo/alpha");
    assert_eq!(app.sess.term.line, "draft-alpha");
    assert!(!app.sess.term.context(2048).contains("output-beta"));
    click_tab(&mut app, 551.);
    assert!(matches!(app.sess.dialog, Some(Dialog::CloseTab(2))));
    click_modal(&ctx, &mut app, "关闭标签");
    assert!(app.background.is_empty() && app.sess.ready && !first.is_closed());
    app.close_tab(1);
    assert!(app.sess.host.is_none());
    Ok(())
}
