use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{canonical_uuid, Problem};
use crate::advisor::cards::{CardButton, ProductCard};
use crate::advisor::materials::is_well_formed_https_url;
use crate::advisor::quick_replies::QuickReplyItem;
use crate::api::{self, HistoryEntry, HistoryRole, ReplyRequest};
use crate::harness::reply::MAX_HISTORY_TURNS;
use crate::oauth::signing::SigningKey;

pub(super) const CONTINUATION_LIFETIME: i64 = 86_400;

pub(super) struct Turn {
    pub(super) request: String,
    pub(super) previous: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Input {
    pub(super) message: String,
    pub(super) end_user_id: String,
    #[serde(default, deserialize_with = "continuation")]
    pub(super) conversation_token: Option<String>,
}

pub(super) fn continuation<'de, D: serde::Deserializer<'de>>(
    input: D,
) -> Result<Option<String>, D::Error> {
    String::deserialize(input).map(Some)
}

#[derive(Serialize, Deserialize)]
struct Conversation {
    project_id: String,
    end_user_id: String,
    case_id: String,
    history: Vec<HistoryEntry>,
    expires_at: i64,
}

fn invalid_conversation() -> Problem {
    Problem(StatusCode::FORBIDDEN, "invalid_conversation", None)
}

impl Input {
    pub(super) fn prepare(
        self,
        project: &str,
        request_id: &str,
        key: &SigningKey,
        now: i64,
    ) -> Result<(ReplyRequest, Turn), Problem> {
        if !canonical_uuid(&self.end_user_id) {
            return Err(Problem::invalid());
        }
        let identity = format!("public-reply-v1/{project}/{}", self.end_user_id);
        let end_user_id = format!("{:x}", Sha256::digest(identity));
        let mut turn = Turn {
            request: format!(
                "{:x}",
                Sha256::digest(format!("request/{end_user_id}/{request_id}"))
            ),
            previous: None,
        };
        let mut request = ReplyRequest {
            message: self.message.trim().to_owned(),
            end_user_id: Some(end_user_id.clone()),
            case_id: None,
            history: None,
        };
        api::validate(&request).map_err(|_| Problem::invalid())?;
        if let Some(token) = self.conversation_token {
            let prior: Conversation = key.open(&token).map_err(|_| invalid_conversation())?;
            if prior.project_id != project
                || prior.end_user_id != end_user_id
                || now >= prior.expires_at
            {
                return Err(invalid_conversation());
            }
            turn.previous = Some(format!("{:x}", Sha256::digest(token)));
            request.case_id = Some(prior.case_id);
            request.history = Some(prior.history);
        }
        Ok((request, turn))
    }
}

#[derive(Deserialize)]
pub(super) struct UpstreamReply {
    reply_text: String,
    case_id: String,
    #[serde(default)]
    case_reset: bool,
    product_cards: Option<Vec<ProductCard>>,
    quick_replies: Option<Vec<QuickReplyItem>>,
}

#[derive(Serialize)]
pub(super) struct Output {
    reply_text: String,
    conversation_token: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    product_cards: Option<Vec<ProductCard>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    quick_replies: Option<Vec<QuickReplyItem>>,
}

pub(super) fn finish(
    request: ReplyRequest,
    mut reply: UpstreamReply,
    project: &str,
    key: &SigningKey,
    now: i64,
) -> Result<Output, Problem> {
    if reply.reply_text.trim().is_empty()
        || reply.case_id.trim().is_empty()
        || reply.case_id.len() > api::MAX_CASE_ID_CHARS
    {
        return Err(Problem(StatusCode::BAD_GATEWAY, "upstream_error", None));
    }
    for card in reply.product_cards.iter_mut().flatten() {
        card.image_url = None;
        if card.buttons.iter().any(|button| {
            matches!(button, CardButton::Uri { url, .. } if !is_well_formed_https_url(url))
        }) {
            return Err(Problem(StatusCode::BAD_GATEWAY, "upstream_error", None));
        }
    }
    let mut history = if reply.case_reset {
        Vec::new()
    } else {
        request.history.unwrap_or_default()
    };
    for (role, text) in [
        (HistoryRole::Customer, &request.message),
        (HistoryRole::Assistant, &reply.reply_text),
    ] {
        history.push(HistoryEntry {
            role,
            text: text
                .trim()
                .chars()
                .take(api::MAX_HISTORY_TEXT_CHARS)
                .collect(),
        });
    }
    history.drain(..history.len().saturating_sub(MAX_HISTORY_TURNS));
    let expires_at = now
        .checked_add(CONTINUATION_LIFETIME)
        .ok_or_else(|| Problem::unavailable("clock"))?;
    let state = Conversation {
        project_id: project.to_owned(),
        case_id: reply.case_id,
        end_user_id: request
            .end_user_id
            .ok_or_else(|| Problem::unavailable("conversation"))?,
        history,
        expires_at,
    };
    let conversation_token = key
        .seal(&state)
        .map_err(|_| Problem::unavailable("conversation"))?;
    Ok(Output {
        reply_text: reply.reply_text,
        conversation_token,
        product_cards: reply.product_cards,
        quick_replies: reply.quick_replies,
    })
}

#[cfg(test)]
mod tests;
