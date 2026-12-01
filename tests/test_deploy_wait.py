import unittest
from deploy_wait import workflow_outcome

class WorkflowOutcomeTest(unittest.TestCase):
    def test_waits_for_exact_push(self):
        self.assertEqual(workflow_outcome([], "abc"), "waiting")
        self.assertEqual(workflow_outcome([{"head_sha": "other", "event": "push"}], "abc"), "waiting")

    def test_fails_on_failed_run(self):
        self.assertEqual(workflow_outcome([{"head_sha": "abc", "event": "push", "status": "completed", "conclusion": "failure"}], "abc"), "failure")

    def test_waits_for_completion_and_accepts_success(self):
        self.assertEqual(workflow_outcome([{"head_sha": "abc", "event": "push", "status": "in_progress"}], "abc"), "waiting")
        self.assertEqual(workflow_outcome([{"head_sha": "abc", "event": "push", "status": "completed", "conclusion": "success"}], "abc"), "success")

if __name__ == "__main__":
    unittest.main()
