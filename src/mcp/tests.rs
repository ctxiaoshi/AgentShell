use super::*;
use crate::{Host, Session, terminal::Terminal};
use russh::{
    keys::{Algorithm, HashAlg, PrivateKey},
    server,
};
use tokio::net::TcpListener;

async fn request(
    app: &mut App,
    ctx: &egui::Context,
    client: &reqwest::Client,
    msg: Value,
) -> Result<Value> {
    let cfg = &app.vault.as_ref().unwrap().config.mcp;
    let response = client
        .post(cfg.url())
        .bearer_auth(&cfg.token)
        .json(&msg)
        .send();
    tokio::pin!(response);
    loop {
        tokio::select! {
            r=&mut response=>{
                let r=r?.error_for_status()?;
                if r.status()==202 {return Ok(Value::Null);}
                return Ok(r.json().await?)
            }
            _=tokio::time::sleep(Duration::from_millis(5))=>{
                app.pump();
                app.mcp_tick(ctx);
            }
        }
    }
}
fn tool(name: &str, args: Value) -> Value {
    json!({"jsonrpc":"2.0","id":"a","method":"tools/call","params":{"name":name,"arguments":args}})
}

#[tokio::test]
async fn mcp_http_and_background_sftp() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let mut app = App::new(temp.path().join("vault.json"));
    let ctx = egui::Context::default();
    app.mcp_tick(&ctx);
    assert!(!app.mcp.running());
    let tcp = TcpListener::bind("127.0.0.1:0").await?;
    let key = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519)?;
    let mut host = Host::default();
    host.name = "test".into();
    host.addr = "127.0.0.1".into();
    host.port = tcp.local_addr()?.port();
    host.user = "tester".into();
    host.password = "dummy".into();
    host.pin = key.public_key().fingerprint(HashAlg::Sha256).to_string();
    tokio::spawn(async move {
        let config = server::Config {
            keys: vec![key],
            ..Default::default()
        };
        let (socket, _) = tcp.accept().await.unwrap();
        let _ = server::run_stream(
            std::sync::Arc::new(config),
            socket,
            crate::loopback::Server::default(),
        )
        .await
        .unwrap()
        .await;
    });
    let v = app.vault.as_mut().unwrap();
    v.config.hosts.push(host);
    let cfg = &mut v.config.mcp;
    cfg.port = TcpListener::bind("127.0.0.1:0").await?.local_addr()?.port();
    cfg.enabled = true;
    cfg.rotate();
    let url = cfg.url();
    let token = cfg.token.clone();
    v.save(v.config.clone(), Some("test-only"))?;
    app.mcp_tick(&ctx);
    assert!(app.mcp.running(), "{}", app.mcp.error);
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(15))
        .build()?;
    let list = json!({"jsonrpc":"2.0","id":1,"method":"tools/list"});
    assert_eq!(client.post(&url).json(&list).send().await?.status(), 401);
    assert_eq!(
        client
            .post(&url)
            .bearer_auth(&token)
            .header("Origin", "https://example.org")
            .json(&list)
            .send()
            .await?
            .status(),
        403
    );
    assert_eq!(
        client.get(&url).bearer_auth(&token).send().await?.status(),
        405
    );
    let init=request(&mut app,&ctx,&client,json!({"jsonrpc":"2.0","method":"initialize","id":0,"params":{"protocolVersion":"2025-11-25"}})).await?;
    assert_eq!(init["result"]["protocolVersion"], "2025-11-25");
    let ready = request(
        &mut app,
        &ctx,
        &client,
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
    )
    .await?;
    assert!(ready.is_null());
    let tools = request(&mut app, &ctx, &client, list.clone()).await?;
    assert_eq!(tools["result"]["tools"].as_array().unwrap().len(), 5);
    let denied = request(&mut app, &ctx, &client, tool("upload_file", json!({}))).await?;
    assert_eq!(denied["error"]["code"], -32602);
    let hosts = request(&mut app, &ctx, &client, tool("list_hosts", json!({}))).await?;
    assert!(
        hosts.to_string().contains("tester")
            && !hosts.to_string().contains("dummy")
            && !hosts.to_string().contains("SHA256")
    );
    app.connect(0);
    tokio::time::timeout(Duration::from_secs(12), async {
        loop {
            app.pump();
            if app.sess.ready && app.sess.term.directory().is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await?;
    app.sess
        .term
        .output(b"echo hello\r\nhello\r\ntest@demo:/demo/target$ ");
    app.sess.term.line = "unsent".into();
    app.sess.path = "/manual".into();
    let previous = std::mem::replace(
        &mut app.sess,
        Session {
            host: Some(0),
            tab: 2,
            instance: 2,
            ..Default::default()
        },
    );
    app.background.push(previous);
    let tabs = request(&mut app, &ctx, &client, tool("list_tabs", json!({}))).await?;
    assert_eq!(
        tabs["result"]["structuredContent"]["tabs"][0]["active"],
        false
    );
    let read = request(
        &mut app,
        &ctx,
        &client,
        tool("get_terminal", json!({"tab_id":1})),
    )
    .await?;
    let text = read["result"]["structuredContent"]["text"]
        .as_str()
        .unwrap();
    assert!(text.contains("hello") && !text.contains("unsent"));
    let invalid = request(
        &mut app,
        &ctx,
        &client,
        tool("get_terminal", json!({"tab_id":0})),
    )
    .await?;
    assert_eq!(invalid["error"]["code"], -32602);
    let missing = request(
        &mut app,
        &ctx,
        &client,
        tool("get_terminal", json!({"tab_id":101})),
    )
    .await?;
    assert_eq!(missing["result"]["isError"], true);
    let screen = request(
        &mut app,
        &ctx,
        &client,
        tool("screenshot_terminal", json!({"tab_id":1})),
    )
    .await?;
    let item = &screen["result"]["content"][0];
    assert_eq!(item["mimeType"], "image/png", "{screen}");
    let bytes = STANDARD.decode(item["data"].as_str().unwrap())?;
    assert!(bytes.starts_with(b"\x89PNG"));
    let dir = request(
        &mut app,
        &ctx,
        &client,
        tool("list_files", json!({"tab_id":1,"path":"/demo/other"})),
    )
    .await?;
    assert_eq!(
        dir["result"]["structuredContent"]["path"], "/demo/other",
        "{dir}"
    );
    assert_eq!(
        dir["result"]["structuredContent"]["entries"][0]["name"],
        "README.md"
    );
    let dir = request(
        &mut app,
        &ctx,
        &client,
        tool("list_files", json!({"tab_id":1})),
    )
    .await?;
    assert_eq!(dir["result"]["structuredContent"]["path"], "/demo/target");
    app.vault.as_mut().unwrap().config.mcp.transfers = true;
    app.mcp_tick(&ctx);
    tokio::time::timeout(Duration::from_secs(6), async {
        while !app.mcp.running() {
            tokio::time::sleep(Duration::from_millis(25)).await;
            app.mcp_tick(&ctx);
        }
    })
    .await?;
    let tools = request(&mut app, &ctx, &client, list.clone()).await?;
    assert_eq!(tools["result"]["tools"].as_array().unwrap().len(), 7);
    let src = temp.path().join("payload.bin");
    let dest = temp.path().join("download.bin");
    std::fs::write(&src, b"binary\0payload")?;
    let up = tool(
        "upload_file",
        json!({"tab_id":1,"local_path":src,"remote_dir":"/demo/target"}),
    );
    let down = tool(
        "download_file",
        json!({"tab_id":1,"local_path":dest,"remote_path":"/demo/target/payload.bin"}),
    );
    let sent = request(&mut app, &ctx, &client, up.clone()).await?;
    assert_eq!(
        sent["result"]["structuredContent"]["uploaded"], "/demo/target/payload.bin",
        "{sent}"
    );
    let got = request(&mut app, &ctx, &client, down.clone()).await?;
    assert!(
        got["result"]["structuredContent"]["downloaded"].is_string(),
        "{got}"
    );
    assert_eq!(std::fs::read(&dest)?, b"binary\0payload");
    for repeat in [up, down] {
        let conflict = request(&mut app, &ctx, &client, repeat).await?;
        assert_eq!(conflict["result"]["isError"], true);
    }
    assert_eq!(app.sess.tab, 2);
    assert_eq!(app.background[0].path, "/manual");
    assert_eq!(app.background[0].term.line, "unsent");
    app.lock(&ctx);
    assert!(!app.mcp.running() && app.background[0].ready);
    tokio::task::yield_now().await;
    assert!(
        client
            .post(&url)
            .bearer_auth(token)
            .json(&list)
            .send()
            .await
            .is_err()
    );
    Ok(())
}

#[test]
fn terminal_png_includes_output_without_draft() -> Result<()> {
    let mut term = Terminal::default();
    term.viewport = egui::vec2(760., 360.);
    term.options.style = crate::prompt::Style::Powerline;
    term.output(b"test@demo:~/project$ ");
    term.begin_question("explain this");
    term.answer("**AgentShell**\n\nCheck the output with \x60git status\x60.");
    term.output(b"ls\r\n\x1b[32mmain.rs\x1b[0m    README.md\r\ntest@demo:~/project$ ");
    let png = render::png(term.snapshot())?;
    let mut reader = png::Decoder::new(std::io::Cursor::new(&png)).read_info()?;
    let mut data = vec![0; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut data)?;
    assert_eq!((info.width, info.height), (760, 360));
    assert!(data.chunks_exact(3).filter(|p| p[1] > 150).count() > 300);
    term.line = "secret draft".into();
    assert!(render::png(term.snapshot())? == png);
    Ok(())
}
