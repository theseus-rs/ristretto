//! HTTP helpers used by the runtime archive downloader.
//!
//! On native targets these wrap `reqwest`. On `wasm32-wasip3` they use `wstd`
//! (which targets the `wasi:http` interface). The same async signatures are
//! exposed so callers don't need to care.

#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
use crate::runtime::checksums;
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
use crate::{Error, Result};

/// Headers passed to the HTTP helpers.
pub(crate) type Headers = Vec<(String, String)>;

/// A downloaded runtime archive stored in a temporary file on disk.
///
/// The temporary file is removed automatically on drop. Field order is significant: `file` is
/// dropped before `_temp_path` so the handle is closed before unlinking on Windows.
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
#[derive(Debug)]
pub(crate) struct DownloadedArchive {
    file: std::fs::File,
    _temp_path: tempfile::TempPath,
}

#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
impl DownloadedArchive {
    /// Construct a `DownloadedArchive` from an open file and its owning `TempPath`, rewinding the
    /// file offset to the start.
    pub(crate) fn from_parts(
        mut file: std::fs::File,
        temp_path: tempfile::TempPath,
    ) -> Result<Self> {
        use std::io::{Seek, SeekFrom};
        file.seek(SeekFrom::Start(0))?;
        Ok(Self {
            file,
            _temp_path: temp_path,
        })
    }

    /// Borrow the underlying open file handle for reading.
    pub(crate) fn file_mut(&mut self) -> &mut std::fs::File {
        &mut self.file
    }

    /// Return the length in bytes of the downloaded archive file.
    #[cfg(test)]
    pub(crate) fn len(&self) -> Result<u64> {
        Ok(self.file.metadata()?.len())
    }
}

#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
fn create_temp_file(
    temp_dir: Option<&std::path::Path>,
) -> std::io::Result<tempfile::NamedTempFile> {
    if let Some(dir) = temp_dir {
        tempfile::NamedTempFile::new_in(dir)
    } else {
        tempfile::NamedTempFile::new()
    }
}

#[cfg(not(target_family = "wasm"))]
fn build_header_map(headers: &Headers) -> Result<reqwest::header::HeaderMap> {
    use reqwest::header::{HeaderMap, HeaderName, HeaderValue};

    let mut header_map = HeaderMap::new();
    for (name, value) in headers {
        let name = HeaderName::try_from(name.as_str())
            .map_err(|error| Error::ParseError(error.to_string()))?;
        let value = HeaderValue::try_from(value.as_str())
            .map_err(|error| Error::ParseError(error.to_string()))?;
        header_map.insert(name, value);
    }
    Ok(header_map)
}

#[cfg(not(target_family = "wasm"))]
fn is_retryable_reqwest_error(error: &reqwest::Error) -> bool {
    error.is_connect()
        || error.is_timeout()
        || error.is_request()
        || error.is_body()
        || error.is_decode()
}

/// Issue an HTTP GET and return the response body as bytes.
#[cfg(not(target_family = "wasm"))]
pub(crate) async fn get_bytes(
    url: &str,
    headers: &Headers,
    query: &[(&str, &str)],
) -> Result<Vec<u8>> {
    let header_map = build_header_map(headers)?;
    let client = crate::tls::reqwest_client()?;
    let mut retries = 0u32;
    loop {
        let response = async {
            client
                .get(url)
                .headers(header_map.clone())
                .query(query)
                .send()
                .await?
                .error_for_status()?
                .bytes()
                .await
        }
        .await;
        match response {
            Ok(bytes) => return Ok(bytes.to_vec()),
            // DNS, connection, and body failures can all be transient. Retry the entire GET;
            // malformed requests and HTTP status errors must still be returned immediately.
            Err(error) if retries < 2 && is_retryable_reqwest_error(&error) => {
                retries += 1;
                tracing::warn!(%error, retries, "Retrying runtime download");
                tokio::time::sleep(std::time::Duration::from_secs(u64::from(retries))).await;
            }
            Err(error) => return Err(error.into()),
        }
    }
}

