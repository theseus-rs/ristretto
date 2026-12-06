#!/usr/bin/env python3
"""Upload GitHub Release assets with SHA-256 idempotency, pacing, and rate-limit retries.

Designed to avoid GitHub's secondary rate limits when uploading hundreds of release
artifacts and to make retries of partially completed release jobs safe and fast.
"""

from __future__ import annotations

import argparse
from collections.abc import Callable
from email.utils import parsedate_to_datetime
import hashlib
import http.client
import json
import mimetypes
import os
from pathlib import Path
import random
import re
import sys
import time
from typing import Any
from urllib.error import HTTPError, URLError
from urllib.parse import quote
from urllib.request import Request, urlopen

DEFAULT_API_URL = "https://api.github.com"
DEFAULT_MIN_INTERVAL = 1.0
DEFAULT_MAX_INTERVAL = 5.0
DEFAULT_MAX_RETRIES = 8
DEFAULT_REQUEST_TIMEOUT = 60.0
DEFAULT_UPLOAD_TIMEOUT = 300.0
DEFAULT_SECONDARY_WAIT = 60.0
MAX_SECONDARY_WAIT = 480.0
MAX_TRANSIENT_WAIT = 120.0
NEXT_LINK_RE = re.compile(r'<([^>]+)>;\s*rel="next"')

RATE_LIMIT_BODY_MARKERS = (
    "secondary rate limit",
    "rate limit",
    "abuse detection",
    "please wait a few minutes",
)


class GitHubApiError(RuntimeError):
    """Non-retryable or exhausted GitHub REST API error."""

    def __init__(self, message: str, *, status: int | None = None, body: str = "") -> None:
        super().__init__(message)
        self.status = status
        self.body = body


def sha256_file(path: Path) -> str:
    """Return the lowercase SHA-256 hex digest of a file."""
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        while chunk := handle.read(1024 * 1024):
            digest.update(chunk)
    return digest.hexdigest()


def guess_content_type(path: Path) -> str:
    """Guess a MIME type suitable for the GitHub release asset upload API."""
    if path.name.endswith(".tar.xz"):
        return "application/x-xz"
    if path.name.endswith(".tar.gz"):
        return "application/gzip"
    if path.name.endswith((".sha256", ".sum", ".ps1", ".rb")):
        return "text/plain; charset=utf-8"
    if path.name.endswith(".cdx.xml"):
        return "application/xml"
    guessed, _ = mimetypes.guess_type(path.name)
    return guessed or "application/octet-stream"


def parse_next_link(link_header: str | None) -> str | None:
    """Extract the `rel="next"` URL from an HTTP Link header, if present."""
    if not link_header:
        return None
    match = NEXT_LINK_RE.search(link_header)
    return match.group(1) if match else None


def parse_retry_after(value: str | None, now_epoch: float) -> float | None:
    """Parse an HTTP Retry-After header (seconds or HTTP-date) into delay seconds."""
    if not value:
        return None
    stripped = value.strip()
    if not stripped:
        return None
    try:
        return max(float(stripped), 1.0)
    except ValueError:
        pass
    try:
        parsed = parsedate_to_datetime(stripped)
        return max(parsed.timestamp() - now_epoch, 1.0)
    except (TypeError, ValueError, OverflowError):
        return None


def is_rate_limit_error(status: int, headers: Any, body: str) -> bool:
    """Return True if an HTTP 403/429 response indicates a GitHub rate limit."""
    if status == 429:
        return True
    if status != 403:
        return False
    if headers is not None:
        if headers.get("Retry-After"):
            return True
        if headers.get("X-RateLimit-Remaining") == "0":
            return True
    lowered = body.lower()
    return any(marker in lowered for marker in RATE_LIMIT_BODY_MARKERS)


def is_already_exists_error(status: int, body: str) -> bool:
    """Return True if an HTTP 422 response indicates a release asset name collision."""
    if status != 422:
        return False
    lowered = body.lower()
    return "already_exists" in lowered or "already exists" in lowered


def compute_rate_limit_delay(
    headers: Any,
    rate_limit_attempt: int,
    now_epoch: float,
    jitter_fn: Callable[[], float],
) -> float:
    """Compute seconds to sleep after a primary or secondary rate limit response."""
    retry_after = parse_retry_after(
        headers.get("Retry-After") if headers is not None else None,
        now_epoch,
    )
    if retry_after is not None:
        return retry_after + jitter_fn()

    if headers is not None and headers.get("X-RateLimit-Remaining") == "0":
        reset_raw = headers.get("X-RateLimit-Reset")
        if reset_raw:
            try:
                reset_epoch = float(reset_raw)
                return max(reset_epoch - now_epoch + 2.0, 1.0) + jitter_fn()
            except ValueError:
                pass

    # GitHub's secondary rate-limit guidance: wait at least 60s when Retry-After
    # is absent, then back off exponentially on subsequent rate-limit hits.
    delay = min(DEFAULT_SECONDARY_WAIT * (2 ** min(rate_limit_attempt, 3)), MAX_SECONDARY_WAIT)
    return delay + jitter_fn()


