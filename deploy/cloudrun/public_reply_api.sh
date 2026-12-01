#!/usr/bin/env bash
set -euo pipefail

directory=$(mktemp -d)
trap 'rm -f "$directory/projects" "$directory/routes" "$directory/network" "$directory/service.json"; rmdir "$directory"' EXIT
run_flags=(--project "$GCP_PROJECT_ID" --region "$RUN_REGION" --quiet)
identity="run-public-api@${GCP_PROJECT_ID}.iam.gserviceaccount.com"

jq -er '. as $agents | ([{"project_id":"urtect","service":"cs-support-mcp"},{"project_id":"homesec","service":"homesec-advisor"}]
  + ($agents | map({project_id, service:(.name+"-reply")})))[] | [.project_id,.service] | @tsv' <<<"$REPLY_AGENTS" > "$directory/projects"
while IFS=$'\t' read -r project service; do
  origin=$(gcloud run services describe "$service" "${run_flags[@]}" --format='value(status.url)')
  [[ $origin == https://*.run.app ]]
  jq -nc --arg project "$project" --arg url "$origin" '{project_id:$project,url:$url}'
  gcloud run services add-iam-policy-binding "$service" "${run_flags[@]}" --member="serviceAccount:$identity" --role=roles/run.invoker --condition=None --format=none > /dev/null
done < "$directory/projects" > "$directory/routes"

gcloud run services describe cs-support-mcp "${run_flags[@]}" --format=json |
  jq -ec '.spec.template | {
    interfaces:(.metadata.annotations["run.googleapis.com/network-interfaces"] | select(type=="string" and length>0)),
    endpoint:(.spec.containers[0].env[] | select(.name=="VEGAPUNK_ENDPOINT") | .value | select(type=="string" and length>0))}' > "$directory/network"

jq -en --slurpfile routes "$directory/routes" --slurpfile network "$directory/network" \
  --arg project "$GCP_PROJECT_ID" --arg identity "$identity" --arg image "$DEPLOY_IMAGE" '
  def secret($variable;$name;$version): {name:$variable,valueFrom:{secretKeyRef:{name:$name,key:$version}}};
  select(($routes | length) >= 2 and ($network | length) == 1) |
  {apiVersion:"serving.knative.dev/v1",kind:"Service",
   metadata:{name:"public-reply-api",annotations:{"run.googleapis.com/ingress":"all","run.googleapis.com/maxScale":"2"}},
   spec:{template:{metadata:{annotations:{
    "run.googleapis.com/network-interfaces":$network[0].interfaces,
    "run.googleapis.com/vpc-access-egress":"all-traffic",
    "autoscaling.knative.dev/maxScale":"2"}},
    spec:{containerConcurrency:16,timeoutSeconds:120,serviceAccountName:$identity,containers:[{
     image:$image,command:["/usr/local/bin/public_reply_api"],resources:{limits:{cpu:"1",memory:"512Mi"}},
     env:[{name:"PUBLIC_API_ROUTES",value:($routes|tojson)},
          {name:"PUBLIC_API_QUOTA_BUCKET",value:($project+"-public-api-quota")},
          {name:"VEGAPUNK_ENDPOINT",value:$network[0].endpoint},
          secret("PUBLIC_API_REGISTRY_TOKEN";"public-api-registry-read";"1"),
          secret("PUBLIC_API_CONVERSATION_KEY";"public-api-conversation-key";"1")]}]}},
    traffic:[{latestRevision:true,percent:100}]}}' > "$directory/service.json"
gcloud run services replace "$directory/service.json" "${run_flags[@]}" --format=none
