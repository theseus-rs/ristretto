from __future__ import annotations

import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import sys
import tempfile
import threading
import unittest
from urllib.parse import parse_qs, urlparse

sys.path.insert(0, str(Path(__file__).resolve().parent))
import upload_release_assets as uploader_mod


class FakeGitHubState:
    """In-memory GitHub Releases REST/upload API mock with fault injection."""

    def __init__(self, base_url: str) -> None:
        self.base_url = base_url
        self.releases: list[dict] = []
        self.assets: dict[int, dict[int, dict]] = {}
        self.next_asset_id = 1000
        self.requests: list[tuple[str, str]] = []
        self.faults: list[dict] = []
        self.page_size_override: int | None = None
        self.lock = threading.Lock()

    def add_release(
        self,
        release_id: int,
        tag_name: str,
        *,
        draft: bool = True,
        prerelease: bool = False,
        target_commitish: str = "main",
    ) -> dict:
        release = {
            "id": release_id,
            "tag_name": tag_name,
            "draft": draft,
            "prerelease": prerelease,
            "target_commitish": target_commitish,
            "upload_url": f"{self.base_url}/uploads/repos/acme/app/releases/{release_id}/assets{{?name,label}}",
        }
        self.releases.append(release)
        self.assets.setdefault(release_id, {})
        return release

    def add_asset(
        self,
        release_id: int,
        name: str,
        content: bytes,
        *,
        state: str = "uploaded",
        digest: str | None = "AUTO",
    ) -> dict:
        asset_id = self.next_asset_id
        self.next_asset_id += 1
        actual_digest = (
            f"sha256:{hashlib.sha256(content).hexdigest()}"
            if digest == "AUTO"
            else digest
        )
        asset = {
            "id": asset_id,
            "name": name,
            "size": len(content),
            "state": state,
            "digest": actual_digest,
            "content": content,
        }
        self.assets.setdefault(release_id, {})[asset_id] = asset
        return asset

    def pop_fault(self, method: str, path: str) -> dict | None:
        for index, fault in enumerate(self.faults):
            if fault["method"] == method and fault["path_contains"] in path:
                return self.faults.pop(index)
        return None