def collect_files(paths: list[str]) -> list[Path]:
    """Resolve CLI file/directory arguments into a sorted, unique list of files."""
    files: list[Path] = []
    for raw in paths:
        path = Path(raw)
        if not path.exists():
            raise ValueError(f"artifact path does not exist: {raw}")
        if path.is_dir():
            for child in sorted(path.iterdir()):
                if child.is_file():
                    files.append(child)
        elif path.is_file():
            files.append(path)
        else:
            raise ValueError(f"artifact path is not a regular file or directory: {raw}")

    if not files:
        raise ValueError("no artifact files found to upload")

    seen: dict[str, Path] = {}
    for file_path in files:
        if file_path.name in seen and seen[file_path.name].resolve() != file_path.resolve():
            raise ValueError(
                f"duplicate artifact filename {file_path.name!r}: "
                f"{seen[file_path.name]} and {file_path}"
            )
        seen[file_path.name] = file_path

    return sorted(seen.values(), key=lambda item: item.name)


def asset_matches_local(asset: dict[str, Any], local_size: int, local_digest: str) -> bool:
    """Return True if a GitHub release asset is fully uploaded and matches local content."""
    if asset.get("state") != "uploaded":
        return False
    if asset.get("size") != local_size:
        return False
    remote_digest = asset.get("digest")
    if not isinstance(remote_digest, str) or not remote_digest:
        return False
    return remote_digest.lower() == local_digest.lower()


