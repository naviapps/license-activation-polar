use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::mpsc::{Receiver, channel};
use std::thread;
use std::time::{Duration, UNIX_EPOCH};

use license_activation::{Activation, License, MemoryStore, Policy, Status, Validation};
use serde_json::{Value, json};

use super::*;
use crate::{Environment, SOURCE};

const ORGANIZATION: &str = "11111111-1111-4111-8111-111111111111";
const BENEFIT: &str = "22222222-2222-4222-8222-222222222222";
const LICENSE: &str = "33333333-3333-4333-8333-333333333333";
const SEAT: &str = "44444444-4444-4444-8444-444444444444";
const NEW_BENEFIT: &str = "66666666-6666-4666-8666-666666666666";
const OTHER: &str = "55555555-5555-4555-8555-555555555555";

/// A server on this computer that gives one prepared answer to each request.
struct Server {
    polar: Polar,
    requests: Receiver<(String, Value)>,
}

#[derive(Clone)]
struct Answer {
    status: u16,
    headers: String,
    body: String,
    /// Sends the head and then nothing until the client gives up.
    stalls: bool,
}

fn answer(status: u16, body: impl ToString) -> Answer {
    Answer {
        status,
        headers: "Polar-Version: 2026-10\r\n".into(),
        body: body.to_string(),
        stalls: false,
    }
}

impl Answer {
    fn header(mut self, header: &str) -> Self {
        self.headers += header;
        self.headers += "\r\n";
        self
    }

    fn without_version(mut self) -> Self {
        self.headers.clear();
        self
    }

    fn stalled(mut self) -> Self {
        self.stalls = true;
        self
    }
}

impl Server {
    /// Without a next answer, the server closes the connection.
    fn new(answers: impl IntoIterator<Item = Answer>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut polar = Polar::new(config()).unwrap();
        polar.origin = format!("http://{}", listener.local_addr().unwrap()).into();
        polar.client = client_builder().no_proxy().build().unwrap();
        let mut answers: Vec<_> = answers.into_iter().collect();
        answers.reverse();
        let (sender, requests) = channel();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let request = read_request(&mut stream);
                if sender.send(request).is_err() {
                    return;
                }
                let Some(answer) = answers.pop() else {
                    continue;
                };
                let head = format!(
                    "HTTP/1.1 {} Test\r\nContent-Length: {}\r\nConnection: close\r\n{}\r\n",
                    answer.status,
                    answer.body.len(),
                    answer.headers
                );
                stream.write_all(head.as_bytes()).unwrap();
                if answer.stalls {
                    let _ = stream.read(&mut [0]);
                } else {
                    let _ = stream.write_all(answer.body.as_bytes());
                }
            }
        });
        Self { polar, requests }
    }

    fn paths(&self) -> Vec<String> {
        self.requests.try_iter().map(|(path, _)| path).collect()
    }
}

fn read_request(stream: &mut impl Read) -> (String, Value) {
    let mut bytes = Vec::new();
    let mut next = [0];
    while !bytes.ends_with(b"\r\n\r\n") {
        stream.read_exact(&mut next).unwrap();
        bytes.push(next[0]);
    }
    let head = String::from_utf8(bytes).unwrap().to_lowercase();
    assert!(!head.contains("polar-version"));
    assert!(!head.contains("authorization") && !head.contains("cookie"));
    let length = head.split("content-length: ").nth(1).unwrap();
    let mut body = vec![0; length.lines().next().unwrap().parse().unwrap()];
    stream.read_exact(&mut body).unwrap();
    let path = head.split(' ').nth(1).unwrap();
    let operation = path.strip_prefix("/v1/customer-portal/license-keys/");
    (
        operation.unwrap().to_owned(),
        serde_json::from_slice(&body).unwrap(),
    )
}

fn config() -> Config {
    Config::new(
        Environment::Sandbox,
        ORGANIZATION,
        [BENEFIT, NEW_BENEFIT],
        " Test Mac ",
    )
}

fn saved() -> Activation {
    let mut activation = Activation::new(SOURCE, BENEFIT);
    activation.license_key = Some("KEY".to_owned().into());
    activation.id = Some(SEAT.to_owned().into());
    activation
}

