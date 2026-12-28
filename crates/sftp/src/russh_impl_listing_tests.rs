//! 目录列举必须对「恶意/异常条目名」保持可用。
//!
//! 历史上 `list_dir` 遇到非单层名字会直接返回错误，于是服务端目录里
//! 只要存在一个 `..` 或者 Linux 上完全合法的 `c:`，Windows 客户端
//! 就会整个目录读不出来、并被导航逻辑回退到工作目录。正确行为是
//! 跳过这些条目：坏条目不该毁掉整个目录浏览。

use super::*;
use russh_sftp::protocol::{
    Attrs, File, FileAttributes, Handle, Name, SftpHandle, Status, Version,
};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

struct FakeListingServer {
    files: Vec<File>,
    stats: HashMap<String, FileAttributes>,
    listed: bool,
    stat_requests: Arc<Mutex<Vec<String>>>,
}

impl FakeListingServer {
    fn new(names: &[&str]) -> Self {
        Self {
            files: names
                .iter()
                .map(|name| File::new(*name, FileAttributes::empty()))
                .collect(),
            stats: HashMap::new(),
            listed: false,
            stat_requests: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn with_entries(entries: Vec<(&str, FileAttributes)>) -> Self {
        Self {
            files: entries
                .into_iter()
                .map(|(name, attrs)| File::new(name, attrs))
                .collect(),
            stats: HashMap::new(),
            listed: false,
            stat_requests: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn with_stat(mut self, path: &str, attrs: FileAttributes) -> Self {
        self.stats.insert(path.to_string(), attrs);
        self
    }
}

fn dir_attrs() -> FileAttributes {
    let mut attrs = FileAttributes::empty();
    attrs.set_dir(true);
    attrs.size = Some(4096);
    attrs
}

fn regular_attrs(size: u64) -> FileAttributes {
    let mut attrs = FileAttributes::empty();
    attrs.set_regular(true);
    attrs.size = Some(size);
    attrs
}

fn symlink_attrs() -> FileAttributes {
    let mut attrs = FileAttributes::empty();
    attrs.set_symlink(true);
    attrs.size = Some(9);
    attrs
}

impl russh_sftp::server::Handler for FakeListingServer {
    type Error = StatusCode;

    fn unimplemented(&self) -> Self::Error {
        StatusCode::OpUnsupported
    }

    fn init(
        &mut self,
        _version: u32,
        _extensions: HashMap<String, String>,
    ) -> impl Future<Output = std::result::Result<Version, Self::Error>> + Send {
        async { Ok(Version::new()) }
    }

    fn opendir(
        &mut self,
        id: u32,
        path: String,
    ) -> impl Future<Output = std::result::Result<Handle, Self::Error>> + Send {
        self.listed = false;
        async move {
            Ok(Handle {
                id,
                handle: path.into(),
            })
        }
    }

    fn readdir(
        &mut self,
        id: u32,
        _handle: SftpHandle,
    ) -> impl Future<Output = std::result::Result<Name, Self::Error>> + Send {
        let result = if self.listed {
            Err(StatusCode::Eof)
        } else {
            self.listed = true;
            Ok(Name {
                id,
                files: self.files.clone(),
            })
        };
        async move { result }
    }

    fn stat(
        &mut self,
        id: u32,
        path: String,
    ) -> impl Future<Output = std::result::Result<Attrs, Self::Error>> + Send {
        self.stat_requests.lock().unwrap().push(path.clone());
        let attrs = self.stats.get(&path).cloned();
        async move {
            attrs
                .map(|attrs| Attrs { id, attrs })
                .ok_or(StatusCode::NoSuchFile)
        }
    }

    fn close(
        &mut self,
        id: u32,
        _handle: SftpHandle,
    ) -> impl Future<Output = std::result::Result<Status, Self::Error>> + Send {
        async move {
            Ok(Status {
                id,
                status_code: StatusCode::Ok,
                error_message: "Ok".to_string(),
                language_tag: "en-US".to_string(),
            })
        }
    }
}

async fn list_fake_directory_with(server: FakeListingServer) -> Result<Vec<FileEntry>> {
    let (client_stream, server_stream) = tokio::io::duplex(1024 * 1024);
    russh_sftp::server::run(server_stream, server).await;
    let sftp =
        SftpSession::new_with_config(client_stream, sftp_session_config(SftpTransport::Owned))
            .await
            .expect("fake SFTP session must initialize");
    let mut client = RusshSftpClient::for_test(sftp, None);
    client.list_dir("/root").await
}

async fn list_fake_directory(names: &[&str]) -> Result<Vec<FileEntry>> {
    list_fake_directory_with(FakeListingServer::new(names)).await
}

#[tokio::test]
async fn list_dir_skips_unsafe_names_instead_of_failing_the_directory() {
    let entries = list_fake_directory(&[
        ".",
        "..",
        "notes.txt",
        "../outside.txt",
        "sub/file.txt",
        "c:",
        "报名表.xlsx",
    ])
    .await
    .expect("一个坏条目不能让整个目录读取失败");

    let names: Vec<&str> = entries.iter().map(|entry| entry.name.as_str()).collect();
    assert_eq!(
        names,
        vec!["c:", "notes.txt", "报名表.xlsx"],
        "只保留单层名字：`.`/`..`、`../x`、`a/b` 必须被跳过"
    );
}

#[tokio::test]
async fn list_dir_reports_an_empty_directory_instead_of_failing() {
    let entries = list_fake_directory(&[".", ".."])
        .await
        .expect("只含 `.`/`..` 的空目录必须正常返回");
    assert!(entries.is_empty());
}

#[tokio::test]
async fn list_dir_reports_symlink_target_type_without_following_directory_links() {
    let server = FakeListingServer::with_entries(vec![
        ("docs", dir_attrs()),
        ("notes.txt", regular_attrs(12)),
        ("docs_link", symlink_attrs()),
        ("notes_link", symlink_attrs()),
        ("broken_link", symlink_attrs()),
    ])
    .with_stat("/root/docs_link", dir_attrs())
    .with_stat("/root/notes_link", regular_attrs(12));
    let stat_requests = server.stat_requests.clone();

    let entries = list_fake_directory_with(server)
        .await
        .expect("符号链接目标无法解析时也不能让目录列表失败");

    let find = |name: &str| {
        entries
            .iter()
            .find(|entry| entry.name == name)
            .expect("entry should be listed")
    };

    let docs = find("docs");
    assert!(docs.is_dir);
    assert!(!docs.is_symlink);
    assert!(docs.is_browsable_dir());

    let docs_link = find("docs_link");
    assert!(
        !docs_link.is_dir,
        "is_dir 必须保持 lstat 语义：链接本身不是目录，避免写操作误递归"
    );
    assert!(docs_link.is_symlink);
    assert!(docs_link.is_symlink_to_dir);
    assert!(docs_link.is_browsable_dir());
    assert_eq!("/root/docs_link", stat_requests.lock().unwrap()[0]);

    let notes_link = find("notes_link");
    assert!(notes_link.is_symlink);
    assert!(!notes_link.is_symlink_to_dir);
    assert!(!notes_link.is_browsable_dir());

    let broken_link = find("broken_link");
    assert!(broken_link.is_symlink);
    assert!(!broken_link.is_symlink_to_dir);
    assert!(!broken_link.is_browsable_dir());

    let stat_requests = stat_requests.lock().unwrap().clone();
    assert_eq!(
        stat_requests.len(),
        3,
        "只对符号链接 STAT，普通文件与目录不得触发额外请求：{stat_requests:?}"
    );
    assert!(!stat_requests.contains(&"/root/docs".to_string()));
    assert!(!stat_requests.contains(&"/root/notes.txt".to_string()));

    let names: Vec<&str> = entries.iter().map(|entry| entry.name.as_str()).collect();
    assert_eq!(
        names,
        vec![
            "docs",
            "docs_link",
            "broken_link",
            "notes.txt",
            "notes_link"
        ],
        "指向目录的符号链接应与目录一起排在前面"
    );
}
