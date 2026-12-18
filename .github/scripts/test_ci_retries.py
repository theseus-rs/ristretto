import subprocess
import unittest
from unittest.mock import call, patch

import hosted_runner_failure
import pull_cross_image


class HostedRunnerTests(unittest.TestCase):
    def setUp(self):
        self.job = {"id": 42, "name": "macos-arm", "conclusion": "cancelled", "steps": []}
        self.gate = {"name": "CI", "conclusion": "failure"}
        self.annotation = {
            "path": ".github",
            "annotation_level": "failure",
            "message": "The job was not acquired by Runner of type hosted even after multiple attempts",
        }

    def check(self, jobs, annotations):
        pages = [{"jobs": [self.gate]}, {"jobs": jobs}]
        with patch.object(hosted_runner_failure, "api", side_effect=[pages, [annotations]]):
            return hosted_runner_failure.should_retry("123")

    def test_unassigned_job_and_failed_gate(self):
        self.assertTrue(self.check([self.job], [self.annotation]))

    def test_disconnected_runner(self):
        self.gate["name"] = "Conformance"
        self.job.update(conclusion="failure", steps=[{"conclusion": "success"}])
        self.annotation["message"] = "The hosted runner lost communication with the server."
        self.assertTrue(self.check([self.job], [self.annotation]))

    def test_unrelated_cancellation(self):
        self.assertFalse(self.check([self.job], []))

    def test_mixed_failure(self):
        build = dict(self.job, name="build", conclusion="failure", steps=[{"conclusion": "failure"}])
        self.assertFalse(self.check([self.job, build], [self.annotation]))

    def test_gate_alone(self):
        self.assertFalse(self.check([dict(self.job, conclusion="success")], []))


@patch("pull_cross_image.time.sleep")
@patch("pull_cross_image.subprocess.run")
class CrossImageTests(unittest.TestCase):
    target = "mips64-unknown-linux-muslabi64"

    def test_transient_failure(self, run, sleep):
        run.side_effect = [subprocess.CalledProcessError(1, "docker"), None]
        pull_cross_image.pull_image(self.target)
        command = ["docker", "pull", f"ghcr.io/cross-rs/{self.target}:edge"]
        self.assertEqual(run.call_args_list, [call(command, check=True, timeout=300)] * 2)
        sleep.assert_called_once_with(5)

    def test_persistent_failure(self, run, sleep):
        run.side_effect = subprocess.TimeoutExpired("docker", 300)
        with self.assertRaises(subprocess.TimeoutExpired):
            pull_cross_image.pull_image(self.target)
        self.assertEqual(run.call_count, 3)
        self.assertEqual(sleep.call_args_list, [call(5), call(10)])

    def test_cross_default_image(self, run, sleep):
        pull_cross_image.pull_image("unconfigured-target")
        run.assert_not_called()


if __name__ == "__main__":
    unittest.main()
