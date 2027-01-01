use crate::editor::{Editor, TEXT_LIMIT};
use aes_gcm::aead::{OsRng, rand_core::RngCore};
use anyhow::{Context, Result, ensure};
use russh_sftp::protocol::FileAttributes;
use russh_sftp::{client::SftpSession as Sftp, protocol::OpenFlags as Flags};
use std::{
    fmt::Write,
    io::{Cursor, Read},
    path::PathBuf,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use walkdir::WalkDir;

#[derive(Clone)]
pub struct Entry {
    pub name: String,
    pub dir: bool,
    pub size: u64,
    pub link: bool,
}
pub struct Listing {
    pub path: String,
    pub entries: Vec<Entry>,
}
pub enum Document {
    Text {
        path: String,
        editor: Editor,
        discard: bool,
    },
    Archive {
        path: String,
        entries: Vec<Entry>,
        truncated: bool,
    },
}
pub enum Job {
    List(String, bool),
    Open(String),
    Save(String, std::sync::Arc<String>, String),
    Upload(String, Vec<PathBuf>),
    Download(String, PathBuf),
    Mkdir(String),
}
pub enum Change {
    Listed(Listing, bool),
    Opened(Document),
    Done(String),
    Partial(String),
    Saved,
}
pub fn join(dir: &str, name: &str) -> String {
    format!("{}/{}", dir.trim_end_matches('/'), name)
}
pub fn parent(dir: &str) -> String {
    if dir.as_bytes().get(1..3) == Some(b":/") && !dir[3..].contains('/') {
        return dir[..3].into();
    }
    dir.rsplit_once('/')
        .map(|x| x.0)
        .filter(|x| !x.is_empty())
        .unwrap_or("/")
        .into()
}
pub fn archive(p: &str) -> bool {
    [".zip", ".tar", ".tgz", ".tar.gz"]
        .iter()
        .any(|e| p.to_lowercase().ends_with(e))
}
pub fn size(n: u64) -> String {
    let mut v = n as f64;
    for unit in ["B", "KB", "MB", "GB", "TB"] {
        if v < 1024. || unit == "TB" {
            return if unit == "B" {
                format!("{n} B")
            } else {
                format!("{v:.1} {unit}")
            };
        }
        v /= 1024.;
    }
    unreachable!()
}

fn local_path(path: &str) -> Result<PathBuf> {
    let p = PathBuf::from(path);
    if p.is_absolute() {
        return Ok(p);
    }
    let home = dirs::home_dir().context("无法定位本地家目录")?;
    Ok(match path {
        "~" | "." | "" => home,
        _ => home.join(path.strip_prefix("~/").unwrap_or(path)),
    })
}
pub fn local_list(path: &str) -> Result<Listing> {
    let folder = local_path(path)?;
    let mut entries = Vec::new();
    for item in std::fs::read_dir(&folder)? {
        let item = item?;
        let Ok(meta) = item.metadata() else { continue };
        let Ok(name) = item.file_name().into_string() else {
            continue;
        };
        entries.push(Entry {
            name,
            dir: meta.is_dir(),
            link: meta.is_symlink(),
            size: meta.len(),
        });
    }
    entries.sort_by_cached_key(|e| (!e.dir, e.name.to_lowercase()));
    let path = folder
        .to_str()
        .context("路径不是 UTF-8")?
        .replace(std::path::MAIN_SEPARATOR, "/");
    Ok(Listing { path, entries })
}
fn local_bytes(path: &str, limit: u64) -> Result<Vec<u8>> {
    let attr = std::fs::symlink_metadata(path)?;
    ensure!(attr.is_file(), "请打开普通文件");
    ensure!(attr.len() <= limit, "超过读取上限 {}", size(limit));
    let mut data = Vec::new();
    std::fs::File::open(path)?
        .take(limit + 1)
        .read_to_end(&mut data)?;
    ensure!(data.len() as u64 <= limit, "文件过大");
    Ok(data)
}
pub fn local_job(job: Job) -> Result<Change> {
    match job {
        Job::List(path, pick) => Ok(Change::Listed(local_list(&path)?, pick)),
        Job::Mkdir(path) => {
            std::fs::create_dir(path)?;
            Ok(Change::Done("已创建文件夹".into()))
        }
        Job::Open(path) => {
            let doc = if archive(&path) {
                let (entries, truncated) = preview(&path, local_bytes(&path, 32 << 20)?)?;
                Document::Archive {
                    path,
                    entries,
                    truncated,
                }
            } else {
                let editor = Editor::new(text(local_bytes(&path, TEXT_LIMIT)?)?);
                Document::Text {
                    path,
                    editor,
                    discard: false,
                }
            };
            Ok(Change::Opened(doc))
        }
        Job::Save(path, old, body) => {
            use std::io::Write;
            ensure!(body.len() as u64 <= TEXT_LIMIT, "文本过大");
            let p = std::path::Path::new(&path);
            let permissions = p.metadata()?.permissions();
            ensure!(!permissions.readonly(), "文件只读");
            let mut tmp = tempfile::NamedTempFile::new_in(p.parent().context("无效路径")?)?;
            tmp.write_all(body.as_bytes())?;
            tmp.as_file().set_permissions(permissions)?;
            tmp.as_file().sync_all()?;
            ensure!(
                local_bytes(&path, TEXT_LIMIT)? == old.as_bytes(),
                "文件已变化，请重新打开"
            );
            tmp.persist(p)?;
            Ok(Change::Saved)
        }
        Job::Upload(..) | Job::Download(..) => anyhow::bail!("请选择 SSH 标签传输文件"),
    }
}
pub fn local_attachments(paths: Vec<String>) -> Result<String> {
    let mut result = String::new();
    let mut count = 0;
    for path in paths {
        ensure!(!std::path::Path::new(&path).is_symlink(), "请使用真实路径");
        for entry in WalkDir::new(path)
            .max_depth(3)
            .into_iter()
            .filter_entry(|e| {
                let n = e.file_name().to_string_lossy();
                e.depth() == 0
                    || !(n.starts_with('.') || matches!(n.as_ref(), "target" | "node_modules"))
            })
        {
            if count >= 60 {
                result.push_str("\n[附件已截断]");
                return Ok(result);
            }
            let entry = entry?;
            count += 1;
            let path = entry.path().to_str().context("路径不是 UTF-8")?;
            if entry.file_type().is_dir() {
                writeln!(result, "\n目录 {path}")?;
            } else if entry.file_type().is_file() {
                match local_bytes(path, 32768).and_then(text) {
                    Ok(t) => writeln!(result, "\n文件 {path}\n{t}")?,
                    Err(_) => writeln!(result, "\n已跳过 {path}（二进制、过大或不可读）")?,
                }
            }
        }
    }
    Ok(result)
}
pub async fn list(s: &Sftp, path: &str) -> Result<Listing> {
    let path = match path {
        "~" => ".",
        p if p.starts_with("~/") => p.trim_start_matches('~').trim_start_matches('/'),
        p => p,
    };
    let path = s
        .canonicalize(if path.is_empty() { "." } else { path })
        .await?;
    let mut entries = vec![];
    for f in s.read_dir(path.as_str()).await? {
        let name = f.file_name();
        if name.contains('/') || name == ".." || name == "." {
            continue;
        }
        entries.push(Entry {
            name,
            dir: f.file_type().is_dir(),
            link: f.file_type().is_symlink(),
            size: f.metadata().len(),
        });
    }
    entries.sort_by(|a, b| b.dir.cmp(&a.dir).then(a.name.cmp(&b.name)));
    Ok(Listing { path, entries })
}
async fn read(s: &Sftp, path: &str, limit: u64) -> Result<Vec<u8>> {
    let attr = s.symlink_metadata(path).await?;
    ensure!(
        attr.file_type().is_file(),
        "请打开普通文件，软链接请使用真实路径"
    );
    ensure!(attr.len() <= limit, "超过读取上限 {}", size(limit));
    let mut buf = Vec::new();
    s.open(path)
        .await?
        .take(limit + 1)
        .read_to_end(&mut buf)
        .await?;
    ensure!(buf.len() as u64 <= limit, "文件过大");
    Ok(buf)
}
fn text(bytes: Vec<u8>) -> Result<String> {
    ensure!(!bytes.contains(&0), "无法编辑二进制文件");
    String::from_utf8(bytes).context("仅支持 UTF-8 文本")
}
fn preview(path: &str, data: Vec<u8>) -> Result<(Vec<Entry>, bool)> {
    let mut entries = Vec::new();
    let mut bytes = 0;
    let mut push = |name: String, size: u64, dir: bool| {
        bytes += name.len();
        if entries.len() >= 3000 || bytes > 512000 {
            return false;
        }
        entries.push(Entry {
            name,
            dir,
            size,
            link: false,
        });
        true
    };
    if path.to_lowercase().ends_with(".zip") {
        let mut zip = zip::ZipArchive::new(Cursor::new(data))?;
        for i in 0..zip.len() {
            let item = zip.by_index_raw(i)?;
            if !push(item.name().into(), item.size(), item.is_dir()) {
                return Ok((entries, true));
            }
        }
    } else {
        let input: Box<dyn Read> = if path.to_lowercase().ends_with(".tar") {
            Box::new(Cursor::new(data))
        } else {
            Box::new(flate2::read::GzDecoder::new(Cursor::new(data)))
        };
        let mut tar = tar::Archive::new(input.take(128 * 1024 * 1024));
        for f in tar.entries()? {
            let f = f?;
            if !push(
                f.path()?.to_string_lossy().into_owned(),
                f.size(),
                f.header().entry_type().is_dir(),
            ) {
                return Ok((entries, true));
            }
        }
    }
    Ok((entries, false))
}
#[derive(Clone)]
pub struct Progress {
    pub upload: bool,
    pub name: String,
    pub bytes: u64,
    pub total: Option<u64>,
}
type Reporter = tokio::sync::watch::Sender<Progress>;

// The session's serial SFTP worker owns the sender until the entire operation
// (including flush/rename) finishes. A slow UI never queues per-chunk events.
impl Progress {
    async fn start(events: &crate::remote::Tx, upload: bool, name: String) -> Reporter {
        let (tx, rx) = tokio::sync::watch::channel(Self {
            upload,
            name,
            bytes: 0,
            total: None,
        });
        let _ = events.send(crate::remote::Event::Transfer(rx)).await;
        tx
    }
    pub(super) async fn uploading(events: &crate::remote::Tx, paths: &[PathBuf]) -> Reporter {
        let name = match paths {
            [path] => path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
            _ => format!("{} 项", paths.len()),
        };
        let tx = Self::start(events, true, name).await;
        let roots = paths.to_vec();
        // Measuring is best-effort. Only the transfer itself decides which
        // entries can be copied, and still reports partial failures.
        let total = tokio::task::spawn_blocking(move || {
            let mut total = 0u64;
            for root in roots {
                for entry in WalkDir::new(root).follow_root_links(false) {
                    let entry = entry.ok()?;
                    if entry.file_type().is_file() {
                        total = total.checked_add(entry.metadata().ok()?.len())?;
                    }
                }
            }
            Some(total)
        })
        .await
        .unwrap_or_default();
        tx.send_modify(|p| p.total = total);
        tx
    }
}

async fn copy_tracked(
    src: &mut (impl tokio::io::AsyncRead + Unpin),
    dst: &mut (impl tokio::io::AsyncWrite + Unpin),
    progress: &Reporter,
) -> Result<()> {
    let mut buffer = vec![0; 64 * 1024];
    loop {
        let n = src.read(&mut buffer).await?;
        if n == 0 {
            return Ok(());
        }
        dst.write_all(&buffer[..n]).await?;
        progress.send_modify(|p| p.bytes += n as u64);
    }
}

pub(super) async fn upload(s: &Sftp, dir: &str, root: PathBuf, progress: &Reporter) -> Result<()> {
    ensure!(!root.is_symlink(), "不上传软链接");
    let base = root.parent().context("请选择具体的文件或文件夹")?;
    for item in WalkDir::new(&root).follow_links(false) {
        let item = item?;
        if item.file_type().is_symlink() {
            continue;
        }
        let rel = item
            .path()
            .strip_prefix(base)?
            .to_str()
            .context("路径必须为 UTF-8")?
            .replace(std::path::MAIN_SEPARATOR, "/");
        let path = join(dir, &rel);
        if item.file_type().is_dir() {
            s.create_dir(path.as_str())
                .await
                .with_context(|| format!("无法新建 {path}，请检查是否重名"))?;
        } else if item.file_type().is_file() {
            let mut local = tokio::fs::File::open(item.path()).await?;
            let mut out = s
                .open_with_flags(path.as_str(), Flags::CREATE | Flags::EXCLUDE | Flags::WRITE)
                .await
                .with_context(|| format!("无法创建 {path}，不覆盖同名文件"))?;
            copy_tracked(&mut local, &mut out, progress).await?;
            out.shutdown().await?;
        }
    }
    Ok(())
}

pub async fn attachments(s: Option<&Sftp>, paths: Vec<String>) -> Result<String> {
    let s = s.context("此主机没有可用的 SFTP 服务")?;
    let mut prompt = String::new();
    let mut queue: std::collections::VecDeque<_> = paths.into_iter().map(|p| (p, 0)).collect();
    let mut count = 0;
    while let Some((p, depth)) = queue.pop_front() {
        if count >= 60 {
            prompt.push_str("\n[附件已截断]");
            break;
        }
        count += 1;
        let meta = s.symlink_metadata(p.as_str()).await?;
        if meta.file_type().is_dir() {
            writeln!(prompt, "\n目录 {p}")?;
            if depth < 3 {
                for e in list(s, &p).await?.entries.into_iter().take(60) {
                    if !e.link
                        && !e.name.starts_with('.')
                        && !matches!(e.name.as_str(), "target" | "node_modules")
                    {
                        queue.push_back((join(&p, &e.name), depth + 1));
                    }
                }
            }
        } else if meta.file_type().is_file() && meta.len() <= 32768 {
            match text(read(s, &p, 32768).await?) {
                Ok(t) => writeln!(prompt, "\n文件 {p}\n{t}")?,
                Err(_) => writeln!(prompt, "跳过二进制 {p}")?,
            }
        } else {
            writeln!(prompt, "已跳过 {p}（大于 32 KB 或非常规文件）")?;
        }
    }
    Ok(prompt)
}

pub(super) async fn download(
    s: &Sftp,
    path: &str,
    local: PathBuf,
    overwrite: bool,
    events: &crate::remote::Tx,
) -> Result<()> {
    let progress = Progress::start(
        events,
        false,
        path.rsplit('/').next().unwrap_or(path).into(),
    )
    .await;
    let meta = s.symlink_metadata(path).await?;
    ensure!(meta.file_type().is_file(), "只能下载普通文件");
    progress.send_modify(|p| p.total = meta.size);
    let mut f = s.open(path).await?;
    let tmp = tempfile::NamedTempFile::new_in(local.parent().context("路径错误")?)?;
    let mut dest = tokio::fs::File::from_std(tmp.reopen()?);
    copy_tracked(&mut f, &mut dest, &progress).await?;
    dest.flush().await?;
    drop(dest);
    if overwrite {
        tmp.persist(local)?;
    } else {
        tmp.persist_noclobber(local)?;
    }
    Ok(())
}

pub async fn run(s: Option<&Sftp>, job: Job, events: &crate::remote::Tx) -> Result<Change> {
    let s = s.context("此主机没有可用的 SFTP 服务")?;
    match job {
        Job::List(p, pick) => Ok(Change::Listed(list(s, &p).await?, pick)),
        Job::Open(p) => {
            let zip = archive(&p);
            let data = read(s, &p, if zip { 32 << 20 } else { TEXT_LIMIT }).await?;
            let doc = if zip {
                tokio::task::spawn_blocking(move || -> Result<Document> {
                    let (entries, truncated) = preview(&p, data)?;
                    Ok(Document::Archive {
                        path: p,
                        entries,
                        truncated,
                    })
                })
                .await??
            } else {
                let editor =
                    tokio::task::spawn_blocking(move || text(data).map(Editor::new)).await??;
                Document::Text {
                    path: p,
                    editor,
                    discard: false,
                }
            };
            Ok(Change::Opened(doc))
        }
        Job::Save(p, old, t) => {
            ensure!(
                t.len() as u64 <= TEXT_LIMIT,
                "文本超过 {}，请缩减后再保存",
                size(TEXT_LIMIT)
            );
            ensure!(
                read(s, &p, TEXT_LIMIT).await? == old.as_bytes(),
                "远端文件已变化，请重新打开"
            );

            let old_attr = s.symlink_metadata(p.as_str()).await?;
            let temp = join(
                &parent(&p),
                &format!(".agentshell-{:016x}.tmp", OsRng.next_u64()),
            );
            let opts = FileAttributes {
                permissions: Some(0o600),
                ..FileAttributes::empty()
            };
            let mut f = s
                .open_with_flags_and_attributes(
                    temp.as_str(),
                    Flags::CREATE | Flags::EXCLUDE | Flags::WRITE,
                    opts,
                )
                .await?;
            let write = async {
                f.write_all(t.as_bytes()).await?;
                f.shutdown().await?;
                let attr = s.metadata(temp.as_str()).await?;
                ensure!(
                    attr.uid == old_attr.uid && attr.gid == old_attr.gid,
                    "无法安全保留文件属主或组，已取消保存"
                );
                let opts = FileAttributes {
                    permissions: old_attr.permissions.map(|v| v & 0o777),
                    ..FileAttributes::empty()
                };
                s.set_metadata(temp.as_str(), opts).await?;
                ensure!(
                    read(s, &p, TEXT_LIMIT).await? == old.as_bytes(),
                    "远端文件已变化，请重新打开"
                );
                ensure!(
                    s.posix_rename(temp.as_str(), p.as_str()).await?,
                    "该主机不支持原子替换，已保留原文件"
                );
                Ok::<_, anyhow::Error>(())
            }
            .await;
            if write.is_err() {
                let _ = s.remove_file(temp).await;
            }
            write?;
            Ok(Change::Saved)
        }
        Job::Upload(dir, paths) => {
            let progress = Progress::uploading(events, &paths).await;
            let total = paths.len();
            let mut failed = 0;
            let mut first = None;
            for path in paths {
                let name = path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned();
                if let Err(e) = upload(s, &dir, path, &progress).await {
                    failed += 1;
                    first.get_or_insert_with(|| format!("{name} · {e:#}"));
                }
            }
            Ok(if let Some(reason) = first {
                Change::Partial(format!(
                    "已上传 {} 项，{failed} 项未完成。{reason}",
                    total - failed
                ))
            } else {
                Change::Done(format!("已上传 {total} 项至 {dir}"))
            })
        }
        Job::Download(p, local) => {
            download(s, &p, local, true, events).await?;
            Ok(Change::Done("下载完成".into()))
        }
        Job::Mkdir(p) => {
            s.create_dir(p).await?;
            Ok(Change::Done("已创建文件夹".into()))
        }
    }
}

#[test]
fn local_edit_and_conflict() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path().to_str().unwrap();
    let path = join(dir, "test file.txt");
    std::fs::write(&path, "original")?;
    assert_eq!(local_list(dir)?.entries[0].name, "test file.txt");
    assert!(matches!(
        local_job(Job::Open(path.clone()))?,
        Change::Opened(Document::Text { .. })
    ));
    let save = || {
        Job::Save(
            path.clone(),
            std::sync::Arc::new("original".into()),
            "updated".into(),
        )
    };
    assert!(matches!(local_job(save())?, Change::Saved));
    assert!(local_attachments(vec![path.clone()])?.contains("updated"));
    std::fs::write(&path, "external")?;
    assert!(local_job(save()).is_err());
    assert_eq!(std::fs::read_to_string(path)?, "external");
    assert_eq!(parent("C:/"), "C:/");
    assert_eq!(parent("C:/Windows"), "C:/");
    Ok(())
}

#[test]
fn preview_without_extraction() {
    use std::io::Write;
    let mut w = zip::ZipWriter::new(Cursor::new(Vec::new()));
    w.start_file("docs/测试.txt", zip::write::SimpleFileOptions::default())
        .unwrap();
    w.write_all(b"ok").unwrap();
    let (entries, truncated) = preview("a.zip", w.finish().unwrap().into_inner()).unwrap();
    assert!(!truncated);
    assert_eq!(entries[0].name, "docs/测试.txt");
    assert_eq!(entries[0].size, 2);
    assert!(text(vec![0, 1]).is_err());
    assert_eq!(parent("/home"), "/");
}
