use std::time::{Duration, SystemTime};

use license_activation::{
    Activation, Outcome, ProviderError, ProviderErrorKind as Kind, RequestKind, Response,
    Validation,
};
use reqwest::StatusCode;
use reqwest::header::{HeaderMap, HeaderValue, RETRY_AFTER};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use zeroize::Zeroizing;

use crate::{Config, SOURCE};

const VERSION_HEADER: &str = "polar-version";

// Polar explains refusals only in words.
const EXPIRED: &str = "License key has expired";
const INACTIVE: &str = "License key is no longer active";
const NO_ACTIVATIONS: &str = "This license key does not support activations";

/// One question to the API.
pub(crate) struct Call {
    question: Question,
    key: Zeroizing<String>,
    seat: Option<Zeroizing<String>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Question {
    Activate,
    Validate,
    Deactivate,
    /// Whether the key exists. Then a seat that Polar does not find is gone.
    FindKey,
}

#[derive(Serialize)]
struct Body<'a> {
    key: &'a str,
    organization_id: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    label: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    activation_id: Option<&'a str>,
}

impl Call {
    pub fn new(request: &RequestKind) -> Result<Self, ProviderError> {
        let (question, activation) = match request {
            RequestKind::Activate { license_key, .. } => {
                return Ok(Self {
                    question: Question::Activate,
                    key: license_key.clone(),
                    seat: None,
                });
            }
            RequestKind::Validate(activation) => (Question::Validate, activation),
            RequestKind::Deactivate(activation) => (Question::Deactivate, activation),
            _ => return Err(ProviderError::new(Kind::Configuration)),
        };
        // A license of another issuer is never shown to Polar.
        match (&activation.license_key, &activation.id) {
            (Some(key), Some(seat)) if activation.source == SOURCE => Ok(Self {
                question,
                key: key.clone(),
                seat: Some(seat.clone()),
            }),
            _ => Err(ProviderError::new(Kind::Configuration)),
        }
    }

    /// Frees a seat that was taken by mistake.
    pub fn release(self, seat: Zeroizing<String>) -> Self {
        Self {
            question: Question::Deactivate,
            key: self.key,
            seat: Some(seat),
        }
    }

    /// What to ask after a refusal, if Polar may just not find the seat.
    pub fn after(self, refusal: &ProviderError) -> Option<Self> {
        let unknown = self.question == Question::Deactivate && refusal.kind == Kind::InvalidLicense;
        unknown.then_some(Self {
            question: Question::FindKey,
            key: self.key,
            seat: None,
        })
    }

    pub fn path(&self) -> &'static str {
        match self.question {
            Question::Activate => "/v1/customer-portal/license-keys/activate",
            Question::Validate | Question::FindKey => "/v1/customer-portal/license-keys/validate",
            Question::Deactivate => "/v1/customer-portal/license-keys/deactivate",
        }
    }

    pub fn body(&self, config: &Config) -> Zeroizing<Vec<u8>> {
        let label = (self.question == Question::Activate).then(|| config.label());
        let body = Body {
            key: &self.key,
            organization_id: &config.organization_id,
            label: label.as_deref(),
            activation_id: self.seat.as_ref().map(|seat| seat.as_str()),
        };
        serde_json::to_vec(&body)
            .expect("strings are valid JSON")
            .into()
    }

    fn changes_server(&self) -> bool {
        matches!(self.question, Question::Activate | Question::Deactivate)
    }

    /// Reads a complete answer, or a refusal whose body got lost.
    pub fn read(&self, config: &Config, head: &Head, body: &[u8]) -> Result<Answer, ProviderError> {
        if head.status.is_success() {
            return (self.success(config, head, body))
                .unwrap_or_else(|| Err(self.error(head, Kind::UnexpectedResponse)));
        }
        let detail = refusal(head, body);
        let says = |text| (detail.as_ref()).is_some_and(|detail| detail.starts_with(text));
        if self.question == Question::FindKey && (says(EXPIRED) || says(INACTIVE)) {
            return Ok(Answer::Done(Response::Deactivated));
        }
        let kind = match &detail {
            _ if head.status == StatusCode::TOO_MANY_REQUESTS => Kind::RateLimited,
            _ if head.status.is_server_error() => Kind::Server,
            None => Kind::RefusedRequest,
            Some(_) if says(EXPIRED) => Kind::ExpiredLicense,
            Some(_) if says(NO_ACTIVATIONS) => Kind::Configuration,
            Some(detail) if detail.contains("limit") && detail.contains("reached") => {
                Kind::ActivationLimit
            }
            Some(_) => Kind::InvalidLicense,
        };
        Err(self.error(head, kind))
    }

    /// A check changes nothing, whatever happened to it.
    pub fn unanswered(&self, error: ProviderError) -> ProviderError {
        if self.changes_server() {
            error
        } else {
            error.with_outcome(Outcome::NotApplied)
        }
    }

    fn error(&self, head: &Head, kind: Kind) -> ProviderError {
        let refused = head.status.is_client_error() && head.versioned;
        let mut error =
            ProviderError::new(kind).with_outcome(if refused || !self.changes_server() {
                Outcome::NotApplied
            } else {
                Outcome::Unknown
            });
        error.http_status = Some(head.status.as_u16());
        error.retry_after = head.retry_after;
        error
    }

    /// Returns `None` if the answer does not belong to this question.
    fn success(
        &self,
        config: &Config,
        head: &Head,
        body: &[u8],
    ) -> Option<Result<Answer, ProviderError>> {
        let done = |response| Some(Ok(Answer::Done(response)));
        match (self.question, head.status) {
            _ if !head.versioned => return None,
            (Question::Deactivate, StatusCode::NO_CONTENT) if body.is_empty() => {
                return done(Response::Deactivated);
            }
            (Question::Deactivate, _) => return None,
            (_, StatusCode::OK) => {}
            _ => return None,
        }
        let (license, seat) = match self.question {
            Question::Activate => {
                let answer: Activated = serde_json::from_slice(body).ok()?;
                (answer.license_key, Some(answer.seat))
            }
            _ => {
                let answer: Validated = serde_json::from_slice(body).ok()?;
                (answer.license_key, answer.activation)
            }
        };
        if license.key != self.key || license.organization_id != config.organization_id {
            return None;
        }
        if self.question == Question::FindKey {
            return done(Response::Deactivated);
        }
        let seat = seat.filter(|seat| seat.license_key_id == license.id)?;
        let listed = config.benefit_ids.contains(&license.benefit_id);
        let expires_at = license.expires_at.map(SystemTime::from);
        let Some(saved) = &self.seat else {
            if !listed {
                return Some(Ok(Answer::OtherProduct(seat.id)));
            }
            if license.status != "granted" {
                return None;
            }
            let mut activation = Activation::new(SOURCE, license.benefit_id);
            activation.license_key = Some(self.key.clone());
            activation.id = Some(seat.id);
            activation.expires_at = expires_at;
            return done(Response::Activated(activation));
        };
        if seat.id != *saved {
            return None;
        }
        match license.status.as_str() {
            "granted" if listed => {
                let mut validation = Validation::new(expires_at);
                validation.plan = Some(license.benefit_id);
                done(Response::Validated(validation))
            }
            "granted" | "revoked" | "disabled" => {
                Some(Err(ProviderError::new(Kind::InvalidLicense)))
            }
            _ => None,
        }
    }
}

