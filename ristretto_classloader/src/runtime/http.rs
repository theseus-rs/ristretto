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

/// Issue an HTTP GET, streaming chunks into a temporary file on disk while computing its lowercase
/// hex SHA-256 digest.
///
/// Transient network and body errors are retried up to twice; any partially written file from a
/// failed attempt is dropped and unlinked before retrying.
#[cfg(not(target_family = "wasm"))]
pub(crate) async fn download_to_temp_file(
    url: &str,
    headers: &Headers,
    query: &[(&str, &str)],
    temp_dir: Option<&std::path::Path>,
) -> Result<(DownloadedArchive, String)> {
    use sha2::{Digest, Sha256};
    use tokio::io::AsyncWriteExt;

    enum AttemptError {
        Reqwest(reqwest::Error),
        Io(std::io::Error),
        Other(Error),
    }

    let header_map = build_header_map(headers)?;
    let client = crate::tls::reqwest_client()?;
    let mut retries = 0u32;
    loop {
        let attempt = async {
            let mut response = client
                .get(url)
                .headers(header_map.clone())
                .query(query)
                .send()
                .await
                .map_err(AttemptError::Reqwest)?
                .error_for_status()
                .map_err(AttemptError::Reqwest)?;

            let named_temp = create_temp_file(temp_dir).map_err(AttemptError::Io)?;
            let (std_file, temp_path) = named_temp.into_parts();
            let mut async_file = tokio::fs::File::from_std(std_file);
            let mut hasher = Sha256::new();

            while let Some(chunk) = response.chunk().await.map_err(AttemptError::Reqwest)? {
                hasher.update(&chunk);
                async_file
                    .write_all(&chunk)
                    .await
                    .map_err(AttemptError::Io)?;
            }
            async_file.flush().await.map_err(AttemptError::Io)?;
            let std_file = async_file.into_std().await;
            let archive =
                DownloadedArchive::from_parts(std_file, temp_path).map_err(AttemptError::Other)?;
            let digest = checksums::format_sha256(&hasher.finalize());
            Ok((archive, digest))
        }
        .await;

        match attempt {
            Ok(result) => return Ok(result),
            Err(AttemptError::Reqwest(error))
                if retries < 2 && is_retryable_reqwest_error(&error) =>
            {
                retries += 1;
                tracing::warn!(%error, retries, "Retrying runtime download");
                tokio::time::sleep(std::time::Duration::from_secs(u64::from(retries))).await;
            }
            Err(AttemptError::Reqwest(error)) => return Err(error.into()),
            Err(AttemptError::Io(error)) => return Err(error.into()),
            Err(AttemptError::Other(error)) => return Err(error),
        }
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

    async fn serve_responses(listener: &TcpListener, responses: &[&[u8]]) -> std::io::Result<()> {
        for response in responses {
            let (stream, _) = listener.accept().await?;
            let mut stream = BufReader::new(stream);
            loop {
                let mut line = String::new();
                if stream.read_line(&mut line).await? == 0 || line == "\r\n" {
                    break;
                }
            }
            stream.get_mut().write_all(response).await?;
            stream.get_mut().shutdown().await?;
        }
        Ok(())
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

    #[tokio::test]
    async fn test_download_to_temp_file_streams_and_hashes_with_retry()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        use sha2::{Digest, Sha256};
        use std::io::Read;

        let temp_dir = tempfile::tempdir()?;
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}/archive.tar.gz", listener.local_addr()?);
        let headers = Headers::new();
        let responses = [TRUNCATED, COMPLETE];
        let (result, server) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(
                download_to_temp_file(&url, &headers, &[], Some(temp_dir.path())),
                serve_responses(&listener, &responses)
            )
        })
        .await?;
        server?;

        let (mut archive, digest) = result?;
        let expected_digest = checksums::format_sha256(&Sha256::digest(b"full"));
        assert_eq!(digest, expected_digest);
        let mut content = Vec::new();
        archive.file_mut().read_to_end(&mut content)?;
        assert_eq!(content, b"full");

        // Dropping the DownloadedArchive must clean up the temp file, and the failed retry must
        // not have leaked a partial temp file either.
        drop(archive);
        assert_eq!(std::fs::read_dir(temp_dir.path())?.count(), 0);
        Ok(())
    }

    #[tokio::test]
    async fn test_download_to_temp_file_http_error_creates_no_temp_file()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let temp_dir = tempfile::tempdir()?;
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}/missing.tar.gz", listener.local_addr()?);
        let headers = Headers::new();
        let responses = [
            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".as_slice(),
        ];
        let (result, server) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(
                download_to_temp_file(&url, &headers, &[], Some(temp_dir.path())),
                serve_responses(&listener, &responses)
            )
        })
        .await?;
        server?;

        assert!(matches!(result, Err(Error::RequestError(_))));
        assert_eq!(std::fs::read_dir(temp_dir.path())?.count(), 0);
        Ok(())
    }
}