fn activate() -> RequestKind {
    let mut license = License::open(MemoryStore::default(), Policy::default()).unwrap();
    license.activate("KEY").unwrap().kind().clone()
}

fn validate() -> RequestKind {
    RequestKind::Validate(saved())
}

fn deactivate() -> RequestKind {
    RequestKind::Deactivate(saved())
}

fn license_key() -> Value {
    json!({
        "id": LICENSE, "organization_id": ORGANIZATION, "benefit_id": BENEFIT, "key": "KEY",
        "status": "granted", "expires_at": null, "usage": 0, "customer": {"id": "ignored"},
    })
}

fn seat() -> Value {
    json!({"id": SEAT, "license_key_id": LICENSE, "created_at": "2023-11-14T22:13:20Z", "meta": {}})
}

fn activated(change: impl FnOnce(&mut Value)) -> Answer {
    let mut body = seat();
    body["license_key"] = license_key();
    change(&mut body);
    answer(200, body)
}

fn validated(change: impl FnOnce(&mut Value)) -> Answer {
    let mut body = license_key();
    body["activation"] = seat();
    change(&mut body);
    answer(200, body)
}

fn refusal(status: u16, error: &str, detail: &str) -> Answer {
    answer(status, json!({"error": error, "detail": detail}))
}

#[track_caller]
fn expect_error(result: Result<Response, ProviderError>, kind: Kind, outcome: Outcome) {
    let error = result.unwrap_err();
    assert_eq!((error.kind, error.outcome), (kind, outcome), "{error:?}");
}

#[tokio::test]
async fn a_license_is_activated_checked_and_released() {
    let server = Server::new([
        activated(|_| {}),
        validated(|body| body["expires_at"] = json!("2999-01-01T00:00:00.5+00:00")),
        answer(204, ""),
    ]);
    let mut license = License::open(MemoryStore::default(), Policy::default()).unwrap();

    let request = license.activate("KEY").unwrap();
    let response = server.polar.send(request.kind()).await;
    assert_eq!(response, Ok(Response::Activated(saved())));
    license.complete(request, response).unwrap();
    assert_eq!(license.state().plan.as_deref(), Some(BENEFIT));

    let request = license.refresh().unwrap().unwrap();
    let response = server.polar.send(request.kind()).await;
    let end = UNIX_EPOCH + Duration::from_millis(32_472_144_000_500);
    let mut validation = Validation::new(Some(end));
    validation.plan = Some(BENEFIT.into());
    assert_eq!(response, Ok(Response::Validated(validation)));
    license.complete(request, response).unwrap();

    let request = license.deactivate().unwrap().unwrap();
    let response = server.polar.send(request.kind()).await;
    license.complete(request, response).unwrap();
    assert_eq!(license.state().status, Status::Deactivated);

    let requests: Vec<_> = server.requests.try_iter().collect();
    let expected = [
        (
            "activate",
            json!({"key": "KEY", "organization_id": ORGANIZATION, "label": "Test Mac"}),
        ),
        (
            "validate",
            json!({"key": "KEY", "organization_id": ORGANIZATION, "activation_id": SEAT}),
        ),
        (
            "deactivate",
            json!({"key": "KEY", "organization_id": ORGANIZATION, "activation_id": SEAT}),
        ),
    ];
    assert_eq!(
        requests,
        expected.map(|(path, body)| (path.to_owned(), body))
    );
}

