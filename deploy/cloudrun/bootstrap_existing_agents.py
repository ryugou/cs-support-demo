import json
import os
import subprocess
import sys


JOB = "bootstrap-existing-agents"
SECRETS = "run.googleapis.com/secrets"
NETWORK_ANNOTATIONS = {
    "run.googleapis.com/execution-environment",
    "run.googleapis.com/network-interfaces",
    "run.googleapis.com/vpc-access-connector",
    "run.googleapis.com/vpc-access-egress",
}


def describe(resource, name):
    output = subprocess.check_output([
        "gcloud", "run", resource, "describe", name,
        "--project", os.environ["GCP_PROJECT_ID"],
        "--region", os.environ["RUN_REGION"], "--format=json",
    ])
    return json.loads(output)


def setting(spec, name):
    matches = [
        entry
        for container in spec["containers"]
        for entry in container.get("env", [])
        if entry["name"] == name
    ]
    if len(matches) != 1:
        raise ValueError(f'invalid setting "{name}": expected one entry')
    return matches[0]


def secret_reference(metadata, spec, variable):
    ref = setting(spec, variable).get("valueFrom", {}).get("secretKeyRef", {})
    if not ref.get("name") or not ref.get("key"):
        raise ValueError(f'invalid setting "{variable}": expected a versioned Secret reference')
    mapping = metadata.get("annotations", {}).get(SECRETS, "")
    aliases = dict(pair.split(":", 1) for pair in mapping.split(",") if pair)
    return aliases.get(ref["name"], ref["name"]), ref["key"]


def serving_reply_secret(service):
    traffic = describe("services", service)["status"]["traffic"]
    revisions = {target["revisionName"] for target in traffic if target.get("percent", 0) > 0}
    references = set()
    for name in revisions:
        revision = describe("revisions", name)
        references.add(secret_reference(revision["metadata"], revision["spec"], "CS_ANSWER_API_KEY"))
    if len(references) != 1:
        raise ValueError(f'invalid service "{service}": expected one reply key across serving revisions')
    name, version = references.pop()
    if not version.isascii() or not version.isdecimal():
        raise ValueError(f'invalid service "{service}": the serving reply key must identify a numeric Secret version')
    return name, version


def job_manifest(image):
    template = describe("jobs", "verify-deploy")["spec"]["template"]
    metadata = template["metadata"]
    spec = template["spec"]["template"]["spec"]
    endpoint = setting(spec, "VEGAPUNK_ENDPOINT")["value"]
    annotations = {
        key: value for key, value in metadata["annotations"].items() if key in NETWORK_ANNOTATIONS
    }
    env = [{"name": "VEGAPUNK_ENDPOINT", "value": endpoint}]
    secrets = {
        "VEGAPUNK_BEARER_TOKEN": secret_reference(metadata, spec, "VEGAPUNK_BEARER_TOKEN"),
        "URTECT_REPLY_API_KEY": serving_reply_secret("cs-support-line"),
        "HOMESEC_REPLY_API_KEY": serving_reply_secret("homesec-line"),
    }
    aliases = []
    for variable, (name, version) in secrets.items():
        if name.startswith("projects/"):
            alias = variable.lower().replace("_", "-")
            aliases.append(f"{alias}:{name}")
            name = alias
        env.append({"name": variable, "valueFrom": {"secretKeyRef": {"name": name, "key": version}}})
    if aliases:
        annotations[SECRETS] = ",".join(aliases)
    container = {
        "image": image,
        "command": ["/usr/local/bin/manage_agents"],
        "args": [JOB],
        "env": env,
    }
    task = {
        "serviceAccountName": spec["serviceAccountName"],
        "maxRetries": 0,
        "timeoutSeconds": spec["timeoutSeconds"],
        "containers": [container],
    }
    return {
        "apiVersion": "run.googleapis.com/v1",
        "kind": "Job",
        "metadata": {"name": JOB},
        "spec": {
            "template": {
                "metadata": {"annotations": annotations},
                "spec": {"taskCount": 1, "template": {"spec": task}},
            },
        },
    }


if __name__ == "__main__":
    json.dump(job_manifest(os.environ["DEPLOY_IMAGE"]), sys.stdout)
