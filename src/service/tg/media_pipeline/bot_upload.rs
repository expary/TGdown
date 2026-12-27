//! A request owns all of its transfer meters through the response and receipt
//! checks. Reqwest can drop individual readers long before the server replies.
use super::{
    pipeline_error, transfer, PreparedMedia, Result, CLOUD_UPLOAD_LIMIT, LOCAL_UPLOAD_LIMIT,
};
use reqwest::multipart::Part;
use tokio_util::io::ReaderStream;

pub(super) struct BotUpload {
    limit: u64,
    scopes: Vec<transfer::TransferScope>,
}

impl BotUpload {
    pub(super) fn new(api_url: &str) -> Self {
        let local = reqwest::Url::parse(api_url.trim()).is_ok_and(|url| {
            matches!(url.scheme(), "http" | "https")
                && url.host_str().is_some_and(|host| {
                    !host
                        .trim_end_matches('.')
                        .eq_ignore_ascii_case("api.telegram.org")
                })
        });
        Self {
            limit: if local {
                LOCAL_UPLOAD_LIMIT
            } else {
                CLOUD_UPLOAD_LIMIT
            },
            scopes: Vec::new(),
        }
    }

    fn check(&self, id: i32, size: u64) -> Result<()> {
        if size > self.limit {
            return Err(pipeline_error(format!("来源消息 {id} 的文件大小 {size} 字节超过当前 Bot API 上限 {} 字节，请检查文件和 Bot API 配置",self.limit)));
        }
        Ok(())
    }

    pub(super) async fn preflight(&self, item: &PreparedMedia) -> Result<()> {
        let metadata = tokio::fs::metadata(&item.processed_path).await?;
        self.check(item.message_id, metadata.len())
    }

    pub(super) async fn part(&mut self, item: &PreparedMedia) -> Result<Part> {
        let mime = item
            .video
            .as_ref()
            .map(|v| v.mime)
            .unwrap_or_else(|| super::media_files::document_mime(&item.file_name));
        let file = tokio::fs::File::open(&item.processed_path).await?;
        let size = file.metadata().await?.len();
        // Repeat on the actual open file in case the path changed since preflight.
        self.check(item.message_id, size)?;
        let handle =
            transfer::current_scope(item.message_id, transfer::Phase::Uploading, Some(size)).map(
                |scope| {
                    scope.start();
                    let handle = scope.handle();
                    self.scopes.push(scope);
                    handle
                },
            );
        let reader = transfer::ProgressReader::new(file, handle);
        Part::stream_with_length(reqwest::Body::wrap_stream(ReaderStream::new(reader)), size)
            .file_name(item.file_name.clone())
            .mime_str(mime)
            .map_err(|_| pipeline_error("上传文件 MIME 类型无效"))
    }
}

#[test]
fn limits_follow_exact_normalized_hosts_not_paths_ports_or_substrings() {
    for (api_url, limit) in [
        ("HTTPS://API.Telegram.ORG:8443/proxy", CLOUD_UPLOAD_LIMIT),
        ("http://api.telegram.org./", CLOUD_UPLOAD_LIMIT),
        ("http://api.telegram.org:8080", CLOUD_UPLOAD_LIMIT),
        ("malformed", CLOUD_UPLOAD_LIMIT),
        ("https://api.telegram.org.example.net", LOCAL_UPLOAD_LIMIT),
        ("http://127.0.0.1:8081/api.telegram.org", LOCAL_UPLOAD_LIMIT),
        ("http://[::1]:8081/", LOCAL_UPLOAD_LIMIT),
    ] {
        let upload = BotUpload::new(api_url);
        assert!(upload.check(12, limit).is_ok());
        assert!(upload.check(12, limit + 1).is_err());
    }
}
