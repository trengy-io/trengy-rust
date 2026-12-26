//! Purchase outcome, waiting and key handling: the same cases as the safety tests of trengy-python.

mod common;

use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use common::*;
use serde_json::{json, Value};
use trengy::{
    ApiErrorKind, BatchItem, BuyAndWaitResult, CreateOrdersRequest, Error, Trengy, WaitOptions,
};

const ORDER: &str = "/energy/order";
const BATCH: &str = "/energy/orders";
const STATUS: &str = "/energy/order/api/*";
const JSON: &str = "application/json";
const PROBLEM: &str = "application/problem+json";

fn wait(timeout_ms: u64, poll_ms: u64) -> WaitOptions {
    WaitOptions {
        timeout: Duration::from_millis(timeout_ms),
        poll_interval: Duration::from_millis(poll_ms),
        client_order_id: None,
    }
}

#[track_caller]
fn unknown(error: Error, status: Option<u16>) -> Box<trengy::PurchaseOutcomeUnknownError> {
    match error {
        Error::PurchaseOutcomeUnknown(e) => {
            assert_eq!(e.status, status, "{}", e.message);
            assert!(e.message.contains("outcome is unknown"));
            e
        }
        other => panic!("want Error::PurchaseOutcomeUnknown, got {other:?}"),
    }
}

#[track_caller]
fn api(error: Error) -> Box<trengy::ApiError> {
    match error {
        Error::Api(e) => e,
        other => panic!("want Error::Api, got {other:?}"),
    }
}

fn case(status: u16, content_type: &str, body: Value) -> (u16, String, Value) {
    (status, content_type.to_string(), body)
}

fn documented_refusals() -> Vec<(u16, String, Value)> {
    let mut cases: Vec<_> = [
        "insufficient_balance",
        "invalid_address",
        "receiver_not_activated",
        "invalid_resource_value",
        "invalid_rent_duration",
        "invalid_client_order_id",
        "key_daily_limit",
        "invalid_request",
    ]
    .iter()
    .map(|code| case(400, JSON, json!({"code": code, "message": "x"})))
    .collect();
    cases.extend([
        case(400, "application/json; charset=utf-8", json!({"code": "insufficient_balance", "message": "x"})),
        case(400, PROBLEM, json!({"title": "One or more validation errors occurred.", "status": 400, "errors": {"resourceValue": ["too small"]}})),
        case(401, PROBLEM, json!({"title": "Unauthorized"})),
        case(401, "text/html", json!("<html>Unauthorized</html>")),
        case(403, JSON, json!({"code": "forbidden", "message": "x"})),
        case(403, JSON, json!({"code": "recipient_not_allowed", "message": "x"})),
        case(409, JSON, json!({"code": "idempotency_conflict", "message": "x"})),
        case(409, JSON, json!({"code": "price_changed", "message": "x"})),
        case(429, JSON, json!({"code": "rate_limited", "message": "x"})),
        case(503, JSON, json!({"code": "system_inactive", "message": "x"})),
        case(503, JSON, json!({"code": "check_unavailable", "message": "x"})),
    ]);
    cases
}

