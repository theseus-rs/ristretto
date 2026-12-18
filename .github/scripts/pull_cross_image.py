"""Retry the image download without repeating a cross build or release upload."""

from pathlib import Path
import subprocess
import sys
import time
import tomllib


def pull_image(target: str) -> None:
    with Path("Cross.toml").open("rb") as config:
        image = tomllib.load(config)["target"].get(target, {}).get("image")
    if not image:
        # Let cross select its default image for this target.
        return

    for attempt in range(1, 4):
        try:
            subprocess.run(["docker", "pull", image], check=True, timeout=300)
            return
        except (subprocess.CalledProcessError, subprocess.TimeoutExpired):
            if attempt == 3:
                raise
            delay = 5 * attempt
            print(f"Pulling {image} failed, retrying in {delay}s", flush=True)
            time.sleep(delay)


if __name__ == "__main__":
    pull_image(sys.argv[1])
