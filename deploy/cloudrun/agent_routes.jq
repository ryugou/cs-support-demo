[
  {name:"urtect", project_id:"urtect", service:"cs-support-mcp", reply_key:"cs-support-answer-api-key"},
  {name:"homesec", project_id:"homesec", service:"homesec-advisor", reply_key:"homesec-answer-api-key"}
] + map({name, project_id, service:(.name+"-reply"), reply_key:(.name+"-reply-api-key")})