fn undocumented_answers() -> Vec<(u16, String, Value)> {
    vec![
        case(403, "text/html", json!("<html>Forbidden</html>")),
        case(409, JSON, json!({"code": "rate_limited", "message": "x"})),
        case(400, JSON, json!({"errors": {"upstream": "unavailable"}})),
        case(
            400,
            JSON,
            json!({"errors": {"resourceValue": ["too small"]}}),
        ),
        case(400, PROBLEM, json!({"errors": {"upstream": "unavailable"}})),
        case(400, PROBLEM, json!({"errors": {}})),
        case(
            400,
            PROBLEM,
            json!({"code": "insufficient_balance", "message": "x"}),
        ),
        case(400, JSON, json!({"code": "forbidden", "message": "x"})),
        case(
            403,
            JSON,
            json!({"code": "insufficient_balance", "message": "x"}),
        ),
        case(403, JSON, json!({"message": "x"})),
        case(
            403,
            "text/plain",
            json!(r#"{"code":"forbidden","message":"x"}"#),
        ),
        case(429, JSON, json!({"code": "price_changed", "message": "x"})),
        case(400, "text/html", json!("<html>Bad Request</html>")),
        case(400, JSON, json!({"code": "brand_new_code", "message": "x"})),
        case(409, JSON, json!({"message": "x"})),
    ]
}

fn step(path: &'static str, (status, content_type, body): &(u16, String, Value)) -> Step {
    let step = match body {
        Value::String(text) => Step::text("POST", path, *status, text),
        other => Step::answer("POST", path, *status, other.clone()),
    };
    step.header("Content-Type", content_type)
}

type Purchase = fn(&Trengy, &str) -> Result<(), Error>;

fn purchases() -> [(&'static str, Purchase); 2] {
    [
        (ORDER, |c, cid| c.create_order(&order(cid)).map(|_| ())),
        (BATCH, |c, cid| {
            c.create_orders(&CreateOrdersRequest {
                client_order_id: cid.into(),
                items: vec![BatchItem::transfers(ADDRESS, 1)],
                expected_price: None,
            })
            .map(|_| ())
        }),
    ]
}

#[test]
fn documented_refusals_stay_refusals() {
    for (path, call) in purchases() {
        for answer in documented_refusals() {
            let fake = Fake::start();
            let client = fake.builder().max_retries(0).build().unwrap();
            fake.plan([step(path, &answer)]);
            let e = api(call(&client, "c3-r").unwrap_err());
            assert_eq!(e.status, answer.0, "{path} {answer:?}");
            assert_eq!(fake.charges(), 0);
        }
    }
}

#[test]
fn undocumented_answers_are_unknown() {
    for (path, call) in purchases() {
        for answer in undocumented_answers() {
            let fake = Fake::start();
            let client = fake.builder().max_retries(0).build().unwrap();
            fake.plan([step(path, &answer)]);
            unknown(call(&client, "c3-u").unwrap_err(), Some(answer.0));
        }
    }
}

#[test]
fn cut_bodies() {
    for (path, call) in purchases() {
        let fake = Fake::start();
        let client = fake.builder().max_retries(0).build().unwrap();
        fake.plan([Step {
            partial_body: true,
            ..Step::answer(
                "POST",
                path,
                401,
                json!({"title": "Unauthorized", "detail": "x".repeat(200)}),
            )
        }]);
        assert_eq!(
            api(call(&client, "c3-c").unwrap_err()).kind(),
            ApiErrorKind::Authentication
        );
        fake.plan([Step {
            partial_body: true,
            ..Step::answer(
                "POST",
                path,
                403,
                json!({"code": "forbidden", "message": "x".repeat(200)}),
            )
        }]);
        unknown(call(&client, "c3-c").unwrap_err(), Some(403));
    }
}

#[test]
fn batch_accepted_lost_429_then_503() {
    let fake = Fake::start();
    let client = fake
        .builder()
        .max_retry_delay(Duration::from_millis(20))
        .build()
        .unwrap();
    fake.plan([
        Step {
            drop_after_accept: true,
            ..Step::new("POST", BATCH)
        },
        Step::answer(
            "POST",
            BATCH,
            429,
            json!({"code": "rate_limited", "message": "x"}),
        )
        .header("Retry-After", "0"),
        Step::answer(
            "POST",
            BATCH,
            503,
            json!({"code": "system_inactive", "message": "x"}),
        )
        .header("Retry-After", "0")
        .header("X-Request-Id", "last-req"),
    ]);
    let e = unknown(client.create_orders(&batch("b-1")).unwrap_err(), Some(503));
    assert_eq!(
        (
            e.code.as_deref(),
            e.client_order_id.as_str(),
            e.request_id.as_deref()
        ),
        (Some("system_inactive"), "b-1", Some("last-req"))
    );
    assert_eq!(fake.charges(), 2);
    assert_eq!(fake.posts(BATCH).len(), 3);
}

#[test]
fn mixed_sequences_are_unknown() {
    let rl = || {
        Step::answer(
            "POST",
            ORDER,
            429,
            json!({"code": "rate_limited", "message": "x"}),
        )
        .header("Retry-After", "0")
    };
    let cu = || {
        Step::answer(
            "POST",
            ORDER,
            503,
            json!({"code": "check_unavailable", "message": "x"}),
        )
        .header("Retry-After", "0")
    };
    let cases: Vec<(Vec<Step>, u16, Option<&str>)> = vec![
        (vec![rl(), rl()], 429, Some("rate_limited")),
        (vec![cu(), cu()], 503, Some("check_unavailable")),
        (
            vec![Step::answer(
                "POST",
                ORDER,
                400,
                json!({"code": "insufficient_balance", "message": "x"}),
            )],
            400,
            Some("insufficient_balance"),
        ),
        (
            vec![
                Step::answer("POST", ORDER, 400, json!({"title": "bad", "errors": {}}))
                    .header("Content-Type", PROBLEM),
            ],
            400,
            None,
        ),
        (
            vec![Step::answer(
                "POST",
                ORDER,
                401,
                json!({"title": "Unauthorized"}),
            )],
            401,
            None,
        ),
        (
            vec![Step::answer(
                "POST",
                ORDER,
                409,
                json!({"code": "idempotency_conflict", "message": "x"}),
            )],
            409,
            Some("idempotency_conflict"),
        ),
    ];
    for (index, (steps, status, code)) in cases.into_iter().enumerate() {
        let fake = Fake::start();
        let client = fake
            .builder()
            .max_retry_delay(Duration::from_millis(20))
            .build()
            .unwrap();
        fake.plan([Step {
            drop_after_accept: true,
            ..Step::new("POST", ORDER)
        }]);
        fake.plan(steps);
        let e = unknown(
            client
                .create_order(&order(&format!("mix-{index}")))
                .unwrap_err(),
            Some(status),
        );
        assert_eq!(e.code.as_deref(), code);
        let posts = fake.posts(ORDER);
        assert!(posts.iter().all(|p| p.body == posts[0].body));
        assert_eq!(fake.charges(), 1);
    }
}

#[test]
fn status_503_without_documented_code_is_unknown() {
    let fake = Fake::start();
    let client = fake
        .builder()
        .max_retry_delay(Duration::from_millis(20))
        .build()
        .unwrap();
    fake.plan((0..3).map(|_| {
        Step::text("POST", ORDER, 503, "<html>overloaded</html>").header("Retry-After", "0")
    }));
    assert_eq!(
        unknown(client.create_order(&order("x")).unwrap_err(), Some(503)).code,
        None
    );
    assert_eq!(fake.posts(ORDER).len(), 3);
}

#[test]
fn refusals_to_the_end_stay_refusals() {
    let fake = Fake::start();
    let client = fake
        .builder()
        .max_retry_delay(Duration::from_millis(20))
        .build()
        .unwrap();
    fake.plan((0..3).map(|_| {
        Step::answer(
            "POST",
            ORDER,
            429,
            json!({"code": "rate_limited", "message": "x"}),
        )
        .header("Retry-After", "0")
    }));
    assert_eq!(
        api(client.create_order(&order("r-1")).unwrap_err()).kind(),
        ApiErrorKind::RateLimit
    );
    fake.plan((0..3).map(|_| {
        Step::answer(
            "POST",
            ORDER,
            503,
            json!({"code": "check_unavailable", "message": "x"}),
        )
        .header("Retry-After", "0")
    }));
    assert_eq!(
        api(client.create_order(&order("r-2")).unwrap_err()).kind(),
        ApiErrorKind::ServiceUnavailable
    );
    fake.plan([Step::answer(
        "POST",
        ORDER,
        403,
        json!({"code": "forbidden", "message": "x"}),
    )]);
    assert_eq!(
        api(client.create_order(&order("r-3")).unwrap_err()).kind(),
        ApiErrorKind::PermissionDenied
    );
    assert_eq!(fake.charges(), 0);
}

#[test]
fn unreadable_confirmation_is_unknown_without_polling() {
    for text in [
        "{}",
        "null",
        r#"{"id":"7","status":"Created","chargedInSun":1}"#,
        "<html>ok</html>",
        r#"{"id":7.5,"status":"Created","chargedInSun":1}"#,
        r#"{"id":9007199254740993,"status":"Created","chargedInSun":1}"#,
    ] {
        let fake = Fake::start();
        fake.plan([Step::text("POST", ORDER, 200, text).header("Content-Type", JSON)]);
        unknown(
            fake.client()
                .buy_and_wait(&order("c-1"), &wait(1000, 10))
                .unwrap_err(),
            Some(200),
        );
        assert!(fake.status_gets().is_empty());
    }
}

#[test]
fn batch_without_one_order_per_item_is_unknown() {
    let fake = Fake::start();
    let client = fake.client();
    for (index, body) in [
        json!({"chargedInSun": 1, "replayed": false}),
        json!({"orders": [{"id": 1, "status": "Created"}], "chargedInSun": 1}),
        json!({"orders": {"0": {"id": 1, "status": "Created"}, "1": {"id": 2, "status": "Created"}}, "chargedInSun": 1}),
    ]
    .into_iter()
    .enumerate()
    {
        fake.plan([Step::answer("POST", BATCH, 200, body)]);
        unknown(client.create_orders(&batch(&format!("bb-{index}"))).unwrap_err(), Some(200));
    }
}

#[test]
fn whole_float_is_a_whole_number() {
    let fake = Fake::start();
    fake.plan([Step::text(
        "POST",
        ORDER,
        200,
        r#"{"id":17.0,"status":"Created","chargedInSun":32000.0,"priceInSun":38.0,"balance":1.5}"#,
    )]);
    let accepted = fake.client().create_order(&order("w-17")).unwrap();
    assert_eq!((accepted.id, accepted.charged_in_sun), (17, 32000));
}

#[test]
fn cut_body_is_a_lost_connection() {
    let fake = Fake::start();
    let client = fake
        .builder()
        .max_retry_delay(Duration::from_millis(20))
        .build()
        .unwrap();
    fake.plan([Step {
        partial_body: true,
        ..Step::new("POST", ORDER)
    }]);
    assert_eq!(client.create_order(&order("cut-1")).unwrap().id, 1000);
    assert_eq!(fake.charges(), 1);
    let posts = fake.posts(ORDER);
    assert_eq!(posts.len(), 2);
    assert_eq!(posts[0].body, posts[1].body);
    fake.plan((0..3).map(|_| Step {
        partial_body: true,
        ..Step::new("POST", BATCH).header("X-Request-Id", "cut-req")
    }));
    let e = unknown(
        client.create_orders(&batch("cut-2")).unwrap_err(),
        Some(200),
    );
    assert_eq!(e.request_id.as_deref(), Some("cut-req"));
}

#[test]
fn slow_status_request_is_cut() {
    let fake = Fake::start();
    fake.set(|s| s.status_sequence = vec!["ResourcesDelegated".into()]);
    let client = fake.client();
    let accepted = client.create_order(&order("w-1")).unwrap();
    fake.plan([Step {
        delay: Duration::from_millis(1500),
        ..Step::new("GET", STATUS)
    }]);
    let started = Instant::now();
    match client
        .wait_for_order(accepted.id, &wait(200, 10))
        .unwrap_err()
    {
        Error::WaitTimeout(e) => assert_eq!(e.order_id, accepted.id),
        other => panic!("{other:?}"),
    }
    assert!(
        started.elapsed() < Duration::from_millis(800),
        "{:?}",
        started.elapsed()
    );
}

#[test]
fn slow_body_is_cut() {
    let fake = Fake::start();
    fake.set(|s| s.status_sequence = vec!["ResourcesDelegated".into()]);
    let client = fake.client();
    let accepted = client.create_order(&order("w-1b")).unwrap();
    fake.plan([Step {
        slow_body: Duration::from_millis(1500),
        ..Step::new("GET", STATUS)
    }]);
    let started = Instant::now();
    assert!(matches!(
        client
            .wait_for_order(accepted.id, &wait(300, 10))
            .unwrap_err(),
        Error::WaitTimeout(_)
    ));
    assert!(
        started.elapsed() < Duration::from_millis(800),
        "{:?}",
        started.elapsed()
    );
}

#[test]
fn retry_after_longer_than_time_left() {
    let fake = Fake::start();
    let client = fake.client();
    let accepted = client.create_order(&order("w-2")).unwrap();
    fake.plan([Step::answer(
        "GET",
        STATUS,
        429,
        json!({"code": "rate_limited", "message": "x"}),
    )
    .header("Retry-After", "5")]);
    let started = Instant::now();
    assert!(matches!(
        client
            .wait_for_order(accepted.id, &wait(1000, 10))
            .unwrap_err(),
        Error::WaitTimeout(_)
    ));
    assert!(started.elapsed() < Duration::from_millis(600));
    assert_eq!(fake.status_gets().len(), 1);
}

#[test]
fn no_request_after_the_limit() {
    let fake = Fake::start();
    fake.set(|s| s.status_sequence = vec!["Created".into(), "Pending".into()]);
    let client = fake.client();
    let accepted = client.create_order(&order("w-3")).unwrap();
    let started = Instant::now();
    assert!(matches!(
        client
            .wait_for_order(accepted.id, &wait(250, 100))
            .unwrap_err(),
        Error::WaitTimeout(_)
    ));
    assert!(fake
        .status_gets()
        .iter()
        .all(|r| r.at.duration_since(started) < Duration::from_millis(250)));
    assert!(
        started.elapsed() < Duration::from_millis(300),
        "{:?}",
        started.elapsed()
    );
}

#[test]
fn answer_after_the_deadline_is_not_used() {
    let fake = Fake::start();
    fake.set(|s| s.status_sequence = vec!["Created".into(), "ResourcesDelegated".into()]);
    let accepted = fake.client().create_order(&order("g-1")).unwrap();
    // The logger runs after the answer is read: it delays the answer beyond the deadline.
    let slow = fake
        .builder()
        .log(|e| {
            if e.event == "response" {
                thread::sleep(Duration::from_millis(120))
            }
        })
        .build()
        .unwrap();
    assert!(matches!(
        slow.wait_for_order(accepted.id, &wait(55, 10)).unwrap_err(),
        Error::WaitTimeout(_)
    ));
}

#[test]
fn check_fails_after_acceptance() {
    let fake = Fake::start();
    fake.plan([Step::answer(
        "GET",
        STATUS,
        401,
        json!({"title": "Unauthorized"}),
    )]);
    match fake
        .client()
        .buy_and_wait(&order("o-17"), &wait(1000, 10))
        .unwrap_err()
    {
        Error::OrderCheckFailed(e) => {
            assert_eq!(
                (
                    e.order_id,
                    e.client_order_id.as_deref(),
                    e.last_status.as_deref()
                ),
                (1000, Some("o-17"), None)
            );
            assert!(
                matches!(e.cause.as_deref(), Some(Error::Api(a)) if a.kind() == ApiErrorKind::Authentication)
            );
            assert!(e.message.contains("was accepted"));
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(fake.charges(), 1);
}

#[test]
fn status_of_another_order_is_check_failed() {
    for body in [
        json!({"id": 999, "status": "ResourcesDelegated"}),
        json!({"status": "ResourcesDelegated"}),
    ] {
        let fake = Fake::start();
        fake.plan([Step::answer("GET", STATUS, 200, body)]);
        match fake
            .client()
            .buy_and_wait(&order("b-1"), &wait(1000, 10))
            .unwrap_err()
        {
            Error::OrderCheckFailed(e) => assert_eq!(e.order_id, 1000),
            other => panic!("{other:?}"),
        }
    }
}

#[test]
fn final_status_of_the_purchase_answer_is_returned_without_get() {
    let fake = Fake::start();
    fake.plan([
        Step::answer("POST", ORDER, 200, json!({"id": 1000, "status": "Refunded", "chargedInSun": 0, "priceInSun": 38, "balance": 1})),
        Step::answer("GET", STATUS, 401, json!({"title": "Unauthorized"})),
    ]);
    let result = fake
        .client()
        .buy_and_wait(&order("b-2"), &wait(1000, 10))
        .unwrap();
    assert!(matches!(&result, BuyAndWaitResult::Accepted(a) if a.status == "Refunded"));
    assert_eq!(result.id(), 1000);
    assert!(fake.status_gets().is_empty());
}

#[test]
fn key_removed_from_every_field_and_log() {
    let fake = Fake::start();
    let logs = Arc::new(Mutex::new(Vec::new()));
    let sink = logs.clone();
    let client = fake
        .builder()
        .max_retry_delay(Duration::from_millis(20))
        .log(move |e| sink.lock().unwrap().push(e.clone()))
        .build()
        .unwrap();
    fake.set(|s| {
        s.echo_key = true;
        s.balance_sun = 0
    });
    let first = client.create_order(&order("k-1")).unwrap_err();
    fake.plan([
        Step::answer("GET", "/account/info", 400, json!({"code": "x"}))
            .without_header("X-Request-Id"),
    ]);
    let second = client.get_account_info().unwrap_err();
    fake.plan([
        Step {
            drop_after_accept: true,
            ..Step::new("POST", ORDER)
        },
        Step::answer("POST", ORDER, 400, json!({"code": "insufficient_balance"})),
    ]);
    let third = client.create_order(&order("k-2")).unwrap_err();
    for error in [&first, &second, &third] {
        for text in [error.to_string(), format!("{error:?}")] {
            assert!(!text.contains(TEST_KEY), "{text}");
        }
    }
    let e = unknown(first, Some(400));
    assert_eq!(
        (e.request_id.as_deref(), e.code.as_deref()),
        (Some("hdr-[REDACTED]"), Some("code-[REDACTED]"))
    );
    assert_eq!(api(second).request_id.as_deref(), Some("body-[REDACTED]"));
    unknown(third, Some(400));
    assert!(!format!("{:?}", logs.lock().unwrap()).contains(TEST_KEY));
}

#[test]
fn last_status_never_carries_the_key() {
    let fake = Fake::start();
    fake.set(|s| s.status_sequence = vec!["Created".into(), "Pending".into()]);
    let client = fake.client();
    let accepted = client.create_order(&order("f-1")).unwrap();
    fake.plan([Step::answer(
        "GET",
        STATUS,
        200,
        json!({"id": accepted.id, "status": format!("Pending-{TEST_KEY}")}),
    )]);
    match client
        .wait_for_order(accepted.id, &wait(100, 10))
        .unwrap_err()
    {
        Error::WaitTimeout(e) => {
            let last = e.last_status.clone().unwrap();
            assert!(!last.contains(TEST_KEY) && !e.message.contains(TEST_KEY));
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn cleaning_keeps_field_names_and_numbers() {
    let fake = Fake::start();
    let client = Trengy::builder()
        .api_key("maximumEnergyAvailable")
        .base_url(&fake.url)
        .build()
        .unwrap();
    fake.plan([Step::answer(
        "GET",
        "/energy/info",
        400,
        json!({"code": "x", "maximumEnergyAvailable": 5, "note": "maximumEnergyAvailable"}),
    )]);
    let e = api(client.get_energy_info(false).unwrap_err());
    let details = e.details.unwrap();
    assert_eq!(
        (
            details["maximumEnergyAvailable"].clone(),
            details["note"].clone()
        ),
        (json!(5), json!("[REDACTED]"))
    );
    assert_eq!(e.code.as_deref(), Some("x"));
}