def start_fake_github() -> tuple[ThreadingHTTPServer, FakeGitHubState]:
    state_holder: dict[str, FakeGitHubState] = {}

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, format: str, *args: object) -> None:  # noqa: A002
            pass

        def _send_json(self, status: int, payload: object, headers: dict[str, str] | None = None) -> None:
            encoded = json.dumps(payload).encode("utf-8")
            self.send_response(status)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(encoded)))
            if headers:
                for key, value in headers.items():
                    self.send_header(key, value)
            self.end_headers()
            self.wfile.write(encoded)

        def _send_fault(self, fault: dict) -> None:
            body = fault.get("body", "{}")
            encoded = body.encode("utf-8") if isinstance(body, str) else json.dumps(body).encode("utf-8")
            self.send_response(fault["status"])
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(encoded)))
            for key, value in fault.get("headers", {}).items():
                self.send_header(key, value)
            self.end_headers()
            self.wfile.write(encoded)

        def _read_body(self) -> bytes:
            length = int(self.headers.get("Content-Length", "0"))
            return self.rfile.read(length) if length > 0 else b""

        def do_GET(self) -> None:  # noqa: N802
            state = state_holder["state"]
            parsed = urlparse(self.path)
            with state.lock:
                state.requests.append(("GET", self.path))
                fault = state.pop_fault("GET", self.path)
                if fault:
                    self._send_fault(fault)
                    return

                # GET /repos/acme/app/releases/tags/<tag>
                if parsed.path.startswith("/repos/acme/app/releases/tags/"):
                    tag = parsed.path.rsplit("/", 1)[-1]
                    for rel in state.releases:
                        if rel["tag_name"] == tag and not rel["draft"]:
                            self._send_json(200, rel)
                            return
                    self._send_json(404, {"message": "Not Found"})
                    return

                # GET /repos/acme/app/releases
                if parsed.path == "/repos/acme/app/releases":
                    query = parse_qs(parsed.query)
                    page = int(query.get("page", ["1"])[0])
                    per_page = state.page_size_override or int(query.get("per_page", ["100"])[0])
                    start = (page - 1) * per_page
                    chunk = state.releases[start : start + per_page]
                    headers: dict[str, str] = {}
                    if start + per_page < len(state.releases):
                        next_url = f"{state.base_url}/repos/acme/app/releases?per_page={per_page}&page={page + 1}"
                        headers["Link"] = f'<{next_url}>; rel="next"'
                    self._send_json(200, chunk, headers)
                    return

                # GET /repos/acme/app/releases/<id>/assets
                parts = parsed.path.strip("/").split("/")
                if len(parts) == 6 and parts[:4] == ["repos", "acme", "app", "releases"] and parts[5] == "assets":
                    release_id = int(parts[4])
                    query = parse_qs(parsed.query)
                    page = int(query.get("page", ["1"])[0])
                    per_page = state.page_size_override or int(query.get("per_page", ["100"])[0])
                    all_assets = [
                        {k: v for k, v in asset.items() if k != "content"}
                        for asset in state.assets.get(release_id, {}).values()
                    ]
                    start = (page - 1) * per_page
                    chunk = all_assets[start : start + per_page]
                    headers = {}
                    if start + per_page < len(all_assets):
                        next_url = (
                            f"{state.base_url}/repos/acme/app/releases/{release_id}/assets"
                            f"?per_page={per_page}&page={page + 1}"
                        )
                        headers["Link"] = f'<{next_url}>; rel="next"'
                    self._send_json(200, chunk, headers)
                    return

            self._send_json(404, {"message": "Not Found"})

        def do_POST(self) -> None:  # noqa: N802
            state = state_holder["state"]
            body = self._read_body()
            parsed = urlparse(self.path)
            with state.lock:
                state.requests.append(("POST", self.path))
                fault = state.pop_fault("POST", self.path)
                if fault:
                    if fault.get("side_effect_asset"):
                        side = fault["side_effect_asset"]
                        state.add_asset(
                            side["release_id"],
                            side["name"],
                            side["content"],
                            state=side.get("state", "uploaded"),
                        )
                    self._send_fault(fault)
                    return

                parts = parsed.path.strip("/").split("/")
                if (
                    len(parts) == 7
                    and parts[:5] == ["uploads", "repos", "acme", "app", "releases"]
                    and parts[6] == "assets"
                ):
                    release_id = int(parts[5])
                    name = parse_qs(parsed.query)["name"][0]
                    existing = [
                        asset
                        for asset in state.assets.get(release_id, {}).values()
                        if asset["name"] == name
                    ]
                    if existing:
                        self._send_json(
                            422,
                            {
                                "message": "Validation Failed",
                                "errors": [{"resource": "ReleaseAsset", "code": "already_exists", "field": "name"}],
                            },
                        )
                        return
                    created = state.add_asset(release_id, name, body)
                    payload = {k: v for k, v in created.items() if k != "content"}
                    self._send_json(201, payload)
                    return

            self._send_json(404, {"message": "Not Found"})

        def do_DELETE(self) -> None:  # noqa: N802
            state = state_holder["state"]
            parsed = urlparse(self.path)
            with state.lock:
                state.requests.append(("DELETE", self.path))
                fault = state.pop_fault("DELETE", self.path)
                if fault:
                    self._send_fault(fault)
                    return

                parts = parsed.path.strip("/").split("/")
                if len(parts) == 6 and parts[:5] == ["repos", "acme", "app", "releases", "assets"]:
                    asset_id = int(parts[5])
                    for release_assets in state.assets.values():
                        if asset_id in release_assets:
                            del release_assets[asset_id]
                            self.send_response(204)
                            self.end_headers()
                            return
                    self._send_json(404, {"message": "Not Found"})
                    return

            self._send_json(404, {"message": "Not Found"})

        def do_PATCH(self) -> None:  # noqa: N802
            state = state_holder["state"]
            body = json.loads(self._read_body().decode("utf-8"))
            parsed = urlparse(self.path)
            with state.lock:
                state.requests.append(("PATCH", self.path))
                fault = state.pop_fault("PATCH", self.path)
                if fault:
                    self._send_fault(fault)
                    return

                parts = parsed.path.strip("/").split("/")
                if len(parts) == 5 and parts[:4] == ["repos", "acme", "app", "releases"]:
                    release_id = int(parts[4])
                    for rel in state.releases:
                        if rel["id"] == release_id:
                            rel.update(body)
                            self._send_json(200, rel)
                            return

            self._send_json(404, {"message": "Not Found"})

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    port = server.server_address[1]
    state = FakeGitHubState(f"http://127.0.0.1:{port}")
    state_holder["state"] = state
    thread = threading.Thread(target=server.serve_forever, kwargs={"poll_interval": 0.01}, daemon=True)
    thread.start()
    return server, state


