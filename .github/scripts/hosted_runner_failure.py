"""Identify main runs blocked exclusively by GitHub-hosted runner failures."""

import json
import os
import subprocess


def api(path: str) -> list:
    endpoint = f"repos/{os.environ['GITHUB_REPOSITORY']}/{path}?per_page=100"
    pages = subprocess.check_output(["gh", "api", "--paginate", "--slurp", endpoint])
    return json.loads(pages)


def runner_failure(job: dict) -> bool:
    if job["conclusion"] not in ("failure", "cancelled"):
        return False
    if any(step["conclusion"] == "failure" for step in job["steps"]):
        return False

    for page in api(f"check-runs/{job['id']}/annotations"):
        for annotation in page:
            if annotation["path"] != ".github" or annotation["annotation_level"] != "failure":
                continue
            message = annotation["message"]
            if message.startswith("The hosted runner lost communication with the server."):
                return True
            if not job["steps"] and message.startswith(
                "The job was not acquired by Runner of type hosted"
            ):
                return True
    return False


def should_retry(run_id: str) -> bool:
    # The final gate reports upstream failures and is rerun with its dependencies.
    failures = [
        job
        for page in api(f"actions/runs/{run_id}/attempts/1/jobs")
        for job in page["jobs"]
        if job["conclusion"] not in ("success", "skipped")
        and not (job["name"] in ("CI", "Conformance") and job["conclusion"] == "failure")
    ]
    return bool(failures) and all(map(runner_failure, failures))


if __name__ == "__main__":
    print(f"retry={str(should_retry(os.environ['RUN_ID'])).lower()}")
