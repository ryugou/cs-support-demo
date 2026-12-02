#!/usr/bin/env bash
set -euo pipefail

flags=(--project "$GCP_PROJECT_ID" --region "$RUN_REGION" --quiet)
directory=$(mktemp -d)
trap 'rm -f "$directory/routes" "$directory/service.json"; rmdir "$directory"' EXIT
jq -ef deploy/cloudrun/agent_routes.jq <<< "$REPLY_AGENTS" |
  jq -er --argjson names "$CHAT_AGENTS" '
    . as $routes | if ($names | type) != "array" or ($names | unique | length) != ($names | length)
      then error("invalid chat agents") else $names[] as $name |
      [$routes[] | select(.name==$name)] | if length != 1 then error("invalid chat agent") else
      .[0] | [.name,.project_id,.service,.reply_key] | @tsv end end' > "$directory/routes"
gateway=$(gcloud run services describe public-reply-api "${flags[@]}" --format=json |
  jq -ec '{origin:(.status.url | select(startswith("https://"))),number:(.metadata.namespace | select(test("^[0-9]+$"))),
    interfaces:(.spec.template.metadata.annotations["run.googleapis.com/network-interfaces"] | select(type=="string" and length>0))}')
while IFS=$'\t' read -r name id backend reply_key; do
  backend_origin=$(gcloud run services describe "$backend" "${flags[@]}" --format='value(status.url)')
  [[ "$backend_origin" == https://*.run.app ]]
  jq -en --arg name "$name" --arg id "$id" --arg backend "$backend_origin" --arg key "$reply_key" \
    --argjson gateway "$gateway" --arg project "$GCP_PROJECT_ID" --arg region "$RUN_REGION" --arg image "$DEPLOY_IMAGE" '
    def secret($env;$ref;$version): {name:$env,valueFrom:{secretKeyRef:{name:$ref,key:$version}}};
    ($name+"-chat") as $service |
    {apiVersion:"serving.knative.dev/v1",kind:"Service",
      metadata:{name:$service,annotations:{"run.googleapis.com/ingress":"all","run.googleapis.com/maxScale":"2"}},
      spec:{template:{metadata:{annotations:{"run.googleapis.com/network-interfaces":$gateway.interfaces,
        "run.googleapis.com/vpc-access-egress":"all-traffic","autoscaling.knative.dev/maxScale":"2"}},
        spec:{containerConcurrency:16,timeoutSeconds:120,serviceAccountName:("run-"+$service+"@"+$project+".iam.gserviceaccount.com"),
          containers:[{image:$image,command:["/usr/local/bin/public_reply_api"],args:["--chat"],resources:{limits:{cpu:"1",memory:"512Mi"}},
          env:[{name:"CS_SUPPORT_PROJECT_ID",value:$id},{name:"CHAT_REPLY_ORIGIN",value:$backend},
            {name:"CHAT_ORIGIN",value:("https://"+$service+"-"+$gateway.number+"."+$region+".run.app")},
            {name:"PUBLIC_API_ORIGIN",value:$gateway.origin},{name:"PUBLIC_API_QUOTA_BUCKET",value:($project+"-public-api-quota")},
            secret("CS_ANSWER_API_KEY";$key;"latest"),secret("CHAT_SESSION_KEY";($service+"-session-key");"1")]}]}},
        traffic:[{latestRevision:true,percent:100}]}}' > "$directory/service.json"
  gcloud run services replace "$directory/service.json" "${flags[@]}" --format=none
done < "$directory/routes"
