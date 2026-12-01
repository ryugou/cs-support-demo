import copy
import json
import unittest

import reply_services as services


class ReplyServicesTest(unittest.TestCase):
    def setUp(self):
        self.agent = {"name": "shop-one", "profile": "catalog", "project_id": "7fd9adac-04c1-42a7-b09d-173523c71a52"}
        self.base = {
            "metadata": {"annotations": {"run.googleapis.com/network-interfaces": "network"}},
            "spec": {"containerConcurrency": 40, "timeoutSeconds": 100,
                     "containers": [{"resources": {"limits": {"memory": "1Gi"}}, "env": [
                         {"name": "VEGAPUNK_ENDPOINT", "value": "http://db.invalid"},
                         services.secret("CS_SUPPORT_LLM_API_KEY", "provider", "2"),
                         services.secret("VEGAPUNK_BEARER_TOKEN", "operator", "1"),
                     ]}]},
        }

    def test_deploys_a_private_service_with_the_assigned_identity_storage_and_credentials(self):
        spec = services.manifest(self.agent, "project", "image", self.base)
        self.assertEqual("internal", spec["metadata"]["annotations"]["run.googleapis.com/ingress"])
        task = spec["spec"]["template"]["spec"]
        self.assertEqual("run-shop-one-agent@project.iam.gserviceaccount.com", task["serviceAccountName"])
        self.assertEqual("project-shop-one-audit", task["volumes"][0]["csi"]["volumeAttributes"]["bucketName"])
        container = task["containers"][0]
        self.assertEqual(["--reply-only", "--config", "/app/server/config.catalog.toml"], container["args"])
        env = {entry["name"]: entry for entry in container["env"]}
        self.assertEqual(self.agent["project_id"], env["CS_SUPPORT_PROJECT_ID"]["value"])
        self.assertEqual("shop-one-vegapunk-business", env["VEGAPUNK_BEARER_TOKEN"]["valueFrom"]["secretKeyRef"]["name"])
        self.assertEqual("shop-one-vegapunk-access", env["CS_SUPPORT_ACCESS_VEGAPUNK_BEARER_TOKEN"]["valueFrom"]["secretKeyRef"]["name"])
        self.assertNotIn('"operator"', json.dumps(spec))

    def test_rejects_aliases_between_projects_or_resources(self):
        for field, value in [("name", "shop-two"), ("project_id", "46609739-0214-411f-9a96-8eb412fdb29e")]:
            other = copy.copy(self.agent)
            other[field] = value
            with self.subTest(field=field), self.assertRaises(ValueError):
                services.agents(json.dumps([self.agent, other]))

    def test_only_accepts_generated_project_ids_and_plain_configuration_names(self):
        self.assertEqual([self.agent], services.agents(json.dumps([self.agent])))
        for field, value in [("project_id", "marty"), ("project_id", None), ("name", "shop/one"), ("profile", "../catalog")]:
            with self.subTest(field=field), self.assertRaises(ValueError):
                services.agents(json.dumps([{**self.agent, field: value}]))
