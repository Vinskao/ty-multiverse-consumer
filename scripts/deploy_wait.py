import json
import os
import sys
import time
from urllib.request import Request, urlopen

API = "https://api.github.com/repos/Vinskao/ty-multiverse-consumer"
WORKFLOWS = ("rust-image.yml", "rust-integration.yml")


def workflow_outcome(runs, commit):
    matching = [run for run in runs if run.get("head_sha") == commit and run.get("event") == "push"]
    if not matching or matching[0].get("status") != "completed":
        return "waiting"
    return matching[0].get("conclusion") or "failure"


def get_json(path):
    request = Request(API + path, headers={
        "Accept": "application/vnd.github+json",
        "Authorization": "Bearer " + os.environ["GITHUB_TOKEN"],
        "User-Agent": "consumer-jenkins-deploy",
    })
    with urlopen(request, timeout=30) as response:
        return json.load(response)


def main():
    commit = os.environ["GIT_COMMIT"]
    deadline = time.monotonic() + 2700
    while time.monotonic() < deadline:
        if get_json("/commits/main")["sha"] != commit:
            print("A newer main commit exists; skipping this deployment.")
            return 0
        outcomes = []
        for workflow in WORKFLOWS:
            payload = get_json(f"/actions/workflows/{workflow}/runs?event=push&branch=main&per_page=30")
            outcomes.append(workflow_outcome(payload["workflow_runs"], commit))
        print("Workflow results:", dict(zip(WORKFLOWS, outcomes)), flush=True)
        if "failure" in outcomes or any(outcome not in ("success", "waiting") for outcome in outcomes):
            raise RuntimeError("GitHub Actions failed for this commit")
        if all(outcome == "success" for outcome in outcomes):
            with open("deploy-commit", "w", encoding="utf-8") as marker:
                marker.write(commit)
            return 0
        time.sleep(30)
    raise TimeoutError("GitHub Actions did not complete within 45 minutes")


if __name__ == "__main__":
    sys.exit(main())