class GitHubReleaseUploader:
    """Paced, retry-aware, SHA-256-idempotent GitHub Release asset uploader."""

    def __init__(
        self,
        repo: str,
        token: str,
        *,
        api_base: str = DEFAULT_API_URL,
        min_interval: float = DEFAULT_MIN_INTERVAL,
        max_interval: float = DEFAULT_MAX_INTERVAL,
        max_retries: int = DEFAULT_MAX_RETRIES,
        request_timeout: float = DEFAULT_REQUEST_TIMEOUT,
        upload_timeout: float = DEFAULT_UPLOAD_TIMEOUT,
        sleep_fn: Callable[[float], None] = time.sleep,
        monotonic_fn: Callable[[], float] = time.monotonic,
        time_fn: Callable[[], float] = time.time,
        jitter_fn: Callable[[], float] | None = None,
        log_fn: Callable[[str], None] | None = None,
    ) -> None:
        self.repo = repo
        self.token = token
        self.api_base = api_base.rstrip("/")
        self.current_interval = max(min_interval, 0.0)
        self.max_interval = max(max_interval, self.current_interval)
        self.max_retries = max_retries
        self.request_timeout = request_timeout
        self.upload_timeout = upload_timeout
        self.sleep_fn = sleep_fn
        self.monotonic_fn = monotonic_fn
        self.time_fn = time_fn
        self.jitter_fn = jitter_fn if jitter_fn is not None else (lambda: random.uniform(0.5, 2.0))
        self.log_fn = log_fn if log_fn is not None else (lambda msg: print(msg, flush=True))
        self._last_mutation_at: float | None = None

    def _base_headers(self, extra: dict[str, str] | None = None) -> dict[str, str]:
        headers = {
            "Authorization": f"Bearer {self.token}",
            "Accept": "application/vnd.github+json",
            "X-GitHub-Api-Version": "2022-11-28",
            "User-Agent": "ristretto-release-uploader",
        }
        if extra:
            headers.update(extra)
        return headers

    def _pace_mutation(self) -> None:
        if self._last_mutation_at is not None and self.current_interval > 0.0:
            elapsed = self.monotonic_fn() - self._last_mutation_at
            remaining = self.current_interval - elapsed
            if remaining > 0.0:
                self.sleep_fn(remaining)
        self._last_mutation_at = self.monotonic_fn()

    def _request(
        self,
        method: str,
        url: str,
        *,
        json_body: dict[str, Any] | None = None,
        file_path: Path | None = None,
        extra_headers: dict[str, str] | None = None,
        mutative: bool = False,
        allow_404: bool = False,
        timeout: float | None = None,
    ) -> tuple[int, Any, bytes]:
        if json_body is not None and file_path is not None:
            raise ValueError("json_body and file_path are mutually exclusive")

        encoded_json = json.dumps(json_body).encode("utf-8") if json_body is not None else None
        effective_timeout = timeout if timeout is not None else (
            self.upload_timeout if file_path is not None else self.request_timeout
        )

        rate_limit_hits = 0
        transient_hits = 0

        for attempt in range(self.max_retries + 1):
            if mutative:
                self._pace_mutation()

            headers = self._base_headers(extra_headers)
            if encoded_json is not None:
                headers.setdefault("Content-Type", "application/json")
            elif file_path is not None:
                headers.setdefault("Content-Type", guess_content_type(file_path))
                headers["Content-Length"] = str(file_path.stat().st_size)

            try:
                if file_path is not None:
                    with file_path.open("rb") as handle:
                        req = Request(url, data=handle, headers=headers, method=method)
                        with urlopen(req, timeout=effective_timeout) as response:
                            return response.status, response.headers, response.read()
                else:
                    req = Request(url, data=encoded_json, headers=headers, method=method)
                    with urlopen(req, timeout=effective_timeout) as response:
                        return response.status, response.headers, response.read()
            except HTTPError as err:
                status = err.code
                err_headers = err.headers
                err_body_bytes = err.read() if err.fp is not None else b""
                err_body = err_body_bytes.decode("utf-8", errors="replace")

                if allow_404 and status == 404:
                    return 404, err_headers, err_body_bytes

                if is_rate_limit_error(status, err_headers, err_body):
                    if attempt >= self.max_retries:
                        raise GitHubApiError(
                            f"{method} {url} failed after {attempt + 1} attempts "
                            f"(HTTP {status}): {err_body}",
                            status=status,
                            body=err_body,
                        ) from err
                    delay = compute_rate_limit_delay(
                        err_headers,
                        rate_limit_hits,
                        self.time_fn(),
                        self.jitter_fn,
                    )
                    rate_limit_hits += 1
                    if mutative and self.current_interval > 0.0:
                        self.current_interval = min(self.current_interval * 1.5, self.max_interval)
                    self.log_fn(
                        f"Rate limit hit (HTTP {status}) on {method} {url}; "
                        f"sleeping {delay:.1f}s before retry {attempt + 1}/{self.max_retries} "
                        f"(pacing={self.current_interval:.2f}s)"
                    )
                    self.sleep_fn(delay)
                    continue

                if status in (500, 502, 503, 504):
                    if attempt >= self.max_retries:
                        raise GitHubApiError(
                            f"{method} {url} failed after {attempt + 1} attempts "
                            f"(HTTP {status}): {err_body}",
                            status=status,
                            body=err_body,
                        ) from err
                    delay = min(5.0 * (2 ** transient_hits), MAX_TRANSIENT_WAIT) + self.jitter_fn()
                    transient_hits += 1
                    self.log_fn(
                        f"Transient HTTP {status} on {method} {url}; "
                        f"sleeping {delay:.1f}s before retry {attempt + 1}/{self.max_retries}"
                    )
                    self.sleep_fn(delay)
                    continue

                raise GitHubApiError(
                    f"{method} {url} failed with HTTP {status}: {err_body}",
                    status=status,
                    body=err_body,
                ) from err
            except (URLError, TimeoutError, OSError, http.client.HTTPException) as err:
                if attempt >= self.max_retries:
                    raise GitHubApiError(
                        f"{method} {url} failed after {attempt + 1} attempts: {err}"
                    ) from err
                delay = min(5.0 * (2 ** transient_hits), MAX_TRANSIENT_WAIT) + self.jitter_fn()
                transient_hits += 1
                self.log_fn(
                    f"Network error on {method} {url}: {err}; "
                    f"sleeping {delay:.1f}s before retry {attempt + 1}/{self.max_retries}"
                )
                self.sleep_fn(delay)

        raise GitHubApiError(f"{method} {url} exhausted retries")

    def find_release_by_tag(self, tag: str) -> dict[str, Any]:
        """Look up a published or draft GitHub Release matching `tag`."""
        direct_url = f"{self.api_base}/repos/{self.repo}/releases/tags/{quote(tag, safe='')}"
        status, _, body = self._request("GET", direct_url, allow_404=True)
        if status == 200:
            return json.loads(body.decode("utf-8"))

        # `/releases/tags/{tag}` returns 404 for draft releases; paginate `/releases`.
        matches: list[dict[str, Any]] = []
        next_url: str | None = f"{self.api_base}/repos/{self.repo}/releases?per_page=100"
        while next_url:
            _, headers, page_body = self._request("GET", next_url)
            releases = json.loads(page_body.decode("utf-8"))
            for release in releases:
                if release.get("tag_name") == tag:
                    matches.append(release)
            next_url = parse_next_link(headers.get("Link") if headers is not None else None)

        if not matches:
            raise GitHubApiError(f"release not found for tag {tag!r} in {self.repo}")
        if len(matches) > 1:
            ids = [str(item.get("id")) for item in matches]
            raise GitHubApiError(
                f"multiple releases found for tag {tag!r} in {self.repo}: {', '.join(ids)}"
            )
        return matches[0]

    def list_assets(self, release_id: int) -> dict[str, list[dict[str, Any]]]:
        """Return all assets currently attached to `release_id`, grouped by asset name."""
        by_name: dict[str, list[dict[str, Any]]] = {}
        next_url: str | None = (
            f"{self.api_base}/repos/{self.repo}/releases/{release_id}/assets?per_page=100"
        )
        while next_url:
            _, headers, body = self._request("GET", next_url)
            assets = json.loads(body.decode("utf-8"))
            for asset in assets:
                by_name.setdefault(asset["name"], []).append(asset)
            next_url = parse_next_link(headers.get("Link") if headers is not None else None)
        return by_name

    def delete_asset(self, asset_id: int) -> None:
        """Delete a single release asset (ignoring 404 if already removed)."""
        url = f"{self.api_base}/repos/{self.repo}/releases/assets/{asset_id}"
        self._request("DELETE", url, mutative=True, allow_404=True)

    def _upload_single_file(
        self,
        release_id: int,
        upload_base_url: str,
        file_path: Path,
        local_size: int,
        local_digest: str,
    ) -> None:
        upload_url = f"{upload_base_url}?name={quote(file_path.name, safe='')}"
        for collision_attempt in range(3):
            try:
                _, _, body = self._request(
                    "POST",
                    upload_url,
                    file_path=file_path,
                    mutative=True,
                )
            except GitHubApiError as err:
                # Recover if an earlier timed-out/5xx upload left a starter or completed asset.
                if err.status == 422 and is_already_exists_error(err.status, err.body):
                    refreshed = self.list_assets(release_id).get(file_path.name, [])
                    if (
                        len(refreshed) == 1
                        and asset_matches_local(refreshed[0], local_size, local_digest)
                    ):
                        self.log_fn(
                            f"  verified existing uploaded asset after 422: {file_path.name}"
                        )
                        return
                    if collision_attempt >= 2:
                        raise
                    for stale in refreshed:
                        self.log_fn(
                            f"  removing conflicting asset {file_path.name} "
                            f"(id={stale['id']}, state={stale.get('state')})"
                        )
                        self.delete_asset(stale["id"])
                    continue
                raise

            uploaded = json.loads(body.decode("utf-8")) if body else {}
            if uploaded.get("state") not in (None, "uploaded"):
                raise GitHubApiError(
                    f"uploaded asset {file_path.name!r} has unexpected state "
                    f"{uploaded.get('state')!r}"
                )
            remote_digest = uploaded.get("digest")
            if isinstance(remote_digest, str) and remote_digest.lower() != local_digest.lower():
                raise GitHubApiError(
                    f"uploaded asset {file_path.name!r} digest mismatch: "
                    f"expected {local_digest}, got {remote_digest}"
                )
            return

    def publish_release(
        self,
        release_id: int,
        *,
        target_commitish: str | None = None,
        prerelease: bool = False,
    ) -> dict[str, Any]:
        """Undraft a release and optionally set target_commitish and prerelease."""
        payload: dict[str, Any] = {"draft": False}
        if target_commitish:
            payload["target_commitish"] = target_commitish
        if prerelease:
            payload["prerelease"] = True
        url = f"{self.api_base}/repos/{self.repo}/releases/{release_id}"
        _, _, body = self._request("PATCH", url, json_body=payload, mutative=True)
        return json.loads(body.decode("utf-8"))

    def sync_assets(
        self,
        tag: str,
        files: list[Path],
        *,
        publish: bool = False,
        target_commitish: str | None = None,
        prerelease: bool = False,
        dry_run: bool = False,
    ) -> dict[str, int]:
        """Reconcile local files onto a GitHub Release and optionally publish it."""
        release = self.find_release_by_tag(tag)
        release_id = int(release["id"])
        upload_base_url = release["upload_url"].split("{", 1)[0]
        existing = self.list_assets(release_id)
        existing_count = sum(len(items) for items in existing.values())

        self.log_fn(
            f"Release {tag} (id={release_id}, draft={release.get('draft')}): "
            f"{len(files)} local artifact(s), {existing_count} existing remote asset(s)"
        )

        counts = {"uploaded": 0, "replaced": 0, "skipped": 0}
        total = len(files)

        for index, file_path in enumerate(files, start=1):
            local_size = file_path.stat().st_size
            local_digest = f"sha256:{sha256_file(file_path)}"
            remote_assets = existing.get(file_path.name, [])

            if (
                len(remote_assets) == 1
                and asset_matches_local(remote_assets[0], local_size, local_digest)
            ):
                counts["skipped"] += 1
                self.log_fn(f"[{index}/{total}] skip (unchanged): {file_path.name}")
                continue

            if remote_assets:
                action = "replace"
                reasons = ", ".join(
                    f"id={item['id']} state={item.get('state')} size={item.get('size')}"
                    for item in remote_assets
                )
                self.log_fn(
                    f"[{index}/{total}] replace ({reasons}): "
                    f"{file_path.name} ({local_size} bytes)"
                )
                if not dry_run:
                    for stale in remote_assets:
                        self.delete_asset(int(stale["id"]))
            else:
                action = "upload"
                self.log_fn(
                    f"[{index}/{total}] upload: {file_path.name} ({local_size} bytes)"
                )

            if not dry_run:
                self._upload_single_file(
                    release_id,
                    upload_base_url,
                    file_path,
                    local_size,
                    local_digest,
                )

            if action == "replace":
                counts["replaced"] += 1
            else:
                counts["uploaded"] += 1

        if publish:
            self.log_fn(
                f"Publishing release {tag} (id={release_id}, "
                f"target_commitish={target_commitish!r}, prerelease={prerelease})"
            )
            if not dry_run:
                self.publish_release(
                    release_id,
                    target_commitish=target_commitish,
                    prerelease=prerelease,
                )

        self.log_fn(
            f"Finished release {tag}: uploaded={counts['uploaded']}, "
            f"replaced={counts['replaced']}, skipped={counts['skipped']}"
        )
        return counts


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--repo",
        default=os.environ.get("GITHUB_REPOSITORY"),
        required=not os.environ.get("GITHUB_REPOSITORY"),
        help="GitHub repository in owner/name format (defaults to $GITHUB_REPOSITORY).",
    )
    parser.add_argument(
        "--tag",
        required=True,
        help="GitHub Release tag name.",
    )
    parser.add_argument(
        "--api-url",
        default=os.environ.get("GITHUB_API_URL", DEFAULT_API_URL),
        help="GitHub REST API base URL.",
    )
    parser.add_argument(
        "--publish",
        action="store_true",
        help="Undraft the release after all assets are verified uploaded.",
    )
    parser.add_argument(
        "--target-commitish",
        default=None,
        help="Commit SHA or branch to pass when publishing the release.",
    )
    parser.add_argument(
        "--prerelease",
        action="store_true",
        help="Mark the release as a prerelease when publishing.",
    )
    parser.add_argument(
        "--min-interval",
        type=float,
        default=DEFAULT_MIN_INTERVAL,
        help="Minimum seconds between mutative GitHub API requests (default: 1.0).",
    )
    parser.add_argument(
        "--max-retries",
        type=int,
        default=DEFAULT_MAX_RETRIES,
        help="Maximum retry attempts per API call on rate limits or transient errors.",
    )
    parser.add_argument(
        "--dry-run",
        action="store_true",
        help="Inspect remote release assets and report planned actions without mutating.",
    )
    parser.add_argument(
        "paths",
        nargs="+",
        help="Artifact files or directories containing artifact files to upload.",
    )
    return parser.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    args = parse_args(argv)
    token = os.environ.get("GH_TOKEN") or os.environ.get("GITHUB_TOKEN")
    if not token:
        print("Error: GH_TOKEN or GITHUB_TOKEN must be set.", file=sys.stderr)
        return 1

    try:
        files = collect_files(args.paths)
        uploader = GitHubReleaseUploader(
            args.repo,
            token,
            api_base=args.api_url,
            min_interval=args.min_interval,
            max_retries=args.max_retries,
        )
        uploader.sync_assets(
            args.tag,
            files,
            publish=args.publish,
            target_commitish=args.target_commitish,
            prerelease=args.prerelease,
            dry_run=args.dry_run,
        )
    except (GitHubApiError, ValueError) as err:
        print(f"Error: {err}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