/// Keep the file and digest together so a resumed download hashes each byte exactly once.
#[cfg(not(target_family = "wasm"))]
struct PartialArchive {
    file: tokio::fs::File,
    path: tempfile::TempPath,
    hasher: sha2::Sha256,
    written: u64,
    total: Option<u64>,
    etag: Option<reqwest::header::HeaderValue>,
}

#[cfg(not(target_family = "wasm"))]
impl PartialArchive {
    fn for_response(
        partial: Option<Self>,
        response: &reqwest::Response,
        temp_dir: Option<&std::path::Path>,
    ) -> Result<Self> {
        if response.status() == reqwest::StatusCode::PARTIAL_CONTENT {
            let archive = partial.ok_or_else(|| {
                Error::RequestError("Unexpected partial runtime archive".to_string())
            })?;
            archive.validate_range(response)?;
            return Ok(archive);
        }
        // A server may ignore Range or return a new version in full.
        let (file, path) = create_temp_file(temp_dir)?.into_parts();
        Ok(Self {
            file: tokio::fs::File::from_std(file),
            path,
            hasher: sha2::Sha256::default(),
            written: 0,
            total: response.content_length(),
            etag: response.headers().get(reqwest::header::ETAG).cloned(),
        })
    }

    /// If-Range requires a strong validator. Restart from scratch without one.
    fn resume_at(&self) -> Option<(&reqwest::header::HeaderValue, u64)> {
        let etag = self.etag.as_ref()?;
        let total = self.total?;
        (matches!(etag.as_bytes(), [b'"', .., b'"']) && self.written > 0 && self.written < total)
            .then_some((etag, total))
    }

    fn validate_range(&self, response: &reqwest::Response) -> Result<()> {
        use reqwest::header::{CONTENT_RANGE, ETAG};

        if let Some((etag, total)) = self.resume_at() {
            let expected = format!("bytes {}-{}/{total}", self.written, total - 1);
            if response.headers().get(ETAG) == Some(etag)
                && response
                    .headers()
                    .get(CONTENT_RANGE)
                    .is_some_and(|value| value == expected.as_str())
            {
                return Ok(());
            }
        }
        Err(Error::RequestError(
            "Invalid runtime archive range response".to_string(),
        ))
    }

    async fn finish(mut self) -> Result<(DownloadedArchive, String)> {
        use sha2::Digest;
        use tokio::io::AsyncWriteExt;

        if self.total.is_some_and(|total| self.written != total) {
            return Err(Error::RequestError(
                "Incomplete runtime archive".to_string(),
            ));
        }
        self.file.flush().await?;
        let file = self.file.into_std().await;
        let digest = checksums::format_sha256(&self.hasher.finalize());
        Ok((DownloadedArchive::from_parts(file, self.path)?, digest))
    }
}

/// Stream a runtime archive to disk and compute its SHA-256 digest. Retry transient failures
/// up to twice, resuming interrupted downloads when the server identifies the same archive.
#[cfg(not(target_family = "wasm"))]
pub(crate) async fn download_to_temp_file(
    url: &str,
    headers: &Headers,
    query: &[(&str, &str)],
    temp_dir: Option<&std::path::Path>,
) -> Result<(DownloadedArchive, String)> {
    use reqwest::header::{ACCEPT_ENCODING, IF_RANGE, RANGE};
    use sha2::Digest;
    use tokio::io::AsyncWriteExt;

    let header_map = build_header_map(headers)?;
    let client = crate::tls::reqwest_client()?;
    let mut retries = 0u32;
    let mut partial: Option<PartialArchive> = None;
    loop {
        let mut request = client
            .get(url)
            .headers(header_map.clone())
            .header(ACCEPT_ENCODING, "identity")
            .query(query);
        if let Some(archive) = &partial
            && let Some((etag, _)) = archive.resume_at()
        {
            request = request
                .header(RANGE, format!("bytes={}-", archive.written))
                .header(IF_RANGE, etag);
        }
        let error = match request
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
        {
            Err(error) => error,
            Ok(mut response) => {
                let mut archive =
                    PartialArchive::for_response(partial.take(), &response, temp_dir)?;
                loop {
                    match response.chunk().await {
                        Ok(Some(chunk)) => {
                            archive.file.write_all(&chunk).await?;
                            archive.hasher.update(&chunk);
                            archive.written += u64::try_from(chunk.len())?;
                        }
                        Ok(None) => return archive.finish().await,
                        Err(error) => {
                            if archive.resume_at().is_some() {
                                partial = Some(archive);
                            }
                            break error;
                        }
                    }
                }
            }
        };
        if retries >= 2 || !is_retryable_reqwest_error(&error) {
            return Err(error.into());
        }
        retries += 1;
        tracing::warn!(%error, retries, "Retrying runtime download");
        tokio::time::sleep(std::time::Duration::from_secs(u64::from(retries))).await;
    }
}

