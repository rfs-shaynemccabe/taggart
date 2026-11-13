//! Where installed dialects' texts are kept, by store and sha256: a
//! directory locally, S3 when hosted.

use std::path::PathBuf;

pub trait Archive: Send + Sync {
    /// Keeps `text`, installed in `store` as `label`; returns its URL.
    fn put(&self, store: &str, label: &str, sha: &str, text: &str) -> Result<String, String>;
    /// Where a text with `sha` installed in `store` is kept.
    fn url(&self, store: &str, sha: &str) -> String;
    /// The text with `sha` installed in `store`, if it is kept.
    fn get(&self, store: &str, sha: &str) -> Result<Option<String>, String>;
}

/// The archive a location names: `s3://BUCKET/PREFIX` (with the `aws`
/// feature), else a directory.
pub fn open(location: &str, runtime: &tokio::runtime::Handle) -> Result<Box<dyn Archive>, String> {
    if let Some(rest) = location.strip_prefix("s3://") {
        #[cfg(feature = "aws")]
        return Ok(Box::new(s3::S3Archive::new(rest, runtime.clone())));
        #[cfg(not(feature = "aws"))]
        {
            let _ = (rest, runtime);
            return Err("an s3:// archive needs taggart-hub built with the `aws` feature".into());
        }
    }
    let dir = location.strip_prefix("file://").unwrap_or(location);
    Ok(Box::new(DirArchive { dir: PathBuf::from(dir) }))
}

pub struct DirArchive {
    dir: PathBuf,
}

impl DirArchive {
    fn path(&self, store: &str, sha: &str) -> PathBuf {
        self.dir.join(store).join(format!("{sha}.tg"))
    }
}

impl Archive for DirArchive {
    fn put(&self, store: &str, _label: &str, sha: &str, text: &str) -> Result<String, String> {
        let path = self.path(store, sha);
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        std::fs::write(&path, text).map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(self.url(store, sha))
    }

    fn url(&self, store: &str, sha: &str) -> String {
        format!("file://{}", self.path(store, sha).display())
    }

    fn get(&self, store: &str, sha: &str) -> Result<Option<String>, String> {
        let path = self.path(store, sha);
        match std::fs::read_to_string(&path) {
            Ok(text) => Ok(Some(text)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    }
}

#[cfg(feature = "aws")]
mod s3 {
    use aws_sdk_s3::primitives::ByteStream;
    use aws_sdk_s3::Client;

    use super::Archive;

    pub struct S3Archive {
        client: Client,
        runtime: tokio::runtime::Handle,
        bucket: String,
        prefix: String,
    }

    impl S3Archive {
        /// `rest` is `BUCKET/PREFIX`, after `s3://`.
        pub fn new(rest: &str, runtime: tokio::runtime::Handle) -> S3Archive {
            let (bucket, prefix) = rest.split_once('/').unwrap_or((rest, ""));
            let config = runtime.block_on(aws_config::load_from_env());
            S3Archive { client: Client::new(&config), runtime, bucket: bucket.into(), prefix: prefix.trim_matches('/').into() }
        }

        fn key(&self, store: &str, sha: &str) -> String {
            match self.prefix.as_str() {
                "" => format!("{store}/{sha}.tg"),
                p => format!("{p}/{store}/{sha}.tg"),
            }
        }
    }

    impl Archive for S3Archive {
        fn put(&self, store: &str, label: &str, sha: &str, text: &str) -> Result<String, String> {
            let put = self
                .client
                .put_object()
                .bucket(&self.bucket)
                .key(self.key(store, sha))
                .content_type("text/plain; charset=utf-8")
                .metadata("label", label)
                .body(ByteStream::from(text.as_bytes().to_vec()))
                .send();
            self.runtime.block_on(put).map_err(|e| format!("s3: {e}"))?;
            Ok(self.url(store, sha))
        }

        fn url(&self, store: &str, sha: &str) -> String {
            format!("s3://{}/{}", self.bucket, self.key(store, sha))
        }

        fn get(&self, store: &str, sha: &str) -> Result<Option<String>, String> {
            let get = self.client.get_object().bucket(&self.bucket).key(self.key(store, sha)).send();
            self.runtime.block_on(async {
                let out = match get.await {
                    Ok(out) => out,
                    Err(e) if e.as_service_error().is_some_and(|e| e.is_no_such_key()) => return Ok(None),
                    Err(e) => return Err(format!("s3: {e}")),
                };
                let bytes = out.body.collect().await.map_err(|e| format!("s3: {e}"))?.into_bytes();
                String::from_utf8(bytes.to_vec()).map(Some).map_err(|_| format!("s3: {} is not UTF-8", self.key(store, sha)))
            })
        }
    }
}
