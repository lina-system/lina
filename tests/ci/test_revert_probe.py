"""Exercise CI evidence with local GitHub responses and logs."""

from threading import Barrier
from unittest import TestCase
from unittest.mock import Mock, call, patch

from scripts.ci import revert_probe as proof
from scripts.ci.revert_search import Unproved

REPO, ROOT = "owner/lina", "repos/owner/lina"
HEAD, TARGET = "a" * 40, "b" * 40
JOB = "CI script tests"
CHECKOUT = f"[command]/usr/bin/git log -1 --format=%H\n{TARGET}\n"
FAILURE = "FAILED tests/ci/test_search.py::test_merge - AssertionError\n"


class TestProbe(TestCase):
    def setUp(self):
        self.row = dict(id=17, run_id=42, run_attempt=1, name=JOB, status="completed", conclusion="failure",
                        head_sha=HEAD, steps=[dict(name="Run tests/ci", conclusion="failure")])
        self.page = dict(total_count=1, jobs=[self.row])
        self.run = dict(id=42, event="workflow_dispatch", path=".github/workflows/revert-probe.yml", head_branch="main",
                        head_sha=HEAD, run_attempt=1, status="completed", conclusion="failure")
        self.log = Mock(return_value=CHECKOUT + FAILURE)
        reader = patch.object(proof, "_job_log", return_value=self.log)
        reader.start()
        self.addCleanup(reader.stop)

    def dispatch(self, job=JOB, *, response=None, pending=()):
        if self.row["name"] == JOB:
            self.row["name"] = f"Probe / {JOB}"
        self.api = Mock(side_effect=[
            {"default_branch": "main"}, {"object": {"type": "commit", "sha": HEAD}},
            {"workflow_run_id": 42} if response is None else response, *pending, self.run, self.page,
        ])
        return proof.probe(self.api, REPO, "main", TARGET, job)

    def signature(self):
        return proof.signature(Mock(return_value=self.page), REPO, 42, 1, self.row["name"])

    def test_retry_uses_only_its_attempt(self):
        self.row.update(run_attempt=2, conclusion="success")
        api = Mock(return_value=self.page)
        self.assertEqual(proof.signature(api, REPO, 42, 2, JOB), "")
        api.assert_called_once_with(f"{ROOT}/actions/runs/42/attempts/2/jobs?per_page=100")
        self.log.assert_not_called()
        with self.assertRaises(Unproved):
            self.signature()

    def test_exact_dispatch_and_fingerprint(self):
        expected = self.signature()
        self.assertTrue(expected)
        self.log.return_value = "".join(
            f"2026-02-02T00:00:00.000Z \x1b[31m{line}\x1b[0m\r\n"
            for line in (CHECKOUT + FAILURE).splitlines()
        )
        with patch.object(proof.time, "sleep") as sleep:
            self.assertEqual(self.dispatch(pending=[dict(self.run, status="queued", conclusion=None)]), expected)
            sleep.assert_called_once()
        self.assertEqual(self.api.call_args_list, [
            call(ROOT), call(f"{ROOT}/git/ref/heads/main"),
            call(f"{ROOT}/actions/workflows/revert-probe.yml/dispatches", method="POST", body={
                "ref": "main", "inputs": {"target": TARGET, "probe_job": JOB}, "return_run_details": True,
            }),
            call(f"{ROOT}/actions/runs/42"), call(f"{ROOT}/actions/runs/42"),
            call(f"{ROOT}/actions/runs/42/attempts/1/jobs?per_page=100"),
        ])
        self.log.assert_called_with(17)
        self.log.return_value = CHECKOUT + FAILURE.replace("test_merge", "test_revert")
        self.assertNotEqual(self.dispatch(), expected)

    def test_reusable_quick_job_preserves_the_push_identity(self):
        self.row.update(name="Quick app types", steps=[dict(name="Run npm run typecheck", conclusion="failure")])
        self.log.return_value = CHECKOUT + "client/app.ts(2,3): error TS2304: Cannot find name 'user'.\n"
        expected = self.signature()
        with self.assertRaises(Unproved):
            self.dispatch("Quick app types")
        self.row["name"] = "Quick proof / Quick app types"
        self.assertEqual(self.dispatch("Quick app types"), expected)
        self.assertEqual(self.api.call_args_list[2].kwargs["body"]["inputs"]["probe_job"], "Quick app types")

    def test_concrete_diagnostics(self):
        for job, step, line in [
            ("App tests (browser-1)", "Capture at 1280", "  1) [webkit] › chat.spec.ts:2:3 › displays chat ───"),
            ("App tests (unit)", "Test", " FAIL  web/src/talk.test.ts > talk > keeps the draft"),
            ("Quick lint", "Run pinned Ruff", "F401 Unused import `json`\n --> app.py:1:8"),
            ("Lint", "ruff check .", "app.py:1:8: F401 Unused import `json`"),
            ("Browser service", "Service tests", "test at server.mjs:5:1\n✖ returns 404 (5.1ms)"),
        ]:
            with self.subTest(job=job):
                self.row.update(name=job, steps=[dict(name=step, conclusion="failure")])
                self.log.return_value = line
                self.assertTrue(self.signature())
                self.log.return_value = line + "\n" + line
                with self.assertRaises(Unproved):
                    self.signature()

    def test_step_alone_infrastructure_and_joint_failures_are_inconclusive(self):
        for log in ["Process completed with exit code 1.", FAILURE * 2, FAILURE + "ERROR tests/ci/a.py",
                    FAILURE + "No space left on device"]:
            self.log.return_value = log
            with self.subTest(log=log), self.assertRaises(Unproved):
                self.signature()
        self.log.return_value = FAILURE
        self.row["steps"] *= 2
        with self.assertRaises(Unproved):
            self.signature()

    def test_green_requires_one_checkout_of_the_requested_commit(self):
        self.row["conclusion"] = self.run["conclusion"] = "success"
        for log in [TARGET, CHECKOUT.replace(TARGET, HEAD), CHECKOUT * 2, ""]:
            self.log.return_value = log
            with self.subTest(log=log), self.assertRaises(Unproved):
                self.dispatch()
        self.log.return_value = CHECKOUT
        self.assertEqual(self.dispatch(), "")
        self.log.side_effect = OSError()
        with self.assertRaises(Unproved):
            self.dispatch()

    def test_default_branch_and_full_sha_required_before_dispatch(self):
        for branch, sha, job in [("dev", TARGET, JOB), ("main", TARGET[:8], JOB), ("main", TARGET, "PR OK")]:
            api = Mock(return_value={"default_branch": "main"})
            with self.subTest(branch=branch, sha=sha, job=job), self.assertRaises(Unproved):
                proof.probe(api, REPO, branch, sha, job)
            self.assertLessEqual(api.call_count, 1)

    def test_no_run_discovery_or_substitution(self):
        with self.assertRaises(Unproved):
            self.dispatch(response={})
        self.assertEqual(self.api.call_count, 3)
        for key, value in dict(id=43, event="push", path=".github/workflows/quick.yml", head_branch="dev",
                               head_sha=TARGET, run_attempt=2, conclusion="cancelled", status="unknown").items():
            with self.subTest(key=key), patch.dict(self.run, {key: value}), self.assertRaises(Unproved):
                self.dispatch()

    def test_job_must_match_run_and_attempt(self):
        for key, value in dict(id=None, run_id=41, run_attempt=2, name="Lint", head_sha=TARGET,
                               conclusion="success", status="queued").items():
            with self.subTest(key=key), patch.dict(self.row, {key: value}), self.assertRaises(Unproved):
                self.dispatch()
        self.page.update(total_count=2)
        with self.assertRaises(Unproved):
            self.dispatch()
        self.page["jobs"].append(self.row.copy())
        with self.assertRaises(Unproved):
            self.dispatch()
        other = self.page["jobs"][1]
        other.update(id=19, name="Lint", conclusion="success")
        with self.assertRaises(Unproved):
            self.dispatch()
        other.update(name="Probe / Detect affected areas")
        self.assertTrue(self.dispatch())

    def test_probes_of_one_round_run_together_and_keep_their_order(self):
        together = Barrier(3, timeout=30)

        def probe(api, repo, branch, sha, job):
            together.wait()
            return sha

        with patch.object(proof, "probe", probe):
            self.assertEqual(proof.probe_all(None, REPO, "main", ["a", "b", "c"], JOB), ["a", "b", "c"])