/// Issue an HTTP GET and deserialize the response body as JSON.
#[cfg(not(target_family = "wasm"))]
pub(crate) async fn get_json<T>(url: &str, headers: &Headers, query: &[(&str, &str)]) -> Result<T>
where
    T: serde::de::DeserializeOwned,
{
    let bytes = get_bytes(url, headers, query).await?;
    serde_json::from_slice::<T>(&bytes).map_err(|error| Error::SerdeError(error.to_string()))
}

#[cfg(target_os = "wasi")]
#[expect(clippy::unused_async)]
pub(crate) async fn get_bytes(
    url: &str,
    headers: &Headers,
    query: &[(&str, &str)],
) -> Result<Vec<u8>> {
    let url = build_url(url, query);
    let headers = headers.clone();
    wstd::runtime::block_on(async move { fetch_bytes(&url, &headers).await })
}

#[cfg(target_os = "wasi")]
pub(crate) async fn get_json<T>(url: &str, headers: &Headers, query: &[(&str, &str)]) -> Result<T>
where
    T: serde::de::DeserializeOwned,
{
    let bytes = get_bytes(url, headers, query).await?;
    serde_json::from_slice::<T>(&bytes).map_err(|error| Error::SerdeError(error.to_string()))
}

/// Issue an HTTP GET on WASI, compute the lowercase hex SHA-256 digest, and store the response in
/// a temporary file on disk.
#[cfg(target_os = "wasi")]
pub(crate) async fn download_to_temp_file(
    url: &str,
    headers: &Headers,
    query: &[(&str, &str)],
    temp_dir: Option<&std::path::Path>,
) -> Result<(DownloadedArchive, String)> {
    use sha2::{Digest, Sha256};
    use std::io::Write;

    let bytes = get_bytes(url, headers, query).await?;
    let digest = checksums::format_sha256(&Sha256::digest(&bytes));
    let mut named_temp = create_temp_file(temp_dir)?;
    named_temp.write_all(&bytes)?;
    named_temp.flush()?;
    let (file, temp_path) = named_temp.into_parts();
    let archive = DownloadedArchive::from_parts(file, temp_path)?;
    Ok((archive, digest))
}

#[cfg(target_os = "wasi")]
fn build_url(url: &str, query: &[(&str, &str)]) -> String {
    if query.is_empty() {
        return url.to_string();
    }
    let separator = if url.contains('?') { "&" } else { "?" };
    let pairs = query
        .iter()
        .map(|(k, v)| [&urlencode(k), "=", &urlencode(v)].concat())
        .collect::<Vec<_>>()
        .join("&");
    [url, separator, &pairs].concat()
}

#[cfg(target_os = "wasi")]
fn urlencode(value: &str) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(value.len());
    for byte in value.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*byte as char);
            }
            other => {
                let _ = write!(out, "%{other:02X}");
            }
        }
    }
    out
}