class UploadReleaseAssetsTests(unittest.TestCase):
    def setUp(self) -> None:
        self.server, self.state = start_fake_github()
        self.tempdir = tempfile.TemporaryDirectory()
        self.root = Path(self.tempdir.name)
        self.clock = 1000.0
        self.sleeps: list[float] = []
        self.logs: list[str] = []

    def tearDown(self) -> None:
        self.server.shutdown()
        self.server.server_close()
        self.tempdir.cleanup()

    def _sleep(self, seconds: float) -> None:
        self.sleeps.append(seconds)
        self.clock += seconds

    def _make_uploader(self, *, min_interval: float = 0.0, max_retries: int = 5) -> uploader_mod.GitHubReleaseUploader:
        return uploader_mod.GitHubReleaseUploader(
            "acme/app",
            "test-token",
            api_base=self.state.base_url,
            min_interval=min_interval,
            max_retries=max_retries,
            sleep_fn=self._sleep,
            monotonic_fn=lambda: self.clock,
            time_fn=lambda: self.clock,
            jitter_fn=lambda: 0.0,
            log_fn=self.logs.append,
        )

    def _write(self, name: str, data: bytes) -> Path:
        path = self.root / name
        path.write_bytes(data)
        return path

    def test_skips_matching_replaces_stale_or_starter_and_uploads_new_on_draft(self) -> None:
        # Put the target draft on page 2 to verify pagination across /releases and /assets.
        self.state.page_size_override = 1
        self.state.add_release(10, "v0.35.0", draft=False)
        release = self.state.add_release(20, "v0.36.0", draft=True)

        unchanged = self._write("a-unchanged.txt", b"same content")
        stale = self._write("b-stale.txt", b"new content")
        starter = self._write("c-starter.bin", b"complete bytes")
        fresh = self._write("d-empty.sha256", b"")

        self.state.add_asset(20, unchanged.name, b"same content", state="uploaded")
        self.state.add_asset(20, stale.name, b"old content", state="uploaded")
        self.state.add_asset(20, starter.name, b"partial", state="starter")

        uploader = self._make_uploader(min_interval=1.0)
        counts = uploader.sync_assets(
            "v0.36.0",
            uploader_mod.collect_files([str(self.root)]),
            publish=True,
            target_commitish="deadbeef",
            prerelease=False,
        )

        self.assertEqual(counts, {"uploaded": 1, "replaced": 2, "skipped": 1})
        self.assertFalse(release["draft"])
        self.assertFalse(release["prerelease"])
        self.assertEqual(release["target_commitish"], "deadbeef")

        remote = {a["name"]: a for a in self.state.assets[20].values()}
        self.assertEqual(set(remote.keys()), {unchanged.name, stale.name, starter.name, fresh.name})
        self.assertEqual(remote[stale.name]["content"], b"new content")
        self.assertEqual(remote[starter.name]["content"], b"complete bytes")
        self.assertEqual(remote[fresh.name]["content"], b"")
        # Pacing enforced between consecutive mutative requests (2 DELETE + 3 POST + 1 PATCH = 6 => 5 sleeps).
        self.assertEqual(self.sleeps, [1.0, 1.0, 1.0, 1.0, 1.0])

    def test_secondary_rate_limit_retries_with_backoff_and_adaptive_pacing(self) -> None:
        self.state.add_release(30, "v0.36.0", draft=True)
        f1 = self._write("a.bin", b"one")
        f2 = self._write("b.bin", b"two")

        # First POST gets HTTP 403 secondary rate limit with no Retry-After header;
        # second attempt gets HTTP 429 with explicit Retry-After: 15.
        self.state.faults.append(
            {
                "method": "POST",
                "path_contains": "name=a.bin",
                "status": 403,
                "body": "You have exceeded a secondary rate limit. Please wait a few minutes before you try again.",
            }
        )
        self.state.faults.append(
            {
                "method": "POST",
                "path_contains": "name=a.bin",
                "status": 429,
                "headers": {"Retry-After": "15"},
                "body": "rate limit exceeded",
            }
        )

        uploader = self._make_uploader(min_interval=1.0)
        counts = uploader.sync_assets("v0.36.0", [f1, f2])

        self.assertEqual(counts, {"uploaded": 2, "replaced": 0, "skipped": 0})
        # Backoff sleeps: 60s (403 no Retry-After) + 15s (429 Retry-After) + pacing 2.25s before b.bin.
        self.assertEqual(self.sleeps, [60.0, 15.0, 2.25])
        self.assertAlmostEqual(uploader.current_interval, 2.25)

    def test_primary_rate_limit_respects_reset_header(self) -> None:
        self.state.add_release(31, "v0.36.0", draft=True)
        f1 = self._write("a.bin", b"one")
        self.state.faults.append(
            {
                "method": "POST",
                "path_contains": "name=a.bin",
                "status": 403,
                "headers": {
                    "X-RateLimit-Remaining": "0",
                    "X-RateLimit-Reset": str(int(self.clock + 42)),
                },
                "body": "API rate limit exceeded",
            }
        )

        uploader = self._make_uploader(min_interval=0.0)
        uploader.sync_assets("v0.36.0", [f1])
        self.assertEqual(self.sleeps, [44.0])

    def test_non_rate_limit_403_fails_fast_without_retrying(self) -> None:
        self.state.add_release(32, "v0.36.0", draft=True)
        f1 = self._write("a.bin", b"one")
        self.state.faults.append(
            {
                "method": "POST",
                "path_contains": "name=a.bin",
                "status": 403,
                "body": '{"message":"Resource not accessible by integration"}',
            }
        )

        uploader = self._make_uploader(min_interval=0.0)
        with self.assertRaises(uploader_mod.GitHubApiError) as ctx:
            uploader.sync_assets("v0.36.0", [f1])
        self.assertEqual(ctx.exception.status, 403)
        self.assertEqual(self.sleeps, [])

    def test_recovers_from_502_leaving_starter_asset_then_422(self) -> None:
        self.state.add_release(33, "v0.36.0", draft=True)
        f1 = self._write("a.bin", b"payload-ok")

        # First POST fails with 502 AFTER creating a broken starter asset server-side.
        self.state.faults.append(
            {
                "method": "POST",
                "path_contains": "name=a.bin",
                "status": 502,
                "body": "Bad Gateway",
                "side_effect_asset": {
                    "release_id": 33,
                    "name": "a.bin",
                    "content": b"truncated",
                    "state": "starter",
                },
            }
        )

        uploader = self._make_uploader(min_interval=0.0)
        counts = uploader.sync_assets("v0.36.0", [f1])

        self.assertEqual(counts, {"uploaded": 1, "replaced": 0, "skipped": 0})
        remote = list(self.state.assets[33].values())
        self.assertEqual(len(remote), 1)
        self.assertEqual(remote[0]["state"], "uploaded")
        self.assertEqual(remote[0]["content"], b"payload-ok")

    def test_recovers_from_502_when_server_actually_completed_upload(self) -> None:
        self.state.add_release(34, "v0.36.0", draft=True)
        f1 = self._write("a.bin", b"payload-ok")

        # First POST fails with 502 AFTER GitHub finished saving the exact asset.
        self.state.faults.append(
            {
                "method": "POST",
                "path_contains": "name=a.bin",
                "status": 502,
                "body": "Bad Gateway",
                "side_effect_asset": {
                    "release_id": 34,
                    "name": "a.bin",
                    "content": b"payload-ok",
                    "state": "uploaded",
                },
            }
        )

        uploader = self._make_uploader(min_interval=0.0)
        counts = uploader.sync_assets("v0.36.0", [f1])

        self.assertEqual(counts, {"uploaded": 1, "replaced": 0, "skipped": 0})
        # Should NOT delete and re-upload once the 422 check confirms matching SHA-256.
        delete_requests = [req for req in self.state.requests if req[0] == "DELETE"]
        self.assertEqual(delete_requests, [])

    def test_collect_files_rejects_duplicate_basenames_and_missing_paths(self) -> None:
        sub1 = self.root / "dir1"
        sub2 = self.root / "dir2"
        sub1.mkdir()
        sub2.mkdir()
        p1 = sub1 / "dup.txt"
        p2 = sub2 / "dup.txt"
        p1.write_bytes(b"1")
        p2.write_bytes(b"2")

        with self.assertRaisesRegex(ValueError, "duplicate artifact filename"):
            uploader_mod.collect_files([str(p1), str(p2)])

        with self.assertRaisesRegex(ValueError, "does not exist"):
            uploader_mod.collect_files([str(self.root / "missing.txt")])

    def test_publish_prerelease_retries_rate_limit_and_sets_prerelease_flag(self) -> None:
        release = self.state.add_release(35, "v0.36.0-rc.1", draft=True, prerelease=False)
        f1 = self._write("a.bin", b"rc-payload")
        self.state.faults.append(
            {
                "method": "PATCH",
                "path_contains": "/releases/35",
                "status": 403,
                "headers": {"Retry-After": "Thu, 01 Jan 1970 00:17:00 GMT"},
                "body": "You have exceeded a secondary rate limit.",
            }
        )

        uploader = self._make_uploader(min_interval=0.0)
        counts = uploader.sync_assets(
            "v0.36.0-rc.1",
            [f1],
            publish=True,
            target_commitish="cafebabe",
            prerelease=True,
        )

        self.assertEqual(counts, {"uploaded": 1, "replaced": 0, "skipped": 0})
        self.assertFalse(release["draft"])
        self.assertTrue(release["prerelease"])
        self.assertEqual(release["target_commitish"], "cafebabe")
        # 1970-01-01 00:17:00 GMT = epoch 1020; clock starts at 1000 => 20s wait.
        self.assertEqual(self.sleeps, [20.0])

    def test_dry_run_makes_no_mutative_requests(self) -> None:
        release = self.state.add_release(36, "v0.36.0", draft=True)
        f1 = self._write("a.bin", b"one")
        f2 = self._write("b.bin", b"two")
        self.state.add_asset(36, f1.name, b"old", state="uploaded")

        uploader = self._make_uploader(min_interval=1.0)
        counts = uploader.sync_assets("v0.36.0", [f1, f2], publish=True, dry_run=True)

        self.assertEqual(counts, {"uploaded": 1, "replaced": 1, "skipped": 0})
        self.assertTrue(release["draft"])
        mutative = [req for req in self.state.requests if req[0] in ("POST", "DELETE", "PATCH")]
        self.assertEqual(mutative, [])
        self.assertEqual(self.sleeps, [])


class ReleaseWorkflowGuardTests(unittest.TestCase):
    repo_root = Path(__file__).resolve().parents[2]

    def test_dist_config_preserves_manual_release_workflow(self) -> None:
        dist_config = (self.repo_root / "dist-workspace.toml").read_text(encoding="utf-8")
        self.assertRegex(dist_config, r'allow-dirty\s*=\s*\[[^\]]*"ci"')

    def test_release_workflow_uses_resilient_uploader_not_raw_gh_release_upload(self) -> None:
        workflow = (self.repo_root / ".github/workflows/release.yml").read_text(encoding="utf-8")
        self.assertIn("python3 .github/scripts/upload_release_assets.py", workflow)
        self.assertNotIn("gh release upload", workflow)
        self.assertIn("overwrite: true", workflow)


if __name__ == "__main__":
    unittest.main()
