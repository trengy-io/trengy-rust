mod common;

use std::time::{Duration, Instant};

use common::*;
use serde_json::json;
use trengy::{
    is_final_status, ApiErrorKind, BatchItem, CreateOrderRequest, CreateOrdersRequest, Error,
    OrderKind, Trengy, WaitOptions,
};

fn fast(timeout_ms: u64) -> WaitOptions {
    WaitOptions {
        timeout: Duration::from_millis(timeout_ms),
        poll_interval: Duration::from_millis(10),
        client_order_id: None,
    }
}

#[track_caller]
fn api(error: Error) -> Box<trengy::ApiError> {
    match error {
        Error::Api(e) => e,
        other => panic!("want Error::Api, got {other:?}"),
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

#[test]
fn buy_and_wait_success() {
    let fake = Fake::start();
    let result = fake
        .client()
        .buy_and_wait(&order("order-1"), &fast(5000))
        .unwrap();
    assert_eq!(result.status(), "ResourcesDelegated");
    let trengy::BuyAndWaitResult::Order(o) = result else {
        panic!()
    };
    assert_eq!(o.client_order_id.as_deref(), Some("order-1"));
    assert_eq!(o.extra["someFutureField"], "ignored by clients");
    assert_eq!(fake.charges(), 1);
    let post = &fake.posts("/energy/order")[0];
    assert_eq!(
        post.body,
        format!(
            r#"{{"receiveAddress":"{ADDRESS}","resourceValue":65000,"rentDurationInHours":1,"clientOrderId":"order-1"}}"#
        )
    );
    assert_eq!(post.headers["x-api-key"], TEST_KEY);
}

#[test]
fn refunded_is_returned() {
    let fake = Fake::start();
    fake.set(|s| s.status_sequence = vec!["Created".into(), "Refunded".into()]);
    assert_eq!(
        fake.client()
            .buy_and_wait(&order("o"), &fast(5000))
            .unwrap()
            .status(),
        "Refunded"
    );
}

#[test]
fn wait_timeout_carries_order_number() {
    let fake = Fake::start();
    fake.set(|s| s.status_sequence = vec!["Created".into(), "Pending".into()]);
    let options = WaitOptions {
        timeout: Duration::from_millis(200),
        poll_interval: Duration::from_millis(20),
        client_order_id: None,
    };
    match fake
        .client()
        .buy_and_wait(&order("slow-1"), &options)
        .unwrap_err()
    {
        Error::WaitTimeout(e) => {
            assert_eq!(e.order_id, 1000);
            assert_eq!(e.client_order_id.as_deref(), Some("slow-1"));
            assert_eq!(e.last_status.as_deref(), Some("Pending"));
            assert!(e.message.contains("Order 1000 was accepted"));
            assert!(e.message.contains(r#"not "not bought""#));
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(fake.charges(), 1);
}

#[test]
fn drop_after_accepted_purchase_no_second_charge() {
    let fake = Fake::start();
    let (client, logs) = fake.client_with_logs();
    fake.plan([Step {
        drop_after_accept: true,
        ..Step::new("POST", "/energy/order")
    }]);
    assert_eq!(client.create_order(&order("drop-1")).unwrap().id, 1000);
    assert_eq!(fake.charges(), 1);
    let posts = fake.posts("/energy/order");
    assert_eq!(posts.len(), 2);
    assert_eq!(posts[0].body, posts[1].body);
    assert!(logs
        .lock()
        .unwrap()
        .iter()
        .any(|e| e.event == "connection_error"));
}

#[test]
fn drop_every_attempt_names_client_order_id() {
    let fake = Fake::start();
    let client = fake
        .builder()
        .max_retry_delay(Duration::from_millis(20))
        .build()
        .unwrap();
    fake.plan((0..3).map(|_| Step {
        drop: true,
        ..Step::new("POST", "/energy/order")
    }));
    let e = unknown(client.create_order(&order("drop-2")).unwrap_err(), None);
    assert_eq!(e.client_order_id, "drop-2");
    assert!(e
        .message
        .contains("same client_order_id and the same parameters"));
    assert_eq!(fake.posts("/energy/order").len(), 3);
    fake.plan((0..3).map(|_| Step {
        drop: true,
        ..Step::new("GET", "/account/balance")
    }));
    assert!(matches!(
        client.get_balance().unwrap_err(),
        Error::Connection(_)
    ));
}

#[test]
fn errors_by_status() {
    let fake = Fake::start();
    let client = fake.client();
    fake.set(|s| s.balance_sun = 0);
    let e = api(client.create_order(&order("o-1")).unwrap_err());
    assert_eq!(
        (
            e.status,
            e.kind(),
            e.code.as_deref(),
            e.request_id.as_deref()
        ),
        (
            400,
            ApiErrorKind::BadRequest,
            Some("insufficient_balance"),
            Some("req-1")
        )
    );
    fake.set(|s| s.balance_sun = 100_000_000);

    fake.plan([Step::answer("POST", "/energy/order", 400, json!({"title": "One or more validation errors occurred.", "status": 400, "errors": {"resourceValue": ["bad"]}}))
        .header("Content-Type", "application/problem+json")]);
    let e = api(client.create_order(&order("o-2")).unwrap_err());
    assert_eq!(e.code, None);
    assert_eq!(
        e.details.as_ref().unwrap()["errors"],
        json!({"resourceValue": ["bad"]})
    );

    fake.plan([Step::text(
        "GET",
        "/energy/order/*",
        400,
        "Invalid deposit hash",
    )]);
    let e = api(client.get_deposit_order(&"a".repeat(64)).unwrap_err());
    assert!(e.details.is_none() && e.message.contains("Invalid deposit hash"));

    fake.plan([Step::text("GET", "/energy/info", 200, "<html>oops</html>")]);
    let e = api(client.get_energy_info(false).unwrap_err());
    assert_eq!((e.status, e.code.as_deref()), (200, None));

    let wrong = Trengy::builder()
        .api_key("TEST-WRONG-KEY-0123456789")
        .base_url(&fake.url)
        .build()
        .unwrap();
    let e = api(wrong.get_balance().unwrap_err());
    assert_eq!((e.status, e.kind()), (401, ApiErrorKind::Authentication));

    client.create_order(&order("same")).unwrap();
    let e = api(client
        .create_order(&CreateOrderRequest {
            resource_value: 70000,
            ..order("same")
        })
        .unwrap_err());
    assert_eq!(
        (e.kind(), e.code.as_deref()),
        (ApiErrorKind::Conflict, Some("idempotency_conflict"))
    );
    let e = api(client
        .create_order(&CreateOrderRequest {
            expected_price: Some(40),
            ..order("p")
        })
        .unwrap_err());
    assert_eq!(e.code.as_deref(), Some("price_changed"));
    assert_eq!(e.details.as_ref().unwrap()["energyUnitPriceInSun"], 38);

    fake.plan([Step::answer(
        "GET",
        "/account/info",
        418,
        json!({"code": "brand_new_code", "message": "x"}),
    )]);
    let e = api(client.get_account_info().unwrap_err());
    assert_eq!(
        (e.status, e.kind(), e.code.as_deref()),
        (418, ApiErrorKind::Other, Some("brand_new_code"))
    );
    assert_eq!(fake.charges(), 1);
}

#[test]
fn rate_limit_retry_after() {
    let fake = Fake::start();
    let (client, logs) = fake.client_with_logs();
    fake.plan([Step::answer(
        "POST",
        "/energy/order",
        429,
        json!({"code": "rate_limited", "message": "slow down"}),
    )
    .header("Retry-After", "1")]);
    let started = Instant::now();
    assert_eq!(client.create_order(&order("rl-1")).unwrap().id, 1000);
    assert!(started.elapsed() >= Duration::from_millis(900));
    let posts = fake.posts("/energy/order");
    assert_eq!(posts.len(), 2);
    assert_eq!(posts[0].body, posts[1].body);
    assert!(logs.lock().unwrap().iter().any(|e| e.event == "retry"
        && e.status == Some(429)
        && e.delay == Some(Duration::from_secs(1))));

    let strict = fake
        .builder()
        .max_retry_delay(Duration::from_secs(5))
        .build()
        .unwrap();
    fake.plan([Step::answer(
        "GET",
        "/account/balance",
        429,
        json!({"code": "rate_limited", "message": "x"}),
    )
    .header("Retry-After", "120")]);
    let e = api(strict.get_balance().unwrap_err());
    assert_eq!(
        (e.kind(), e.retry_after, e.code.as_deref()),
        (ApiErrorKind::RateLimit, Some(120), Some("rate_limited"))
    );
}

#[test]
fn service_unavailable() {
    let fake = Fake::start();
    let client = fake.client();
    fake.plan([Step::answer(
        "POST",
        "/energy/order",
        503,
        json!({"code": "check_unavailable", "message": "x"}),
    )
    .header("Retry-After", "0")]);
    assert_eq!(client.create_order(&order("u-1")).unwrap().id, 1000);
    fake.plan((0..3).map(|_| {
        Step::answer(
            "POST",
            "/energy/order",
            503,
            json!({"code": "system_inactive", "message": "paused"}),
        )
        .header("Retry-After", "0")
    }));
    let e = api(client.create_order(&order("u-2")).unwrap_err());
    assert_eq!(
        (e.kind(), e.code.as_deref()),
        (ApiErrorKind::ServiceUnavailable, Some("system_inactive"))
    );
    assert_eq!(fake.charges(), 1);
}

#[test]
fn server_errors_on_purchase_are_not_repeated() {
    let steps = [
        Step::answer("POST", "/energy/order", 500, json!({"title": "x"})),
        Step::text("POST", "/energy/order", 502, "<html>bad gateway</html>"),
        Step::text("POST", "/energy/order", 504, "<html>timeout</html>"),
        Step::answer("POST", "/energy/order", 301, json!({}))
            .header("Location", "https://example.com/"),
    ];
    for step in steps {
        let fake = Fake::start();
        let status = step.status;
        fake.plan([step]);
        unknown(
            fake.client().create_order(&order("o-1")).unwrap_err(),
            Some(status),
        );
        assert_eq!(fake.posts("/energy/order").len(), 1);
    }
}

#[test]
fn unknown_fields_and_statuses() {
    let fake = Fake::start();
    let client = fake.client();
    assert_eq!(
        client.get_energy_info(false).unwrap().extra["brandNewField"],
        json!({"nested": true})
    );
    fake.set(|s| {
        s.status_sequence = vec![
            "Created".into(),
            "QuantumQueued".into(),
            "ResourcesDelegated".into(),
        ]
    });
    assert_eq!(
        client
            .buy_and_wait(&order("o-1"), &fast(5000))
            .unwrap()
            .status(),
        "ResourcesDelegated"
    );
    assert!(!is_final_status("QuantumQueued", OrderKind::Api));
    assert!(is_final_status("Failed", OrderKind::Deposit));
    assert!(!is_final_status("Failed", OrderKind::Api));
}

#[test]
fn key_never_leaks() {
    let fake = Fake::start();
    let (client, logs) = fake.client_with_logs();
    fake.set(|s| {
        s.leak_key = true;
        s.balance_sun = 0
    });
    let sink = logs.clone();
    let offline = Trengy::builder()
        .api_key(TEST_KEY)
        .base_url("http://127.0.0.1:1/api/v1")
        .max_retries(1)
        .max_retry_delay(Duration::from_millis(10))
        .log(move |e| sink.lock().unwrap().push(e.clone()))
        .build()
        .unwrap();
    let errors = [
        client.create_order(&order("o-1")).unwrap_err(),
        offline.get_balance().unwrap_err(),
        offline.create_order(&order("x")).unwrap_err(),
    ];
    for error in &errors {
        for text in [
            error.to_string(),
            format!("{error:?}"),
            format!("{error:#?}"),
        ] {
            assert!(!text.contains(TEST_KEY), "{text}");
        }
    }
    assert!(errors[0].to_string().contains("[REDACTED]"));
    assert!(!format!("{:?}", logs.lock().unwrap()).contains(TEST_KEY));
    assert!(!format!("{client:?} {client:#?}").contains(TEST_KEY));
    assert!(!format!("{:?}", fake.builder()).contains(TEST_KEY));
    assert!(fake.seen().iter().all(|r| !r.url.contains(TEST_KEY)));
}

#[test]
fn redirect_refused() {
    let fake = Fake::start();
    let other = Fake::start();
    fake.plan([Step::answer("GET", "/account/balance", 302, json!({}))
        .header("Location", &format!("{}/account/balance", other.url))]);
    let e = api(fake.client().get_balance().unwrap_err());
    assert_eq!(e.status, 302);
    assert!(e.message.contains("redirect refused"));
    assert!(other.seen().is_empty());
}

type Call<'a> = Box<dyn Fn() -> Result<(), Error> + 'a>;

#[test]
fn arguments_checked_before_sending() {
    let fake = Fake::start();
    let c = fake.client();
    let item = |t| BatchItem::transfers(ADDRESS, t);
    let calls: Vec<(&str, Call)> = vec![
        (
            "empty id",
            Box::new(|| c.create_order(&order("")).map(|_| ())),
        ),
        (
            "65 characters",
            Box::new(|| c.create_order(&order(&"x".repeat(65))).map(|_| ())),
        ),
        (
            "40 astral",
            Box::new(|| c.create_order(&order(&"\u{1F600}".repeat(40))).map(|_| ())),
        ),
        (
            "31999",
            Box::new(|| {
                c.create_order(&CreateOrderRequest {
                    resource_value: 31_999,
                    ..order("x")
                })
                .map(|_| ())
            }),
        ),
        (
            "no address",
            Box::new(|| {
                c.create_order(&CreateOrderRequest {
                    receive_address: String::new(),
                    ..order("x")
                })
                .map(|_| ())
            }),
        ),
        (
            "expected 0",
            Box::new(|| {
                c.create_order(&CreateOrderRequest {
                    expected_price: Some(0),
                    ..order("x")
                })
                .map(|_| ())
            }),
        ),
        (
            "batch no id",
            Box::new(|| c.create_orders(&batch("")).map(|_| ())),
        ),
        (
            "item address",
            Box::new(|| {
                c.create_orders(&CreateOrdersRequest {
                    items: vec![BatchItem::transfers("", 1)],
                    ..batch("x")
                })
                .map(|_| ())
            }),
        ),
        (
            "31 transfers",
            Box::new(|| {
                c.create_orders(&CreateOrdersRequest {
                    items: vec![item(31)],
                    ..batch("x")
                })
                .map(|_| ())
            }),
        ),
        (
            "no amount",
            Box::new(|| {
                c.create_orders(&CreateOrdersRequest {
                    items: vec![BatchItem {
                        receive_address: ADDRESS.into(),
                        resource_value: None,
                        transfers: None,
                    }],
                    ..batch("x")
                })
                .map(|_| ())
            }),
        ),
        (
            "mixed",
            Box::new(|| {
                c.create_orders(&CreateOrdersRequest {
                    items: vec![
                        BatchItem::transfers(ADDRESS, 1),
                        BatchItem::energy(ADDRESS, 40000),
                    ],
                    ..batch("x")
                })
                .map(|_| ())
            }),
        ),
        (
            "both",
            Box::new(|| {
                c.quote(&[BatchItem {
                    receive_address: ADDRESS.into(),
                    resource_value: Some(100),
                    transfers: Some(1),
                }])
                .map(|_| ())
            }),
        ),
        (
            "21 items",
            Box::new(|| {
                c.create_orders(&CreateOrdersRequest {
                    items: vec![BatchItem::transfers(ADDRESS, 1); 21],
                    ..batch("x")
                })
                .map(|_| ())
            }),
        ),
        (
            "limit 101",
            Box::new(|| c.list_orders(None, Some(101)).map(|_| ())),
        ),
        (
            "page 0",
            Box::new(|| c.list_orders(Some(0), None).map(|_| ())),
        ),
        ("order id 0", Box::new(|| c.get_order(0).map(|_| ()))),
        (
            "deposit ../",
            Box::new(|| c.get_deposit_order("../account/info").map(|_| ())),
        ),
        (
            "wait key",
            Box::new(|| {
                c.wait_for_order(
                    1000,
                    &WaitOptions {
                        client_order_id: Some(format!("id-{TEST_KEY}")),
                        ..WaitOptions::default()
                    },
                )
                .map(|_| ())
            }),
        ),
        (
            "id with key",
            Box::new(|| {
                c.create_order(&order(&format!("id-{TEST_KEY}")))
                    .map(|_| ())
            }),
        ),
    ];
    for (name, call) in calls {
        match call() {
            Err(Error::InvalidArgument(message)) => assert!(!message.contains(TEST_KEY), "{name}"),
            other => panic!("{name}: {other:?}"),
        }
    }
    assert!(fake.seen().is_empty());
    c.create_order(&order(&"\u{1F600}".repeat(32))).unwrap();
    c.list_orders(None, Some(100)).unwrap();
    assert_eq!(fake.seen().len(), 2);
}

#[test]
fn every_method_path() {
    let fake = Fake::start();
    let c = fake.client();
    c.get_energy_info(true).unwrap();
    c.get_deposit_order(&"b".repeat(64)).unwrap();
    let accepted = c
        .create_order(&CreateOrderRequest {
            expected_price: Some(38),
            ..order("all-1")
        })
        .unwrap();
    let items = vec![
        BatchItem::transfers(ADDRESS, 1),
        BatchItem::transfers(ADDRESS, 2),
    ];
    let request = CreateOrdersRequest {
        items: items.clone(),
        client_order_id: "batch-1".into(),
        expected_price: None,
    };
    let first = c.create_orders(&request).unwrap();
    assert_eq!((first.orders.len(), first.replayed), (2, false));
    assert!(c.create_orders(&request).unwrap().replayed);
    assert_eq!(
        c.quote(&[BatchItem::transfers(ADDRESS, 2)]).unwrap().items[0].transfers,
        Some(2)
    );
    assert_eq!(c.get_order(accepted.id).unwrap().id, accepted.id);
    let page = c.list_orders(Some(1), Some(2)).unwrap();
    assert_eq!((page.orders.len(), page.has_more), (2, true));
    assert!(c.get_account_info().unwrap().recharge_address.ready);
    assert!(c.get_balance().unwrap().balance > 0.0);
    assert_eq!(
        c.get_recharge_address().unwrap().address.as_deref(),
        Some(ADDRESS)
    );
    assert_eq!(fake.charges(), 3);
    let seen = fake.seen();
    let paths: Vec<String> = seen
        .iter()
        .map(|r| format!("{} {}", r.method, r.url.replacen("/api/v1", "", 1)))
        .collect();
    assert_eq!(
        paths,
        vec![
            "GET /energy/info?extended=1".to_string(),
            format!("GET /energy/order/{}", "b".repeat(64)),
            "POST /energy/order".into(),
            "POST /energy/orders".into(),
            "POST /energy/orders".into(),
            "POST /energy/quote".into(),
            format!("GET /energy/order/api/{}", accepted.id),
            "GET /energy/orders?page=1&limit=2".into(),
            "GET /account/info".into(),
            "GET /account/balance".into(),
            "GET /account/recharge-address".into(),
        ]
    );
    assert!(seen
        .iter()
        .all(|r| r.headers["user-agent"] == "trengy-rust/0.1.0"));
    assert_eq!(
        fake.posts("/energy/order")[0].body,
        format!(
            r#"{{"receiveAddress":"{ADDRESS}","resourceValue":65000,"rentDurationInHours":1,"clientOrderId":"all-1","expectedPrice":38}}"#
        )
    );
    assert_eq!(
        fake.posts("/energy/orders")[0].body,
        format!(
            r#"{{"items":[{{"receiveAddress":"{ADDRESS}","transfers":1}},{{"receiveAddress":"{ADDRESS}","transfers":2}}],"rentDurationInHours":1,"clientOrderId":"batch-1"}}"#
        )
    );
    assert_eq!(
        fake.posts("/energy/quote")[0].body,
        format!(
            r#"{{"items":[{{"receiveAddress":"{ADDRESS}","transfers":2}}],"rentDurationInHours":1}}"#
        )
    );
}

#[test]
fn base_url_key_and_option_rules() {
    let bad = [
        Trengy::builder().base_url("http://trengy.io/api/v1"),
        Trengy::builder().base_url("https://user:pass@trengy.io/api/v1"),
        Trengy::builder().base_url("https://trengy.io/api/v1?x=1"),
        Trengy::builder().api_key("a\r\nX-Evil: 1-0123456789"),
        Trengy::builder().api_key("ключ-секрет-1234567890"),
        Trengy::builder().api_key("key with space 0123456789"),
        Trengy::builder().api_key("short-key"),
        Trengy::builder().max_retries(11),
        Trengy::builder().timeout(Duration::ZERO),
    ];
    for builder in bad {
        match builder.build() {
            Err(Error::InvalidArgument(message)) => {
                for secret in ["ключ", "key with space", "short-key", "X-Evil"] {
                    assert!(!message.contains(secret), "{message}");
                }
            }
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(
        Trengy::builder().api_key("").build().unwrap().base_url(),
        "https://trengy.io/api/v1"
    );
}

#[test]
fn keyed_methods_need_key() {
    let fake = Fake::start();
    let anonymous = Trengy::builder()
        .api_key("")
        .base_url(&fake.url)
        .build()
        .unwrap();
    assert!(!anonymous.has_api_key());
    assert_eq!(
        anonymous
            .get_energy_info(false)
            .unwrap()
            .energy_unit_price_in_sun,
        38
    );
    assert_eq!(
        anonymous.get_deposit_order(&"A".repeat(64)).unwrap().status,
        "Pending"
    );
    match anonymous.get_balance().unwrap_err() {
        Error::NoApiKey(message) => assert!(message.contains("needs an API key")),
        other => panic!("{other:?}"),
    }
    assert!(fake
        .seen()
        .iter()
        .all(|r| !r.headers.contains_key("x-api-key")));
}

#[test]
fn pause_limit_and_read_repeats() {
    let fake = Fake::start();
    let quick = fake
        .builder()
        .max_retry_delay(Duration::ZERO)
        .build()
        .unwrap();
    fake.plan((0..3).map(|_| Step {
        drop: true,
        ..Step::new("GET", "/account/balance")
    }));
    let started = Instant::now();
    assert!(matches!(
        quick.get_balance().unwrap_err(),
        Error::Connection(_)
    ));
    assert!(started.elapsed() < Duration::from_millis(300));
    assert_eq!(fake.seen().len(), 3);
    fake.plan([
        Step::text("GET", "/account/balance", 502, "bad gateway"),
        Step::text("GET", "/account/balance", 504, "timeout"),
    ]);
    quick.get_balance().unwrap();
    assert_eq!(fake.seen().len(), 6);
}
