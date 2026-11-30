use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};

use crate::oauth::VerifiedIdentity;

/// actor ID の prefix。Google の安定した principal ID（tokeninfo `sub`）由来であることを示す。
///
/// 旧形式は `google:{email}` だった（F4 以前）。prefix を `google:` から `google-sub:` へ
/// 変えているのは、既存の WORM 監査エントリと新エントリを **識別子の形式で判別可能**に
/// するため。`google:` のまま sub を入れると、旧新の区別が「`@` を含むか」という
/// 推測に頼ることになり、監査の読み手が確信を持てない。
const ACTOR_ID_PREFIX: &str = "google-sub:";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Operator,
    Supervisor,
    Admin,
}

impl Role {
    pub(crate) fn can_register_known_resolution(self) -> bool {
        matches!(self, Self::Supervisor | Self::Admin)
    }
}

impl std::str::FromStr for Role {
    type Err = anyhow::Error;
    fn from_str(value: &str) -> Result<Self> {
        match value {
            "operator" => Ok(Role::Operator),
            "supervisor" => Ok(Role::Supervisor),
            "admin" => Ok(Role::Admin),
            _ => bail!("invalid actor role: expected operator, supervisor or admin"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Actor {
    /// 監査主体の主識別子。`google-sub:{Google の sub}`。
    /// email 変更・別名・再割当てに影響されない安定 ID（F4）。
    pub sub: String,
    /// 認証時点の email。表示・調査・旧形式エントリとの名寄せ用の「当時の値」であり、
    /// 同一人物の判定に使ってはならない（変わりうるため）。
    pub email: String,
    pub role: Role,
    pub allowed_schemas: Vec<String>,
}

impl VerifiedIdentity {
    pub(super) fn actor_id(&self) -> String {
        google_actor_id(&self.sub)
    }
}

pub(crate) fn google_actor_id(sub: &str) -> String {
    format!("{ACTOR_ID_PREFIX}{sub}")
}

impl Actor {
    pub(crate) fn from_google(identity: VerifiedIdentity, role: Role, schema: &str) -> Self {
        Self {
            sub: identity.actor_id(),
            email: identity.email,
            role,
            allowed_schemas: vec![schema.to_owned()],
        }
    }
}

/// Identifies a service authenticated by its answer API key.
#[derive(Debug, Clone, Copy)]
pub enum ServicePrincipal {
    /// Identifies the CS answer API.
    AnswerApi,
    /// Identifies the HomeSec advisor answer API.
    HomesecAnswerApi,
}

/// Resolves trusted service principals within the configured projects.
pub struct Authenticator {
    project_schemas: Vec<String>,
}

impl Authenticator {
    /// Creates a resolver for the configured project schemas.
    pub fn new(project_schemas: Vec<String>) -> Self {
        Self { project_schemas }
    }

    pub(super) fn service_actor(&self, principal: ServicePrincipal) -> Actor {
        let name = match principal {
            ServicePrincipal::AnswerApi => "answer-api",
            ServicePrincipal::HomesecAnswerApi => "homesec-answer-api",
        };
        Actor {
            sub: format!("{ACTOR_ID_PREFIX}service:{name}"),
            email: format!("{name}@cs-support.internal"),
            role: Role::Supervisor,
            allowed_schemas: self.project_schemas.clone(),
        }
    }
}

#[cfg(test)]
mod tests;
