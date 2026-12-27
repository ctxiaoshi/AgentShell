use aes_gcm::aead::{OsRng, rand_core::RngCore};
use anyhow::{Context, Result, bail, ensure};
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
        text: String,
        original: String,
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
    Save(String, String, String),
    Upload(String, Vec<PathBuf>),
    Download(String, PathBuf),
    Mkdir(String),
    Context {
        model: crate::Model,
        question: String,
        history: String,
        paths: Vec<String>,
    },
}
pub enum Change {
    Listed(Listing, bool),
    Opened(Document),
    Done(String),
    Saved,
    Prepared(String),
}
pub fn join(dir: &str, name: &str) -> String {
    format!("{}/{}", dir.trim_end_matches('/'), name)
}
pub fn parent(dir: &str) -> String {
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
async fn upload(s: &Sftp, dir: &str, root: PathBuf) -> Result<()> {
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
            tokio::io::copy(&mut local, &mut out).await?;
            out.shutdown().await?;
        }
    }
    Ok(())
}

async fn context(s: &Sftp, mut prompt: String, paths: Vec<String>) -> Result<String> {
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

pub async fn run(s: Option<&Sftp>, job: Job) -> Result<Change> {
    if let Job::Context {
        model,
        question,
        history,
        paths,
    } = job
    {
        let attachments = if paths.is_empty() {
            String::new()
        } else {
            context(
                s.context("此主机没有可用的 SFTP 服务")?,
                String::new(),
                paths,
            )
            .await?
        };
        let preview = tokio::task::spawn_blocking(move || {
            crate::ai::Budget::new(&model)?.prepare(&question, &history, &attachments)
        })
        .await??;
        return Ok(Change::Prepared(preview));
    }
    let s = s.context("此主机没有可用的 SFTP 服务")?;
    match job {
        Job::List(p, pick) => Ok(Change::Listed(list(s, &p).await?, pick)),
        Job::Open(p) => {
            let zip = archive(&p);
            let data = read(s, &p, if zip { 32 << 20 } else { 2 << 20 }).await?;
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
                let text = text(data)?;
                Document::Text {
                    path: p,
                    original: text.clone(),
                    text,
                    discard: false,
                }
            };
            Ok(Change::Opened(doc))
        }
        Job::Save(p, old, t) => {
            ensure!(
                read(s, &p, 2 << 20).await? == old.as_bytes(),
                "远端文件已变化，请重新打开"
            );
            ensure!(t.len() <= 2 << 20, "文本超过 2 MB");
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
                    read(s, &p, 2 << 20).await? == old.as_bytes(),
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
            let total = paths.len();
            let mut failed = 0;
            let mut first = None;
            for path in paths {
                let name = path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned();
                if let Err(e) = upload(s, &dir, path).await {
                    failed += 1;
                    first.get_or_insert_with(|| format!("{name} · {e:#}"));
                }
            }
            Ok(Change::Done(if let Some(reason) = first {
                format!("已上传 {} 项，{failed} 项未完成。{reason}", total - failed)
            } else {
                format!("已上传 {total} 项至 {dir}")
            }))
        }
        Job::Download(p, local) => {
            if !s.symlink_metadata(p.as_str()).await?.file_type().is_file() {
                bail!("只能下载普通文件")
            }
            let mut f = s.open(p.as_str()).await?;
            let tmp = tempfile::NamedTempFile::new_in(local.parent().context("路径错误")?)?;
            let mut dest = tokio::fs::File::from_std(tmp.reopen()?);
            tokio::io::copy(&mut f, &mut dest).await?;
            dest.flush().await?;
            drop(dest);
            tmp.persist(local)?;
            Ok(Change::Done("下载完成".into()))
        }
        Job::Mkdir(p) => {
            s.create_dir(p).await?;
            Ok(Change::Done("已创建文件夹".into()))
        }
        Job::Context { .. } => unreachable!(),
    }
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