/// Follow up to 10 redirects when fetching a URL via wstd, detecting cycles.
#[cfg(target_os = "wasi")]
async fn fetch_bytes(initial_url: &str, headers: &Headers) -> Result<Vec<u8>> {
    use std::collections::HashSet;
    use wstd::http::{Body, Client, Request};

    let mut current = initial_url.to_string();
    let mut visited: HashSet<String> = HashSet::new();
    visited.insert(current.clone());
    let client = Client::new();
    for _ in 0..10 {
        let mut builder = Request::builder().method("GET").uri(&current);
        for (name, value) in headers {
            builder = builder.header(name.as_str(), value.as_str());
        }
        let request = builder
            .body(Body::empty())
            .map_err(|error| Error::RequestError(error.to_string()))?;
        let mut response = client
            .send(request)
            .await
            .map_err(|error| Error::RequestError(error.to_string()))?;
        let status = response.status();
        if status.is_redirection() {
            let Some(location) = response
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok())
            else {
                return Err(Error::RequestError(format!(
                    "redirect status {status} without Location header",
                )));
            };
            let next = resolve_redirect(&current, location);
            if !visited.insert(next.clone()) {
                return Err(Error::RequestError(
                    ["redirect cycle detected at ", &next].concat(),
                ));
            }
            current = next;
            continue;
        }
        if !status.is_success() {
            return Err(Error::RequestError(format!(
                "request to {current} failed with status {status}",
            )));
        }
        let bytes = response
            .body_mut()
            .contents()
            .await
            .map_err(|error| Error::RequestError(error.to_string()))?
            .to_vec();
        return Ok(bytes);
    }
    Err(Error::RequestError(
        ["too many redirects starting at ", initial_url].concat(),
    ))
}