#[tokio::test]
async fn refusals_say_why_and_that_nothing_changed() {
    let missing = || refusal(404, "ResourceNotFound", "Not found");
    let limit = "License key activation limit already reached";
    for (request, answer, kind) in [
        (activate(), missing(), Kind::InvalidLicense),
        (validate(), missing(), Kind::InvalidLicense),
        (
            activate(),
            refusal(403, "NotPermitted", limit),
            Kind::ActivationLimit,
        ),
        (
            activate(),
            refusal(403, "NotPermitted", "License key is no longer active. No."),
            Kind::InvalidLicense,
        ),
        (
            activate(),
            refusal(403, "NotPermitted", "License key has expired."),
            Kind::ExpiredLicense,
        ),
        (
            validate(),
            refusal(404, "ResourceNotFound", "License key has expired."),
            Kind::ExpiredLicense,
        ),
        (
            activate(),
            refusal(
                403,
                "NotPermitted",
                "This license key does not support activations. No.",
            ),
            Kind::Configuration,
        ),
        (
            activate(),
            refusal(404, "NotFound", "No such path"),
            Kind::RefusedRequest,
        ),
        (activate(), answer(404, "<html>"), Kind::RefusedRequest),
        (
            activate(),
            refusal(422, "RequestValidationError", ""),
            Kind::RefusedRequest,
        ),
        (
            validate(),
            refusal(404, "ResourceNotFound", "").without_version(),
            Kind::RefusedRequest,
        ),
        (
            validate(),
            answer(302, "").header("Location: /"),
            Kind::RefusedRequest,
        ),
    ] {
        let server = Server::new([answer.clone()]);
        let error = server.polar.send(&request).await.unwrap_err();
        assert_eq!(error.http_status, Some(answer.status));
        assert_eq!((error.kind, error.outcome), (kind, Outcome::NotApplied));
        assert_eq!(server.paths().len(), 1);
    }
}

#[tokio::test]
async fn a_change_is_uncertain_unless_polar_itself_answered() {
    for (answer, kind) in [
        (
            refusal(404, "ResourceNotFound", "").without_version(),
            Kind::RefusedRequest,
        ),
        (
            activated(|_| {}).header("Polar-Version: 2026-10"),
            Kind::UnexpectedResponse,
        ),
        (
            activated(|_| {}).without_version(),
            Kind::UnexpectedResponse,
        ),
        (answer(429, "").without_version(), Kind::RateLimited),
        (answer(500, ""), Kind::Server),
        (answer(302, "").header("Location: /"), Kind::RefusedRequest),
        (
            answer(200, " ".repeat(MAX_BODY_BYTES + 1)),
            Kind::UnexpectedResponse,
        ),
    ] {
        for request in [activate(), deactivate()] {
            let server = Server::new([answer.clone()]);
            expect_error(server.polar.send(&request).await, kind, Outcome::Unknown);
            assert_eq!(server.paths().len(), 1);
        }
    }
    // The connection breaks without an answer.
    let server = Server::new([]);
    let result = server.polar.send(&activate()).await;
    expect_error(result, Kind::Transport, Outcome::Unknown);
    let result = server.polar.send(&validate()).await;
    expect_error(result, Kind::Transport, Outcome::NotApplied);
    assert_eq!(server.paths().len(), 2);
}

#[tokio::test]
async fn nothing_is_applied_without_a_connection() {
    let mut polar = Server::new([]).polar;
    let unused = TcpListener::bind("127.0.0.1:0").unwrap();
    polar.origin = format!("http://{}", unused.local_addr().unwrap()).into();
    drop(unused);
    let result = polar.send(&activate()).await;
    expect_error(result, Kind::Transport, Outcome::NotApplied);

    // The port is open, but nobody answers the TLS handshake.
    let silent = TcpListener::bind("127.0.0.1:0").unwrap();
    polar.origin = format!("https://{}", silent.local_addr().unwrap()).into();
    let soon = tokio::time::sleep(Duration::from_millis(300));
    let result = polar.send_until(&activate(), soon).await;
    expect_error(result, Kind::Cancelled, Outcome::NotApplied);
    tokio::time::pause();
    let result = polar.send(&activate()).await;
    expect_error(result, Kind::Transport, Outcome::NotApplied);
}

