import unittest
from unittest.mock import patch

import bootstrap_existing_agents as bootstrap


def secret(variable, name, version):
    return {"name": variable, "valueFrom": {"secretKeyRef": {"name": name, "key": version}}}


def revision(reference, annotations=None):
    return {"metadata": {"annotations": annotations or {}}, "spec": {"containers": [{"env": [reference]}]}}


class BootstrapExistingAgentsTest(unittest.TestCase):
    def setUp(self):
        self.cs = secret("CS_ANSWER_API_KEY", "cs-answer", "2")
        self.hs = secret("CS_ANSWER_API_KEY", "homesec-answer", "7")
        db = secret("VEGAPUNK_BEARER_TOKEN", "vegapunk", "latest")
        task = {
            "serviceAccountName": "runner",
            "timeoutSeconds": 300,
            "containers": [{"env": [
                {"name": "VEGAPUNK_ENDPOINT", "value": "http://db.invalid"},
                {"name": "UNRELATED", "value": "excluded"},
                db,
            ]}],
        }
        self.resources = {
            ("jobs", "verify-deploy"): {"spec": {"template": {
                "metadata": {"annotations": {"run.googleapis.com/vpc-access-egress": "private-ranges-only"}},
                "spec": {"template": {"spec": task}},
            }}},
            ("services", "cs-support-line"): {"status": {"traffic": [
                {"revisionName": "cs-active", "percent": 80},
                {"revisionName": "cs-previous", "percent": 20},
                {"revisionName": "cs-inactive"},
            ]}},
            ("services", "homesec-line"): {"status": {"traffic": [{"revisionName": "hs-active", "percent": 100}]}},
            ("revisions", "cs-active"): revision(self.cs),
            ("revisions", "cs-previous"): revision(self.cs),
            ("revisions", "hs-active"): revision(
                self.hs, {bootstrap.SECRETS: "homesec-answer:projects/123/secrets/answer"},
            ),
        }
        self.addCleanup(patch.stopall)
        patch.object(bootstrap, "describe", side_effect=lambda kind, name: self.resources[kind, name]).start()

    def test_job_uses_only_current_line_keys_and_the_verifier_connection(self):
        template = bootstrap.job_manifest("candidate-image")["spec"]["template"]
        self.assertEqual(template["spec"]["taskCount"], 1)
        task = template["spec"]["template"]["spec"]
        self.assertEqual(task["serviceAccountName"], "runner")
        container, = task["containers"]
        self.assertEqual(container["image"], "candidate-image")
        self.assertEqual(container["command"], ["/usr/local/bin/manage_agents"])
        self.assertEqual(container["args"], ["bootstrap-existing-agents"])
        self.assertCountEqual(container["env"], [
            {"name": "VEGAPUNK_ENDPOINT", "value": "http://db.invalid"},
            secret("VEGAPUNK_BEARER_TOKEN", "vegapunk", "latest"),
            secret("URTECT_REPLY_API_KEY", "cs-answer", "2"),
            secret("HOMESEC_REPLY_API_KEY", "homesec-reply-api-key", "7"),
        ])
        self.assertEqual(template["metadata"]["annotations"], {
            "run.googleapis.com/vpc-access-egress": "private-ranges-only",
            bootstrap.SECRETS: "homesec-reply-api-key:projects/123/secrets/answer",
        })

    def test_rejects_conflicting_serving_versions_instead_of_invalidating_live_clients(self):
        self.resources["revisions", "cs-previous"] = revision(secret("CS_ANSWER_API_KEY", "cs-answer", "1"))
        with self.assertRaisesRegex(ValueError, "expected one reply key"):
            bootstrap.job_manifest("candidate-image")

    def test_rejects_inline_keys_instead_of_copying_their_values_into_the_manifest(self):
        self.resources["revisions", "cs-active"] = revision({"name": "CS_ANSWER_API_KEY", "value": "placeholder"})
        with self.assertRaisesRegex(ValueError, "expected a versioned Secret reference"):
            bootstrap.job_manifest("candidate-image")

    def test_mutable_alias_cannot_identify_the_key_loaded_by_a_running_adapter(self):
        self.resources["revisions", "hs-active"] = revision(secret("CS_ANSWER_API_KEY", "homesec-answer", "latest"))
        with self.assertRaisesRegex(ValueError, "numeric Secret version"):
            bootstrap.job_manifest("candidate-image")
