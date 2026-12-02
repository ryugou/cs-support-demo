"use strict";

const el = (id) => document.getElementById(id);
const message = el("message");
const thread = el("thread");
const statusText = el("status");
let conversation;
let pending;
let ready = false;
let busy = false;
let restart = false;

function controls() {
  message.disabled = !ready || busy || !!pending || restart;
  el("send").disabled = message.disabled || !message.value.trim();
  el("reset").hidden = !thread.childElementCount && !restart;
  el("reset").disabled = busy;
  for (const button of document.querySelectorAll(".actions button")) button.disabled = message.disabled;
}

function retryable(text) {
  statusText.textContent = text;
  el("retry").hidden = false;
}

function add(parent, tag, text, cls) {
  const node = document.createElement(tag);
  if (cls) node.className = cls;
  node.textContent = text;
  parent.append(node);
  return node;
}

function turn(text, user) {
  el("welcome").hidden = true;
  const entry = add(thread, "div", "", user ? "turn user" : "turn");
  add(entry, "span", user ? "あなた" : el("brand").textContent, "speaker");
  add(entry, "p", text, "bubble");
  return entry;
}

function button(parent, label, text) {
  const item = add(parent, "button", label);
  item.type = "button";
  item.addEventListener("click", () => start(text));
}

function options(entry, result) {
  for (const card of result.product_cards || []) {
    const section = add(entry, "div", "", "card");
    add(section, "strong", card.title);
    add(section, "p", card.description);
    const actions = add(section, "div", "", "actions");
    for (const item of card.buttons) {
      if (item.kind === "message") button(actions, item.label, item.message);
      if (item.kind === "uri" && URL.canParse(item.url) && new URL(item.url).protocol === "https:") {
        const link = add(actions, "a", item.label);
        link.href = item.url;
        link.target = "_blank";
        link.rel = "noopener noreferrer";
      }
    }
  }
  if (result.quick_replies?.length) {
    const actions = add(entry, "div", "", "actions");
    for (const item of result.quick_replies) button(actions, item.label, item.message);
  }
}

async function connect() {
  busy = true;
  el("retry").hidden = true;
  statusText.textContent = "接続しています…";
  controls();
  try {
    const response = await fetch("/session", { cache: "no-store" });
    if (!response.ok) throw new Error("session unavailable");
    const theme = await response.json();
    document.title = theme.title + " | お問い合わせ";
    el("brand").textContent = theme.title;
    document.documentElement.style.setProperty("--accent", theme.accent_color);
    const logo = el("logo");
    logo.hidden = true;
    if (theme.logo_url) {
      logo.onload = () => { logo.hidden = false; };
      logo.onerror = () => { logo.hidden = true; };
      logo.src = theme.logo_url;
    }
    ready = true;
    statusText.textContent = "";
  } catch {
    retryable("窓口に接続できませんでした。時間をおいてお試しください。");
  } finally {
    busy = false;
    controls();
  }
}

function start(text) {
  if (message.disabled || !text.trim()) return;
  pending = { id: crypto.randomUUID(), text: text.trim() };
  turn(pending.text, true);
  message.value = "";
  submitTurn();
}

async function submitTurn() {
  if (busy || !pending) return;
  busy = true;
  el("retry").hidden = true;
  statusText.textContent = "回答を準備しています…";
  controls();
  window.scrollTo(0, document.body.scrollHeight);
  try {
    const body = { message: pending.text };
    if (conversation) body.conversation_token = conversation;
    const response = await fetch("/messages", {
      method: "POST",
      headers: { "Content-Type": "application/json", "Idempotency-Key": pending.id },
      body: JSON.stringify(body),
    });
    if (response.status === 429) {
      const seconds = Number(response.headers.get("Retry-After"));
      retryable(seconds > 0 ? "受付が混み合っています。約" + Math.ceil(seconds / 60) + "分後に再度お試しください。" : "受付が混み合っています。少し待ってからお試しください。");
      return;
    }
    if ([401, 403, 409].includes(response.status)) {
      restart = true;
      statusText.textContent = response.status === 409
        ? "この質問は受付済みです。回答を表示できないため、「新しい相談」から再開してください。"
        : "会話の有効期限が切れました。「新しい相談」から再開してください。";
      return;
    }
    if (!response.ok) throw new Error("reply unavailable");
    const answer = await response.json();
    conversation = answer.conversation_token;
    pending = undefined;
    const entry = turn(answer.reply_text, false);
    options(entry, answer);
    statusText.textContent = "";
    entry.scrollIntoView({ block: "start" });
  } catch {
    retryable("回答を受け取れませんでした。接続を確認してもう一度お試しください。");
  } finally {
    busy = false;
    controls();
  }
}

el("reset").addEventListener("click", () => {
  conversation = undefined;
  pending = undefined;
  restart = false;
  ready = false;
  thread.replaceChildren();
  message.value = "";
  el("welcome").hidden = false;
  connect();
});
el("retry").addEventListener("click", () => pending ? submitTurn() : connect());
el("form").addEventListener("submit", (event) => { event.preventDefault(); start(message.value); });
message.addEventListener("input", controls);
message.addEventListener("keydown", (event) => {
  if (event.key === "Enter" && !event.shiftKey && !event.isComposing && event.keyCode !== 229) {
    event.preventDefault();
    start(message.value);
  }
});
for (const item of el("suggestions").querySelectorAll("button")) {
  item.addEventListener("click", () => start(item.textContent));
}
connect();