#[tokio::test]
async fn answers_must_match_the_question() {
    for answer in [
        activated(|body| body["license_key"]["key"] = json!("ANOTHER")),
        activated(|body| body["license_key"]["organization_id"] = json!(OTHER)),
        activated(|body| body["license_key_id"] = json!(OTHER)),
        activated(|body| body["license_key"]["status"] = json!("revoked")),
        activated(|body| body["license_key"]["expires_at"] = json!("tomorrow")),
        activated(|body| {
            _ = body["license_key"]
                .as_object_mut()
                .unwrap()
                .remove("expires_at")
        }),
        validated(|_| {}),
        answer(200, "{"),
        answer(204, ""),
    ] {
        let server = Server::new([answer]);
        let result = server.polar.send(&activate()).await;
        expect_error(result, Kind::UnexpectedResponse, Outcome::Unknown);
    }
    for answer in [
        validated(|body| body["activation"]["id"] = json!(OTHER)),
        validated(|body| body["activation"] = json!(null)),
        validated(|body| body["status"] = json!("new")),
    ] {
        let server = Server::new([answer]);
        let result = server.polar.send(&validate()).await;
        expect_error(result, Kind::UnexpectedResponse, Outcome::NotApplied);
    }
    for answer in [
        validated(|body| body["status"] = json!("disabled")),
        validated(|body| body["benefit_id"] = json!(OTHER)),
    ] {
        let server = Server::new([answer]);
        let error = server.polar.send(&validate()).await.unwrap_err();
        assert_eq!(error.kind, Kind::InvalidLicense);
        assert_eq!(error.http_status, None);
    }
    let server = Server::new([answer(200, "")]);
    let result = server.polar.send(&deactivate()).await;
    expect_error(result, Kind::UnexpectedResponse, Outcome::Unknown);
}

#[tokio::test]
async fn a_license_follows_its_benefit_and_a_new_api_version() {
    let mut new = validated(|body| body["benefit_id"] = json!(NEW_BENEFIT));
    new.headers = "Polar-Version: 2031-01\r\n".into();
    let server = Server::new([new]);
    let mut validation = Validation::new(None);
    validation.plan = Some(NEW_BENEFIT.into());
    assert_eq!(
        server.polar.send(&validate()).await,
        Ok(Response::Validated(validation))
    );
}

#[tokio::test]
async fn a_missing_seat_is_free_only_if_the_key_exists() {
    let missing = || refusal(404, "ResourceNotFound", "Not found");
    for (answer, free) in [
        (validated(|body| body["activation"] = json!(null)), true),
        (
            refusal(404, "ResourceNotFound", "License key has expired."),
            true,
        ),
        (
            refusal(404, "ResourceNotFound", "License key is no longer active."),
            true,
        ),
        // The key is unknown after a rotation, but its seats stay.
        (missing(), false),
    ] {
        let server = Server::new([missing(), answer]);
        let result = server.polar.send(&deactivate()).await;
        if free {
            assert_eq!(result, Ok(Response::Deactivated));
        } else {
            expect_error(result, Kind::InvalidLicense, Outcome::NotApplied);
        }
        let requests: Vec<_> = server.requests.try_iter().collect();
        assert_eq!(requests[1].0, "validate");
        assert_eq!(requests[1].1["activation_id"], json!(null));
    }
}

#[tokio::test]
async fn a_missing_seat_stays_open_until_polar_explains_it() {
    let missing = || refusal(404, "ResourceNotFound", "Not found");
    for (answers, kind) in [
        (vec![answer(503, "")], Kind::Server),
        (vec![answer(422, "")], Kind::RefusedRequest),
        (
            vec![validated(|body| body["key"] = json!("ANOTHER"))],
            Kind::UnexpectedResponse,
        ),
        (vec![], Kind::Transport),
    ] {
        let server = Server::new([vec![missing()], answers].concat());
        let result = server.polar.send(&deactivate()).await;
        expect_error(result, kind, Outcome::NotApplied);
    }
}

#[tokio::test]
async fn a_rotated_key_and_a_removed_device_can_be_replaced() {
    let missing = || refusal(404, "ResourceNotFound", "Not found");
    let new = || activated(|body| body["license_key"]["key"] = json!("NEW"));
    for (found, rotated) in [
        (missing(), true),
        (validated(|body| body["activation"] = json!(null)), false),
    ] {
        let server = Server::new([activated(|_| {}), missing(), missing(), found, new()]);
        let mut license = License::open(MemoryStore::default(), Policy::default()).unwrap();
        let request = license.activate("KEY").unwrap();
        let response = server.polar.send(request.kind()).await;
        license.complete(request, response).unwrap();

        let request = license.refresh().unwrap().unwrap();
        let response = server.polar.send(request.kind()).await;
        assert!(license.complete(request, response).is_err());
        assert_eq!(license.state().status, Status::Invalid);

        let request = license.deactivate().unwrap().unwrap();
        let response = server.polar.send(request.kind()).await;
        assert_eq!(license.complete(request, response).is_err(), rotated);
        if rotated {
            license.confirm_deactivated().unwrap();
        }
        let request = license.activate("NEW").unwrap();
        let response = server.polar.send(request.kind()).await;
        license.complete(request, response).unwrap();
        assert_eq!(license.state().status, Status::Active);
    }
}