pub(crate) enum Answer {
    Done(Response),
    /// The key took a seat, but it is for another product of the organization.
    OtherProduct(Zeroizing<String>),
}

/// What is known about an answer before its body arrives.
pub(crate) struct Head {
    status: StatusCode,
    /// Polar itself answered, and not a proxy.
    versioned: bool,
    retry_after: Option<Duration>,
}

impl Head {
    pub fn new(status: StatusCode, headers: &HeaderMap) -> Self {
        let mut versions = headers.get_all(VERSION_HEADER).iter();
        Self {
            status,
            versioned: versions.next().is_some_and(is_version) && versions.next().is_none(),
            retry_after: headers
                .get(RETRY_AFTER)
                .and_then(|value| value.to_str().ok()?.trim().parse().ok())
                .map(Duration::from_secs),
        }
    }

    pub fn needs_body(&self) -> bool {
        self.status.is_success() || self.may_refuse_license()
    }

    pub fn is_refusal(&self) -> bool {
        self.status.is_client_error()
    }

    fn may_refuse_license(&self) -> bool {
        self.versioned && matches!(self.status, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND)
    }
}

/// Whether the value looks like `2026-10`.
fn is_version(value: &HeaderValue) -> bool {
    value.len() == 7
        && (value.as_bytes().iter().enumerate()).all(|(index, byte)| match index {
            4 => *byte == b'-',
            _ => byte.is_ascii_digit(),
        })
}

/// Why Polar refuses the license, or `None` if the refusal is not about the license.
fn refusal(head: &Head, body: &[u8]) -> Option<String> {
    #[derive(Deserialize)]
    struct Refusal {
        error: String,
        #[serde(default)]
        detail: serde_json::Value,
    }
    if !head.may_refuse_license() {
        return None;
    }
    // An unknown path is also a 404, so only the documented errors are about the license.
    let refusal: Refusal = serde_json::from_slice(body).ok()?;
    let documented = match head.status {
        StatusCode::NOT_FOUND => "ResourceNotFound",
        _ => "NotPermitted",
    };
    let detail = refusal.detail.as_str().unwrap_or_default();
    (refusal.error == documented).then(|| detail.to_owned())
}

#[derive(Deserialize)]
struct Activated {
    #[serde(flatten)]
    seat: Seat,
    license_key: LicenseKey,
}

#[derive(Deserialize)]
struct Validated {
    #[serde(flatten)]
    license_key: LicenseKey,
    activation: Option<Seat>,
}

#[derive(Deserialize)]
struct Seat {
    id: Zeroizing<String>,
    license_key_id: String,
}

#[derive(Deserialize)]
struct LicenseKey {
    id: String,
    organization_id: String,
    benefit_id: String,
    key: Zeroizing<String>,
    status: String,
    // Licenses without an end say so with null. A missing field is not an answer.
    #[serde(with = "time::serde::rfc3339::option")]
    expires_at: Option<OffsetDateTime>,
}