#[cfg(target_os = "wasi")]
fn resolve_redirect(base: &str, location: &str) -> String {
    if location.starts_with("http://") || location.starts_with("https://") {
        return location.to_string();
    }
    if location.starts_with('/')
        && let Some((scheme, after_scheme)) = base.split_once("://")
    {
        let authority = after_scheme
            .split_once('/')
            .map_or(after_scheme, |(authority, _)| authority);
        return [scheme, "://", authority, location].concat();
    }
    if let Some((prefix, _)) = base.rsplit_once('/') {
        [prefix, "/", location].concat()
    } else {
        location.to_string()
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    #![expect(
        clippy::panic_in_result_fn,
        reason = "tests assert HTTP results after fallible local server setup"
    )]

    use super::*;
    use std::time::Duration;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpListener;

    const TRUNCATED: &[u8] =
        b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\npar";
    const COMPLETE: &[u8] =
        b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\nfull";
    const INCOMPLETE_HEADERS: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Length:";

    async fn serve_responses(
        listener: &TcpListener,
        responses: &[&[u8]],
    ) -> std::io::Result<Vec<String>> {
        let mut requests = Vec::new();
        for response in responses {
            let (stream, _) = listener.accept().await?;
            let mut stream = BufReader::new(stream);
            let mut request = String::new();
            loop {
                let mut line = String::new();
                if stream.read_line(&mut line).await? == 0 || line == "\r\n" {
                    break;
                }
                request.push_str(&line);
            }
            requests.push(request);
            stream.get_mut().write_all(response).await?;
            stream.get_mut().shutdown().await?;
        }
        Ok(requests)
    }

    async fn fetch_responses(
        responses: &[&[u8]],
    ) -> std::result::Result<Result<Vec<u8>>, Box<dyn std::error::Error>> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}/archive", listener.local_addr()?);
        let headers = Headers::new();
        let (result, server) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(
                get_bytes(&url, &headers, &[]),
                serve_responses(&listener, responses)
            )
        })
        .await?;
        server?;
        Ok(result)
    }

    #[tokio::test]
    async fn test_retry_truncated_body() -> std::result::Result<(), Box<dyn std::error::Error>> {
        assert_eq!(fetch_responses(&[TRUNCATED, COMPLETE]).await??, b"full");
        Ok(())
    }

    #[tokio::test]
    async fn test_truncated_body_retry_limit() -> std::result::Result<(), Box<dyn std::error::Error>>
    {
        assert!(matches!(
            fetch_responses(&[TRUNCATED; 3]).await?,
            Err(Error::RequestError(_))
        ));
        Ok(())
    }

    #[tokio::test]
    async fn test_retry_incomplete_headers() -> std::result::Result<(), Box<dyn std::error::Error>>
    {
        assert_eq!(
            fetch_responses(&[INCOMPLETE_HEADERS, COMPLETE]).await??,
            b"full"
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_incomplete_headers_retry_limit()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        assert!(matches!(
            fetch_responses(&[INCOMPLETE_HEADERS; 3]).await?,
            Err(Error::RequestError(_))
        ));
        Ok(())
    }

    #[tokio::test]
    async fn test_http_error_is_not_retried() -> std::result::Result<(), Box<dyn std::error::Error>>
    {
        let response = b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
        assert!(matches!(
            fetch_responses(&[response]).await?,
            Err(Error::RequestError(_))
        ));
        Ok(())
    }

    const INTERRUPTED_ARCHIVE: &[u8] =
        b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nETag: \"v1\"\r\nConnection: close\r\n\r\nfu";

    async fn download_responses(
        temp_dir: &std::path::Path,
        responses: &[&[u8]],
    ) -> std::result::Result<
        (Result<(DownloadedArchive, String)>, Vec<String>),
        Box<dyn std::error::Error>,
    > {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}/archive.tar.gz", listener.local_addr()?);
        let headers = Headers::new();
        let (result, requests) = tokio::time::timeout(Duration::from_secs(10), async {
            tokio::join!(
                download_to_temp_file(&url, &headers, &[], Some(temp_dir)),
                serve_responses(&listener, responses)
            )
        })
        .await?;
        Ok((result, requests?))
    }

    fn assert_complete_archive(mut archive: DownloadedArchive, digest: &str) -> Result<()> {
        use sha2::{Digest, Sha256};
        use std::io::Read;

        let mut content = Vec::new();
        archive.file_mut().read_to_end(&mut content)?;
        assert_eq!(content, b"full");
        assert_eq!(digest, checksums::format_sha256(&Sha256::digest(b"full")));
        Ok(())
    }

    #[tokio::test]
    async fn test_resumed_archive_streams_and_hashes_each_byte_once()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let temp_dir = tempfile::tempdir()?;
        let interrupted_suffix = b"HTTP/1.1 206 Partial Content\r\nContent-Length: 2\r\nContent-Range: bytes 2-3/4\r\nETag: \"v1\"\r\nConnection: close\r\n\r\nl";
        let suffix = b"HTTP/1.1 206 Partial Content\r\nContent-Length: 1\r\nContent-Range: bytes 3-3/4\r\nETag: \"v1\"\r\nConnection: close\r\n\r\nl";
        let (result, requests) = download_responses(
            temp_dir.path(),
            &[INTERRUPTED_ARCHIVE, interrupted_suffix, suffix],
        )
        .await?;
        let (archive, digest) = result?;
        assert_eq!(requests.len(), 3);
        for (request, offset) in requests.iter().skip(1).zip([2, 3]) {
            let retry = request.to_ascii_lowercase();
            assert!(retry.contains(&format!("\r\nrange: bytes={offset}-\r\n")));
            assert!(retry.contains("\r\nif-range: \"v1\"\r\n"));
        }
        assert_complete_archive(archive, &digest)?;
        assert_eq!(std::fs::read_dir(temp_dir.path())?.count(), 0);
        Ok(())
    }

    #[tokio::test]
    async fn test_reject_mismatched_archive_range()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let temp_dir = tempfile::tempdir()?;
        let wrong_range = b"HTTP/1.1 206 Partial Content\r\nContent-Length: 3\r\nContent-Range: bytes 1-3/4\r\nETag: \"v1\"\r\nConnection: close\r\n\r\null";
        let changed_etag = b"HTTP/1.1 206 Partial Content\r\nContent-Length: 2\r\nContent-Range: bytes 2-3/4\r\nETag: \"v2\"\r\nConnection: close\r\n\r\nll";
        for invalid in [wrong_range.as_slice(), changed_etag.as_slice()] {
            let (result, _) =
                download_responses(temp_dir.path(), &[INTERRUPTED_ARCHIVE, invalid]).await?;
            assert!(matches!(result, Err(Error::RequestError(_))));
            assert_eq!(std::fs::read_dir(temp_dir.path())?.count(), 0);
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_restart_archive_when_server_returns_full_body()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let temp_dir = tempfile::tempdir()?;
        let weak_etag = b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nETag: W/\"v1\"\r\nConnection: close\r\n\r\nfu";
        for first in [TRUNCATED, weak_etag, INTERRUPTED_ARCHIVE] {
            let (result, requests) =
                download_responses(temp_dir.path(), &[first, COMPLETE]).await?;
            let (archive, digest) = result?;
            let retry = requests.last().ok_or("missing retry")?.to_ascii_lowercase();
            assert_eq!(retry.contains("\r\nrange:"), first == INTERRUPTED_ARCHIVE);
            assert_complete_archive(archive, &digest)?;
            assert_eq!(std::fs::read_dir(temp_dir.path())?.count(), 0);
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_download_to_temp_file_http_error_creates_no_temp_file()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let temp_dir = tempfile::tempdir()?;
        let response = b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
        let (result, _) = download_responses(temp_dir.path(), &[response]).await?;
        assert!(matches!(result, Err(Error::RequestError(_))));
        assert_eq!(std::fs::read_dir(temp_dir.path())?.count(), 0);
        Ok(())
    }

    #[tokio::test]
    async fn test_http_get_json_header_validation_and_partial_archive_errors()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        // Invalid header name and invalid header value.
        assert!(matches!(
            build_header_map(&vec![("bad header".to_string(), "ok".to_string())]),
            Err(Error::ParseError(_))
        ));
        assert!(matches!(
            build_header_map(&vec![("x-valid".to_string(), "bad\r\nval".to_string())]),
            Err(Error::ParseError(_))
        ));

        // create_temp_file(None) and DownloadedArchive::len().
        let mut tmp = create_temp_file(None)?;
        std::io::Write::write_all(&mut tmp, b"hello")?;
        let (file, temp_path) = tmp.into_parts();
        let archive = DownloadedArchive::from_parts(file, temp_path)?;
        assert_eq!(archive.len()?, 5);

        // get_json success and invalid JSON error via local TcpListener.
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}/meta.json", listener.local_addr()?);
        let headers = Headers::new();
        let ok_resp: &[u8] =
            b"HTTP/1.1 200 OK\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"val\":123}";
        let bad_resp: &[u8] =
            b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\n{{{";
        let responses = [ok_resp, bad_resp];
        let (res_ok, res_bad, server) = tokio::time::timeout(Duration::from_secs(5), async {
            let client_fut = async {
                let first: Result<serde_json::Value> = get_json(&url, &headers, &[]).await;
                let second: Result<serde_json::Value> = get_json(&url, &headers, &[]).await;
                (first, second)
            };
            let ((first, second), srv) =
                tokio::join!(client_fut, serve_responses(&listener, &responses));
            (first, second, srv)
        })
        .await?;
        server?;
        assert_eq!(res_ok?["val"], 123);
        assert!(matches!(res_bad, Err(Error::SerdeError(_))));

        // Unexpected 206 Partial Content without an existing partial download.
        let temp_dir = tempfile::tempdir()?;
        let unexpected_206 = b"HTTP/1.1 206 Partial Content\r\nContent-Length: 2\r\nContent-Range: bytes 0-1/4\r\nConnection: close\r\n\r\nfu";
        let (result, _) = download_responses(temp_dir.path(), &[unexpected_206]).await?;
        assert!(matches!(result, Err(Error::RequestError(_))));

        // PartialArchive::finish() rejects incomplete writes (`written != total`).
        let (std_file, temp_path) = create_temp_file(Some(temp_dir.path()))?.into_parts();
        let partial = PartialArchive {
            file: tokio::fs::File::from_std(std_file),
            path: temp_path,
            hasher: sha2::Sha256::default(),
            written: 3,
            total: Some(10),
            etag: None,
        };
        assert!(matches!(
            partial.finish().await,
            Err(Error::RequestError(msg)) if msg.contains("Incomplete")
        ));
        Ok(())
    }
}
