use std::convert::Infallible;
use std::future::{Future, pending};
use std::pin::{Pin, pin};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use http_body::{Frame, SizeHint};
use license_activation::{
    Outcome, ProviderError, ProviderErrorKind as Kind, RequestKind, Response,
};
use reqwest::header::{ACCEPT, CONTENT_TYPE, HeaderValue};
use reqwest::{Client, ClientBuilder};
use tokio::time::timeout;
use zeroize::Zeroizing;

use crate::protocol::{Answer, Call, Head};
use crate::{Config, ConfigError};

/// How long Polar may take to answer.
const TIMEOUT: Duration = Duration::from_secs(30);
const MAX_BODY_BYTES: usize = 512 * 1024;

/// A client for the license keys of one application.
///
/// It needs a Tokio runtime with time and I/O enabled.
#[derive(Clone)]
pub struct Polar {
    config: Arc<Config>,
    client: Client,
    origin: Arc<str>,
}

impl Polar {
    /// Creates a client without connecting.
    ///
    /// # Errors
    ///
    /// Fails if the configuration has a mistake or the system offers no TLS.
    pub fn new(config: Config) -> Result<Self, ConfigError> {
        config.check()?;
        let client = client_builder()
            .https_only(true)
            .build()
            .map_err(|_| ConfigError::HttpClient)?;
        Ok(Self {
            origin: config.environment.origin().into(),
            config: Arc::new(config),
            client,
        })
    }

    /// Asks Polar. The answer is for [`License::complete`](license_activation::License::complete).
    ///
    /// This takes at most a minute and is not retried. If a key turns out to be for another
    /// product, its new seat is freed again.
    ///
    /// # Errors
    ///
    /// The [`outcome`](ProviderError::outcome) tells whether Polar may have applied a change.
    pub async fn send(&self, request: &RequestKind) -> Result<Response, ProviderError> {
        self.send_until(request, pending()).await
    }

    /// The same as [`send`](Self::send), but stops when `cancelled` completes.
    ///
    /// Prefer this to dropping the future, which loses what is known about the outcome. The seat
    /// of a key for another product is still freed.
    pub async fn send_until(
        &self,
        request: &RequestKind,
        cancelled: impl Future<Output = ()>,
    ) -> Result<Response, ProviderError> {
        let call = Call::new(request)?;
        let mut cancelled = pin!(cancelled);
        match self.ask(&call, cancelled.as_mut()).await {
            Ok(Answer::Done(response)) => Ok(response),
            Ok(Answer::OtherProduct(seat)) => {
                let release = self.ask(&call.release(seat), pending()).await;
                let refused = ProviderError::new(Kind::InvalidLicense);
                Err(match release {
                    Ok(Answer::Done(_)) => refused,
                    _ => refused.with_outcome(Outcome::Unknown),
                })
            }
            Err(error) => {
                let Some(call) = call.after(&error) else {
                    return Err(error);
                };
                match self.ask(&call, cancelled).await {
                    Ok(Answer::Done(response)) => Ok(response),
                    Err(other) if other.kind != Kind::InvalidLicense => Err(other),
                    // Polar does not know the key either.
                    _ => Err(error),
                }
            }
        }
    }

    async fn ask(
        &self,
        call: &Call,
        cancelled: impl Future<Output = ()>,
    ) -> Result<Answer, ProviderError> {
        let sent = Arc::new(AtomicBool::new(false));
        let body = Body {
            bytes: Some(Bytes::from_owner(call.body(&self.config))),
            sent: sent.clone(),
        };
        let mut head = None;
        let exchange = async {
            let url = format!("{}{}", self.origin, call.path());
            let request = self.client.post(url).body(reqwest::Body::wrap(body));
            let response =
                (request.send().await).map_err(|_| ProviderError::new(Kind::Transport))?;
            let head = head.insert(Head::new(response.status(), response.headers()));
            if head.needs_body() {
                read_body(response).await
            } else {
                Ok(Zeroizing::default())
            }
        };
        let result = tokio::select! {
            biased;
            () = cancelled => Err(ProviderError::new(Kind::Cancelled)),
            result = timeout(TIMEOUT, exchange) => {
                result.unwrap_or(Err(ProviderError::new(Kind::Transport)))
            }
        };
        match (head, result) {
            (Some(head), Ok(body)) => call.read(&self.config, &head, &body),
            // A refusal stays one, even if its explanation got lost.
            (Some(head), Err(_)) if head.is_refusal() => call.read(&self.config, &head, &[]),
            (_, Err(error)) if !sent.load(Relaxed) => Err(error.with_outcome(Outcome::NotApplied)),
            (_, Err(error)) => Err(call.unanswered(error)),
            (None, Ok(_)) => unreachable!("a body follows its head"),
        }
    }
}

/// The body of a request. Polar cannot apply a request before the connection takes its body.
struct Body {
    bytes: Option<Bytes>,
    sent: Arc<AtomicBool>,
}

impl http_body::Body for Body {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        _: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        self.sent.store(true, Relaxed);
        Poll::Ready(self.bytes.take().map(|bytes| Ok(Frame::data(bytes))))
    }

    fn size_hint(&self) -> SizeHint {
        SizeHint::with_exact(self.bytes.as_ref().map_or(0, Bytes::len) as u64)
    }
}

impl std::fmt::Debug for Polar {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Polar")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

fn client_builder() -> ClientBuilder {
    let json = HeaderValue::from_static("application/json");
    let headers = [(ACCEPT, json.clone()), (CONTENT_TYPE, json)];
    // Polar removes every version of its API after nine months. An installed application must
    // work for longer, so it asks for the current one.
    Client::builder()
        .default_headers(headers.into_iter().collect())
        .user_agent(concat!(
            env!("CARGO_PKG_NAME"),
            "/",
            env!("CARGO_PKG_VERSION")
        ))
        .connect_timeout(Duration::from_secs(10))
        // The server may have closed an idle connection. Then it is unknown what it received.
        .pool_max_idle_per_host(0)
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
}

async fn read_body(mut response: reqwest::Response) -> Result<Zeroizing<Vec<u8>>, ProviderError> {
    let mut body = Zeroizing::new(Vec::new());
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) if chunk.len() <= MAX_BODY_BYTES - body.len() => {
                body.extend_from_slice(&chunk);
            }
            Ok(Some(_)) => return Err(ProviderError::new(Kind::UnexpectedResponse)),
            Ok(None) => return Ok(body),
            Err(_) => return Err(ProviderError::new(Kind::Transport)),
        }
    }
}

#[cfg(test)]
mod tests;
