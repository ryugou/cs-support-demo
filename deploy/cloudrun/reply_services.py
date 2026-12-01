import json
import os
import re
import subprocess
import tempfile
import uuid
from pathlib import Path

from bootstrap_existing_agents import NETWORK_ANNOTATIONS, SECRETS, describe, secret_reference, setting


def agents(raw):
    entries = json.loads(raw)
    if not isinstance(entries, list):
        raise ValueError("invalid reply agents: expected a list")
    names = set()
    projects = set()
    for entry in entries:
        if not isinstance(entry, dict) or set(entry) != {"name", "profile", "project_id"}:
            raise ValueError("invalid reply agent: expected name, profile and project_id")
        for field in ("name", "profile"):
            if not isinstance(entry[field], str) or not re.fullmatch(r"[a-z][a-z0-9-]{0,18}[a-z0-9]", entry[field]):
                raise ValueError(f'invalid reply agent "{field}": expected a lowercase resource name')
        value = entry["project_id"]
        if not isinstance(value, str):
            raise ValueError("invalid project_id: expected a canonical UUID v4")
        parsed = uuid.UUID(value)
        if parsed.version != 4 or str(parsed) != value:
            raise ValueError("invalid project_id: expected a canonical UUID v4")
        if entry["name"] in names or value in projects:
            raise ValueError("invalid reply agents: duplicate name or project_id")
        names.add(entry["name"])
        projects.add(value)
    return entries


def secret(variable, name, version):
    return {"name": variable, "valueFrom": {"secretKeyRef": {"name": name, "key": version}}}


def manifest(entry, project, image, base):
    name = entry["name"]
    metadata = base["metadata"]
    spec = base["spec"]
    annotations = {k: v for k, v in metadata["annotations"].items() if k in NETWORK_ANNOTATIONS}
    annotations["autoscaling.knative.dev/maxScale"] = "1"
    annotations["run.googleapis.com/execution-environment"] = "gen2"
    llm, version = secret_reference(metadata, spec, "CS_SUPPORT_LLM_API_KEY")
    if llm.startswith("projects/"):
        annotations[SECRETS] = f"llm-provider:{llm}"
        llm = "llm-provider"
    container = {
        "image": image,
        "command": ["/usr/local/bin/cs-support-mcp"],
        "args": ["--reply-only", "--config", f"/app/server/config.{entry['profile']}.toml"],
        "env": [
            {"name": "CS_SUPPORT_PROJECT_ID", "value": entry["project_id"]},
            {"name": "VEGAPUNK_ENDPOINT", "value": setting(spec, "VEGAPUNK_ENDPOINT")["value"]},
            secret("VEGAPUNK_BEARER_TOKEN", f"{name}-vegapunk-business", "latest"),
            secret("CS_SUPPORT_ACCESS_VEGAPUNK_BEARER_TOKEN", f"{name}-vegapunk-access", "latest"),
            secret("CS_SUPPORT_LLM_API_KEY", llm, version),
        ],
        "resources": spec["containers"][0]["resources"],
        "volumeMounts": [{"name": "audit", "mountPath": "/data"}],
    }
    service = {
        "serviceAccountName": f"run-{name}-agent@{project}.iam.gserviceaccount.com",
        "containerConcurrency": spec["containerConcurrency"],
        "timeoutSeconds": spec["timeoutSeconds"],
        "containers": [container],
        "volumes": [{"name": "audit", "csi": {
            "driver": "gcsfuse.run.googleapis.com",
            "volumeAttributes": {"bucketName": f"{project}-{name}-audit"},
        }}],
    }
    return {
        "apiVersion": "serving.knative.dev/v1", "kind": "Service",
        "metadata": {"name": f"{name}-reply", "annotations": {"run.googleapis.com/ingress": "internal"}},
        "spec": {"template": {"metadata": {"annotations": annotations}, "spec": service},
                 "traffic": [{"latestRevision": True, "percent": 100}]},
    }


def deploy():
    configured = agents(os.environ["REPLY_AGENTS"])
    base = describe("services", "cs-support-mcp")["spec"]["template"]
    for entry in configured:
        service = manifest(entry, os.environ["GCP_PROJECT_ID"], os.environ["DEPLOY_IMAGE"], base)
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "service.json"
            path.write_text(json.dumps(service))
            subprocess.run([
                "gcloud", "run", "services", "replace", str(path),
                "--project", os.environ["GCP_PROJECT_ID"], "--region", os.environ["RUN_REGION"],
            ], check=True)


if __name__ == "__main__":
    deploy()
