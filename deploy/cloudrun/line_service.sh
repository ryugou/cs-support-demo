#!/usr/bin/env bash
set -euo pipefail

flags=(--project "$GCP_PROJECT_ID" --region "$RUN_REGION" --quiet)
agent=marty
route=$(jq -ef deploy/cloudrun/agent_routes.jq <<< "$REPLY_AGENTS" |
  jq -ec --arg agent "$agent" 'map(select(.name==$agent)) | if length==1 then first else error("invalid LINE agent") end')
backend=$(jq -er '.service' <<< "$route")
project_id=$(jq -er '.project_id' <<< "$route")
reply_key=$(jq -er '.reply_key' <<< "$route")
versions=()
for key in "$agent-line-channel-secret" "$agent-line-channel-access-token" "$reply_key"; do
  version=$(gcloud secrets versions describe latest --secret="$key" --project="$GCP_PROJECT_ID" --format=json |
    jq -er 'select(.state=="ENABLED") | .name | split("/") | last | select(test("^[1-9][0-9]*$"))')
  versions+=("$version")
done
backend_info=$(gcloud run services describe "$backend" "${flags[@]}" --format=json |
  jq -ec '{url:.status.url,revision:([.status.traffic[] | select(.percent==100) | .revisionName] | first | select(type=="string")),
    interfaces:(.spec.template.metadata.annotations["run.googleapis.com/network-interfaces"] | select(type=="string" and length>0))}')
revision=$(jq -er .revision <<< "$backend_info")
image=$(gcloud run revisions describe "$revision" "${flags[@]}" --format='value(status.imageDigest)')
[[ $image == *@sha256:* ]]
service="$agent-line"
manifest=$(mktemp)
trap 'rm -f "$manifest"' EXIT
jq -en --arg name "$service" --arg image "$image" --arg project "$GCP_PROJECT_ID" --arg id "$project_id" \
  --argjson backend "$backend_info" --arg key "$reply_key" --args '
  def secret($env;$ref;$version): {name:$env,valueFrom:{secretKeyRef:{name:$ref,key:$version}}};
  {apiVersion:"serving.knative.dev/v1",kind:"Service",
    metadata:{name:$name,labels:{"cs-support-adapter":"line"},annotations:{"run.googleapis.com/ingress":"all","run.googleapis.com/maxScale":"1"}},
    spec:{template:{metadata:{annotations:{"run.googleapis.com/network-interfaces":$backend.interfaces,
      "run.googleapis.com/vpc-access-egress":"all-traffic","autoscaling.knative.dev/maxScale":"1"}},
      spec:{containerConcurrency:80,timeoutSeconds:120,serviceAccountName:("run-"+$name+"@"+$project+".iam.gserviceaccount.com"),
      containers:[{image:$image,command:["/usr/local/bin/line_adapter"],resources:{limits:{cpu:"1",memory:"512Mi"}},
        env:[{name:"CS_ANSWER_API_URL",value:($backend.url+"/"+$id+"/api/reply")},{name:"CS_ANSWER_API_CLOUD_RUN_IAM",value:"true"},
        secret("CS_ANSWER_API_KEY";$key;$ARGS.positional[2]),
        secret("LINE_CHANNEL_SECRET";($name+"-channel-secret");$ARGS.positional[0]),
        secret("LINE_CHANNEL_ACCESS_TOKEN";($name+"-channel-access-token");$ARGS.positional[1])]}]}},
    traffic:[{latestRevision:true,percent:100}]}}' "${versions[@]}" > "$manifest"
gcloud run services replace "$manifest" "${flags[@]}" --format=none
gcloud run services add-iam-policy-binding "$service" "${flags[@]}" --member=allUsers --role=roles/run.invoker --condition=None --format=none
