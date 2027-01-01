use super::*;

#[tokio::test]
async fn local_interactive_session() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let mut app = App::new(temp.path().join("test.json"));
    let vault = app.vault.take();
    app.start_local();
    assert!(!app.sess.has_tab());
    app.vault = vault;
    app.start_local();
    app.start_local();
    assert!(app.sess.local.is_some() && app.background.is_empty());
    async fn wait(app: &mut App, check: impl Fn(&mut Session) -> bool) {
        let until = Instant::now() + Duration::from_secs(18);
        loop {
            app.pump();
            if check(&mut app.sess) {
                break;
            }
            assert!(
                app.sess.conn.is_some() && Instant::now() < until,
                "local terminal stopped or timed out: {:?} / {:?}",
                app.sess.notices,
                app.sess.term.context(320)
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
    wait(&mut app, |s| s.ready && !s.term.direct()).await;
    let shell = app.sess.local.clone().unwrap();
    app.sess.term.set_dimensions(32, 115);
    app.sess.request(Request::Resize(115, 32));
    let (cmd, expected) = if shell.starts_with("PowerShell") || shell == "Windows PowerShell" {
        (
            "Write-Output ('LocalTest-' + $PSVersionTable.PSVersion.Major)",
            if shell == "PowerShell 7" {
                "LocalTest-7"
            } else {
                "LocalTest-5"
            },
        )
    } else if cfg!(windows) {
        ("echo LocalTest-%OS%", "LocalTest-Windows_NT")
    } else {
        ("echo LocalTest-'unix'", "LocalTest-unix")
    };
    app.sess.term.line = cmd.into();
    app.action(Action::Submit(Route::Shell));
    wait(&mut app, |s| {
        !s.term.direct() && s.term.context(4096).contains(expected)
    })
    .await;
    eprintln!("Local terminal verified: {shell}, {expected}");
    if cfg!(windows) && shell != "CMD" {
        app.sess.term.line = "Set-Location -LiteralPath $env:SystemRoot".into();
        app.action(Action::Submit(Route::Shell));
        let root = std::env::var("SystemRoot")?;
        wait(&mut app, |s| {
            !s.term.direct()
                && s.term
                    .directory()
                    .is_some_and(|d| d.eq_ignore_ascii_case(&root))
        })
        .await;
    }
    let id = app.sess.tab;
    app.background.push(Session {
        host: Some(0),
        tab: 99,
        files_open: true,
        path: "/srv/remote".into(),
        ..Default::default()
    });
    app.select(99);
    assert!(app.sess.local.is_none() && app.sess.files_open);
    app.select(id);
    assert!(app.sess.ready && !app.sess.files_open);
    assert_eq!(app.session(99).unwrap().path, "/srv/remote");
    app.close_tab(99);
    app.open_tab(None);
    assert_eq!(app.sess.instance, 2);
    let new = app.sess.tab;
    wait(&mut app, |s| s.ready && !s.term.direct()).await;
    assert!(!app.sess.term.context(4096).contains(expected));
    app.select(id);
    assert!(app.sess.term.context(4096).contains(expected));
    app.close_tab(new);
    assert!(app.background.is_empty());
    if cfg!(windows) && shell != "CMD" {
        app.sess.term.options.style = crate::prompt::Style::Powerline;
        app.sess.term.begin_question("test");
        app.sess.term.answer("reply");
        app.sess.term.line = "Get-Location".into();
        app.action(Action::Submit(Route::Shell));
        wait(&mut app, |s| {
            !s.term.direct() && s.term.context(4096).contains("----")
        })
        .await;
        let output = app.sess.term.context(4096);
        let live = output.rsplit_once("reply\n").unwrap().1;
        assert!(
            live.contains("> Get-Location")
                && !live.contains("\n\n\n")
                && !live.contains("Git pull"),
            "{live:?}"
        );
        for clear in ["clear", "cls", "Clear-Host"] {
            app.sess.term.line = clear.into();
            app.action(Action::Submit(Route::Shell));
            wait(&mut app, |s| !s.term.direct()).await;
            let result = app.sess.term.context(8192);
            assert_eq!(result.lines().count(), 1, "{result:?}");
            assert!(!result.contains(clear), "{result:?}");
            app.sess.term.line = "Write-Output ('after-' + 'clear')".into();
            app.action(Action::Submit(Route::Shell));
            wait(&mut app, |s| {
                !s.term.direct() && s.term.context(4096).contains("after-clear")
            })
            .await;
        }
    }
    app.sess.term.line = "exit".into();
    app.action(Action::Submit(Route::Shell));
    wait(&mut app, |s| s.conn.is_none()).await;
    assert!(!app.sess.has_tab() && app.sess.notices.is_empty());
    app.start_local();
    assert!(!app.sess.has_tab());
    Ok(())
}

#[tokio::test]
async fn local_resource_samples() -> anyhow::Result<()> {
    let mut rx = local_stats::monitor().unwrap();
    for _ in 0..2 {
        tokio::time::timeout(Duration::from_secs(12), rx.changed()).await??;
        let s = rx.borrow_and_update().unwrap();
        eprintln!(
            "CPU {:.1}% RAM {:.1}% disk {:?} GPU {:?} RX {} TX {}",
            s.cpu, s.ram, s.disk, s.gpu, s.rx, s.tx
        );
        assert!((0. ..=100.).contains(&s.cpu));
        assert!(s.ram > 0. && s.ram <= 100.);
        assert!(s.gpu.is_none_or(|v| (0. ..=100.).contains(&v)));
        assert!(s.disk.is_none_or(|v| (0. ..=100.).contains(&v)));
    }
    Ok(())
}