#[tokio::test]
async fn a_key_for_another_product_keeps_no_seat() {
    let other = || activated(|body| body["license_key"]["benefit_id"] = json!(OTHER));
    for (release, outcome) in [
        (answer(204, ""), Outcome::NotApplied),
        (answer(500, ""), Outcome::Unknown),
    ] {
        let server = Server::new([other(), release]);
        let result = server.polar.send(&activate()).await;
        expect_error(result, Kind::InvalidLicense, outcome);
        let requests: Vec<_> = server.requests.try_iter().collect();
        assert_eq!(requests[1].0, "deactivate");
        assert_eq!(requests[1].1["activation_id"], SEAT);
    }
}

#[tokio::test]
async fn licenses_of_others_are_never_sent() {
    let server = Server::new([]);
    let mut foreign = [saved(), saved(), saved()];
    foreign[0].source = "another-store".into();
    foreign[1].license_key = None;
    foreign[2].id = None;
    for activation in foreign {
        let request = RequestKind::Validate(activation);
        let error = server.polar.send(&request).await.unwrap_err();
        assert_eq!(error.kind, Kind::Configuration);
    }
    assert!(server.paths().is_empty());
}

#[tokio::test]
async fn repeating_is_left_to_the_license() {
    for (status, header, wait) in [
        (429, "Retry-After: 0", Some(0)),
        (429, "Retry-After: 120", Some(120)),
        (503, "Retry-After: soon", None),
    ] {
        for request in [activate(), validate(), deactivate()] {
            let server = Server::new([answer(status, "").header(header)]);
            let error = server.polar.send(&request).await.unwrap_err();
            assert_eq!(error.retry_after, wait.map(Duration::from_secs));
            assert_eq!(server.paths().len(), 1);
        }
    }
}

#[tokio::test]
async fn silence_ends_after_a_while() {
    let start = tokio::time::Instant::now();
    let server = Server::new([activated(|_| {}).stalled()]);
    let request = activate();
    let connected = async {
        while server.requests.try_recv().is_err() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        // The paused clock jumps ahead as soon as every task only waits.
        tokio::time::pause();
    };
    let (result, ()) = tokio::join!(server.polar.send(&request), connected);
    expect_error(result, Kind::Transport, Outcome::Unknown);
    assert_eq!(start.elapsed().as_secs(), TIMEOUT.as_secs());
}

#[tokio::test]
async fn cancelling_keeps_what_is_known() {
    let server = Server::new([]);
    let result = server.polar.send_until(&activate(), async {}).await;
    expect_error(result, Kind::Cancelled, Outcome::NotApplied);
    assert!(server.paths().is_empty());

    let soon = || tokio::time::sleep(Duration::from_millis(300));
    for (answer, kind, outcome) in [
        (
            activated(|_| {}).stalled(),
            Kind::Cancelled,
            Outcome::Unknown,
        ),
        // Polar already refused, only the reason is missing.
        (
            refusal(403, "NotPermitted", "").stalled(),
            Kind::RefusedRequest,
            Outcome::NotApplied,
        ),
    ] {
        let server = Server::new([answer]);
        let result = server.polar.send_until(&activate(), soon()).await;
        expect_error(result, kind, outcome);
        assert_eq!(server.paths().len(), 1);
    }
}

#[tokio::test]
async fn production_uses_https_and_debug_output_no_credentials() {
    let polar = Polar::new(config()).unwrap();
    assert_eq!(&*polar.origin, "https://sandbox-api.polar.sh");
    assert_eq!(Environment::Production.origin(), "https://api.polar.sh");
    fn shareable<T: Send + Sync + Clone + 'static>(_: &T) {}
    shareable(&polar);
    fn sendable<T: Send>(_: T) {}
    sendable(polar.send(&activate()));
    assert!(!format!("{polar:?} {:?}", validate()).contains("KEY"));
}
