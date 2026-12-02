#!/usr/bin/env bash
set -euo pipefail

day=${1:?usage: reply_usage.sh YYYY-MM-DD}
[[ $day =~ ^[0-9]{4}-[0-9]{2}-[0-9]{2}$ ]]
start=$(jq -ner --arg day "$day" '$day+"T00:00:00Z" | fromdateiso8601 | todateiso8601 | select(startswith($day))')
end=$(jq -ner --arg start "$start" '$start | fromdateiso8601 + 86400 | todateiso8601')
agents=${REPLY_AGENTS:?set REPLY_AGENTS to the deployed reply agents}
filter="resource.type=\"cloud_run_revision\" AND jsonPayload.event=\"reply_accepted\" AND timestamp>=\"$start\" AND timestamp<\"$end\""
gcloud logging read "$filter" --project="$GCP_PROJECT_ID" --format='json(jsonPayload.project_id,jsonPayload.channel,jsonPayload.receipt)' --order=asc |
  jq --arg day "$day" --argjson agents "$agents" '
    unique_by([.jsonPayload.project_id,.jsonPayload.channel,.jsonPayload.receipt]) |
    group_by(.jsonPayload.project_id) | map({key:.[0].jsonPayload.project_id,value:(map(.jsonPayload.channel) | group_by(.) | map({key:.[0],value:length}) | from_entries)}) | from_entries as $usage |
    ["urtect","homesec", $agents[].project_id] | map(. as $id | {date:$day,project_id:$id,ui:0,line:0,api:0} + ($usage[$id] // {}))'
