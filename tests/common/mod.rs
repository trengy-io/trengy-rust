//! A fake Trengy API for tests. It keeps orders in memory and charges a balance, so tests can count charges.
//! `plan` forces answers or dropped connections: `status` with `body` and `headers` (a header set to None is
//! not sent), `drop`, `drop_after_accept` (charge, then close), `partial_body` (half a body, then close),
//! `delay` before answering, `slow_body` between the two halves of the body.
#![allow(dead_code)]

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Map, Value};
use trengy::{CreateOrderRequest, CreateOrdersRequest, LogEvent, Trengy, TrengyBuilder};

/// A synthetic marker, not a real key format.
pub const TEST_KEY: &str = "TEST-KEY-not-a-real-key-0123456789";
pub const ADDRESS: &str = "TXYZopYRdj2D9XRtbG411XZZ3kM5VkAeBf";

#[derive(Clone, Debug)]
pub enum Body {
    Json(Value),
    Text(String),
}

#[derive(Clone, Debug, Default)]
pub struct Step {
    pub method: &'static str,
    /// The path without /api/v1, or a prefix when it ends with "*".
    pub path: &'static str,
    pub status: u16,
    pub body: Option<Body>,
    pub headers: Vec<(&'static str, Option<String>)>,
    pub drop: bool,
    pub drop_after_accept: bool,
    pub partial_body: bool,
    pub delay: Duration,
    pub slow_body: Duration,
}

impl Step {
    pub fn new(method: &'static str, path: &'static str) -> Self {
        Step {
            method,
            path,
            ..Default::default()
        }
    }
    pub fn answer(method: &'static str, path: &'static str, status: u16, body: Value) -> Self {
        Step {
            method,
            path,
            status,
            body: Some(Body::Json(body)),
            ..Default::default()
        }
    }
    pub fn text(method: &'static str, path: &'static str, status: u16, text: &str) -> Self {
        Step {
            method,
            path,
            status,
            body: Some(Body::Text(text.to_string())),
            ..Default::default()
        }
    }
    pub fn header(mut self, name: &'static str, value: &str) -> Self {
        self.headers.push((name, Some(value.to_string())));
        self
    }
    pub fn without_header(mut self, name: &'static str) -> Self {
        self.headers.push((name, None));
        self
    }
}

#[derive(Clone, Debug)]
pub struct Seen {
    pub method: String,
    pub url: String,
    pub headers: HashMap<String, String>,
    pub body: String,
    pub at: Instant,
}

struct Order {
    id: i64,
    client_order_id: Value,
    receive_address: String,
    resource_value: i64,
    charged_in_sun: i64,
    polls: usize,
    sequence: Vec<String>,
}

pub struct State {
    pub requests: Vec<Seen>,
    pub plan: Vec<Step>,
    orders: HashMap<i64, Order>,
    order_ids: Vec<i64>,
    by_client_id: HashMap<String, (Vec<i64>, String, i64)>,
    pub charges: usize,
    next_id: i64,
    pub price: i64,
    pub balance_sun: i64,
    pub status_sequence: Vec<String>,
    pub leak_key: bool,
    pub echo_key: bool,
}

#[derive(Clone)]
pub struct Fake {
    pub url: String,
    pub state: Arc<Mutex<State>>,
}

impl Fake {
    pub fn start() -> Fake {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/api/v1", listener.local_addr().unwrap());
        let state = Arc::new(Mutex::new(State {
            requests: vec![],
            plan: vec![],
            orders: HashMap::new(),
            order_ids: vec![],
            by_client_id: HashMap::new(),
            charges: 0,
            next_id: 1000,
            price: 38,
            balance_sun: 100_000_000,
            status_sequence: vec![
                "Created".into(),
                "Pending".into(),
                "ResourcesDelegated".into(),
            ],
            leak_key: false,
            echo_key: false,
        }));
        let shared = state.clone();
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let state = shared.clone();
                thread::spawn(move || serve(stream, state));
            }
        });
        Fake { url, state }
    }

    pub fn plan(&self, steps: impl IntoIterator<Item = Step>) {
        self.state.lock().unwrap().plan.extend(steps);
    }

    pub fn set(&self, f: impl FnOnce(&mut State)) {
        f(&mut self.state.lock().unwrap());
    }

    pub fn charges(&self) -> usize {
        self.state.lock().unwrap().charges
    }

    pub fn seen(&self) -> Vec<Seen> {
        self.state.lock().unwrap().requests.clone()
    }

    pub fn posts(&self, suffix: &str) -> Vec<Seen> {
        self.seen()
            .into_iter()
            .filter(|r| r.method == "POST" && r.url.split('?').next().unwrap().ends_with(suffix))
            .collect()
    }

    pub fn status_gets(&self) -> Vec<Seen> {
        self.seen()
            .into_iter()
            .filter(|r| r.method == "GET" && r.url.contains("/energy/order/api/"))
            .collect()
    }

    pub fn builder(&self) -> TrengyBuilder {
        Trengy::builder()
            .api_key(TEST_KEY)
            .base_url(&self.url)
            .timeout(Duration::from_secs(2))
    }

    pub fn client(&self) -> Trengy {
        self.builder().build().unwrap()
    }

    pub fn client_with_logs(&self) -> (Trengy, Arc<Mutex<Vec<LogEvent>>>) {
        let logs = Arc::new(Mutex::new(Vec::new()));
        let sink = logs.clone();
        let client = self
            .builder()
            .log(move |e| sink.lock().unwrap().push(e.clone()))
            .build()
            .unwrap();
        (client, logs)
    }
}

pub fn order(cid: &str) -> CreateOrderRequest {
    CreateOrderRequest {
        receive_address: ADDRESS.into(),
        resource_value: 65000,
        client_order_id: cid.into(),
        expected_price: None,
    }
}

pub fn batch(cid: &str) -> CreateOrdersRequest {
    CreateOrdersRequest {
        client_order_id: cid.into(),
        items: vec![
            trengy::BatchItem::transfers(ADDRESS, 1),
            trengy::BatchItem::transfers(ADDRESS, 1),
        ],
        expected_price: None,
    }
}

fn api_order(o: &Order) -> Value {
    let status = o.sequence[o.polls.min(o.sequence.len() - 1)].clone();
    let delegation = if status == "ResourcesDelegated" {
        json!("d".repeat(64))
    } else {
        Value::Null
    };
    json!({
        "id": o.id, "clientOrderId": o.client_order_id, "status": status, "receiveAddress": o.receive_address,
        "resourceValue": o.resource_value, "rentDurationInHours": 1, "chargedInSun": o.charged_in_sun,
        "delegationHash": delegation, "created": "2026-12-23T10:00:00.000Z", "updated": "2026-12-23T10:00:05.000Z",
        "someFutureField": "ignored by clients",
    })
}

fn create_one(s: &mut State, address: &str, value: i64, client_order_id: Value) -> i64 {
    let charged = value * s.price;
    s.balance_sun -= charged;
    s.charges += 1;
    let id = s.next_id;
    s.next_id += 1;
    let sequence = s.status_sequence.clone();
    s.orders.insert(
        id,
        Order {
            id,
            client_order_id,
            receive_address: address.into(),
            resource_value: value,
            charged_in_sun: charged,
            polls: 0,
            sequence,
        },
    );
    s.order_ids.push(id);
    id
}

fn canonical(v: &Value) -> String {
    // serde_json maps are sorted by key.
    serde_json::to_string(v).unwrap()
}

type Routed = (u16, Body, Vec<(&'static str, Option<String>)>);

fn problem(status: u16, title: &str) -> Routed {
    (
        status,
        Body::Json(json!({"title": title, "status": status})),
        vec![("Content-Type", Some("application/problem+json".into()))],
    )
}

fn ok(body: Value) -> Routed {
    (200, Body::Json(body), vec![])
}

fn route(
    s: &mut State,
    method: &str,
    raw: &str,
    headers: &HashMap<String, String>,
    body: &str,
) -> Routed {
    let (path, query) = raw.split_once('?').unwrap_or((raw, ""));
    let path = path.strip_prefix("/api/v1").unwrap_or(path).to_string();
    let query: HashMap<&str, &str> = query.split('&').filter_map(|p| p.split_once('=')).collect();
    let hash_path = path
        .strip_prefix("/energy/order/")
        .filter(|rest| !rest.contains('/'));
    let open = path == "/energy/info" || (method == "GET" && hash_path.is_some());
    if !open && headers.get("x-api-key").map(String::as_str) != Some(TEST_KEY) {
        return problem(401, "Unauthorized");
    }
    let balance = s.balance_sun as f64 / 1e6;
    if method == "GET" && path == "/energy/info" {
        let mut info = json!({"isSystemActive": true, "maximumEnergyAvailable": 5000000, "energyUnitPriceInSun": s.price,
            "minEnergyOrderAmount": 32000, "depositAddress": ADDRESS, "serverTime": "2026-12-23T10:00:00.000Z",
            "brandNewField": {"nested": true}});
        if query.get("extended") == Some(&"1") {
            info["packages"] = json!([{"transfers": 1, "energy": 65526, "amountSun": "2490000", "amountTrx": "2.49"}]);
        }
        return ok(info);
    }
    if let (true, Some(id)) = (method == "GET", path.strip_prefix("/energy/order/api/")) {
        let Ok(id) = id.parse::<i64>() else {
            return problem(404, "Not Found");
        };
        let Some(o) = s.orders.get_mut(&id) else {
            return problem(404, "Not Found");
        };
        let answer = api_order(o);
        o.polls += 1;
        return ok(answer);
    }
    if let (true, Some(hash)) = (method == "GET", hash_path) {
        if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return (400, Body::Text("Invalid deposit hash".into()), vec![]);
        }
        return ok(
            json!({"depositHash": hash, "delegationHash": null, "refundHash": null, "status": "Pending",
            "created": "2026-12-23T10:00:00.000Z", "executed": "2026-12-23T10:00:00.000Z", "targetAddress": ADDRESS,
            "depositAmount": 2.49, "energyAmount": 65526}),
        );
    }
    let data: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    if method == "POST" && path == "/energy/order" {
        let cid = data["clientOrderId"].as_str().unwrap_or("").to_string();
        if let Some((ids, canon, _)) = s.by_client_id.get(&cid).cloned() {
            if canon != canonical(&data) {
                return (
                    409,
                    Body::Json(
                        json!({"code": "idempotency_conflict", "message": "The same clientOrderId with another body"}),
                    ),
                    vec![],
                );
            }
            let o = &s.orders[&ids[0]];
            return ok(
                json!({"id": o.id, "status": api_order(o)["status"], "chargedInSun": o.charged_in_sun, "priceInSun": s.price, "balance": balance}),
            );
        }
        if let Some(expected) = data.get("expectedPrice") {
            if expected.as_i64() != Some(s.price) {
                return (
                    409,
                    Body::Json(
                        json!({"code": "price_changed", "message": "The price changed", "energyUnitPriceInSun": s.price}),
                    ),
                    vec![],
                );
            }
        }
        let value = data["resourceValue"].as_i64().unwrap_or(0);
        if value * s.price > s.balance_sun {
            return (
                400,
                Body::Json(
                    json!({"code": "insufficient_balance", "message": "Insufficient balance"}),
                ),
                vec![],
            );
        }
        let id = create_one(
            s,
            data["receiveAddress"].as_str().unwrap(),
            value,
            data["clientOrderId"].clone(),
        );
        if !cid.is_empty() {
            s.by_client_id.insert(cid, (vec![id], canonical(&data), 0));
        }
        let o = &s.orders[&id];
        return ok(
            json!({"id": id, "status": "Created", "chargedInSun": o.charged_in_sun, "priceInSun": s.price, "balance": s.balance_sun as f64 / 1e6}),
        );
    }
    if method == "POST" && path == "/energy/orders" {
        let key = format!("batch:{}", data["clientOrderId"].as_str().unwrap_or(""));
        if let Some((ids, canon, charged)) = s.by_client_id.get(&key).cloned() {
            if canon != canonical(&data) {
                return (
                    409,
                    Body::Json(json!({"code": "idempotency_conflict", "message": "conflict"})),
                    vec![],
                );
            }
            let orders: Vec<Value> = ids.iter().map(|id| api_order(&s.orders[id])).collect();
            return ok(
                json!({"orders": orders, "chargedInSun": charged, "priceInSun": s.price, "balance": balance,
                "balanceSun": s.balance_sun.to_string(), "replayed": true}),
            );
        }
        let mut ids = vec![];
        for item in data["items"].as_array().unwrap() {
            let value = item["resourceValue"]
                .as_i64()
                .unwrap_or_else(|| item["transfers"].as_i64().unwrap() * 65526);
            ids.push(create_one(
                s,
                item["receiveAddress"].as_str().unwrap(),
                value,
                data["clientOrderId"].clone(),
            ));
        }
        let charged: i64 = ids.iter().map(|id| s.orders[id].charged_in_sun).sum();
        let orders: Vec<Value> = ids.iter().map(|id| api_order(&s.orders[id])).collect();
        s.by_client_id.insert(key, (ids, canonical(&data), charged));
        return ok(
            json!({"orders": orders, "chargedInSun": charged, "priceInSun": s.price, "balance": s.balance_sun as f64 / 1e6,
            "balanceSun": s.balance_sun.to_string(), "replayed": false}),
        );
    }
    if method == "POST" && path == "/energy/quote" {
        let mut items = vec![];
        let mut total = 0;
        for item in data["items"].as_array().unwrap() {
            let value = item["resourceValue"]
                .as_i64()
                .unwrap_or_else(|| item["transfers"].as_i64().unwrap() * 65526);
            total += value * s.price;
            items.push(json!({"receiveAddress": item["receiveAddress"], "resourceValue": value, "transfers": item.get("transfers"), "chargedInSun": value * s.price}));
        }
        return ok(json!({"items": items, "chargedInSun": total, "priceInSun": s.price}));
    }
    if method == "GET" && path == "/energy/orders" {
        let page: usize = query.get("page").and_then(|v| v.parse().ok()).unwrap_or(1);
        let limit: usize = query
            .get("limit")
            .and_then(|v| v.parse().ok())
            .unwrap_or(50);
        let all: Vec<Value> = s
            .order_ids
            .iter()
            .rev()
            .map(|id| api_order(&s.orders[id]))
            .collect();
        let from = ((page - 1) * limit).min(all.len());
        let to = (page * limit).min(all.len());
        return ok(
            json!({"orders": all[from..to], "page": page, "limit": limit, "hasMore": all.len() > page * limit}),
        );
    }
    let recharge =
        json!({"address": ADDRESS, "ready": true, "nextChangeAllowedAt": "9999-12-31T23:59:59Z"});
    match (method, path.as_str()) {
        ("GET", "/account/info") => ok(
            json!({"balance": balance, "energyUnitPriceInSun": s.price, "rechargeAddress": recharge}),
        ),
        ("GET", "/account/balance") => ok(json!({"balance": balance})),
        ("GET", "/account/recharge-address") => ok(recharge),
        _ => problem(404, "Not Found"),
    }
}

fn serve(stream: TcpStream, state: Arc<Mutex<State>>) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut line = String::new();
    if reader.read_line(&mut line).is_err() {
        return;
    }
    let mut parts = line.split_whitespace();
    let (Some(method), Some(url)) = (parts.next(), parts.next()) else {
        return;
    };
    let (method, url) = (method.to_string(), url.to_string());
    let mut headers = HashMap::new();
    loop {
        let mut h = String::new();
        if reader.read_line(&mut h).is_err() || h.is_empty() {
            return;
        }
        let h = h.trim_end();
        if h.is_empty() {
            break;
        }
        if let Some((name, value)) = h.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
        }
    }
    let length: usize = headers
        .get("content-length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let mut raw = vec![0; length];
    if reader.read_exact(&mut raw).is_err() {
        return;
    }
    let body = String::from_utf8_lossy(&raw).into_owned();
    let mut stream = stream;

    let mut s = state.lock().unwrap();
    s.requests.push(Seen {
        method: method.clone(),
        url: url.clone(),
        headers: headers.clone(),
        body: body.clone(),
        at: Instant::now(),
    });
    let path = url
        .split('?')
        .next()
        .unwrap()
        .strip_prefix("/api/v1")
        .unwrap_or("")
        .to_string();
    let position = s.plan.iter().position(|p| {
        p.method == method
            && (p.path == path
                || p.path
                    .strip_suffix('*')
                    .is_some_and(|prefix| path.starts_with(prefix)))
    });
    let plan = position.map(|i| s.plan.remove(i));
    if plan.as_ref().is_some_and(|p| p.drop) {
        return;
    }
    let (status, mut payload, mut extra) = match &plan {
        Some(p) if p.status != 0 => (
            p.status,
            p.body.clone().unwrap_or(Body::Text(String::new())),
            p.headers.clone(),
        ),
        _ => {
            let (status, payload, mut extra) = route(&mut s, &method, &url, &headers, &body);
            if let Some(p) = &plan {
                extra.extend(p.headers.clone());
            }
            (status, payload, extra)
        }
    };
    if let Some(p) = plan.as_ref().filter(|p| p.drop_after_accept) {
        let delay = p.delay;
        drop(s);
        thread::sleep(delay);
        return;
    }
    let key = headers.get("x-api-key").cloned().unwrap_or_default();
    if let Body::Json(Value::Object(object)) = &payload {
        if status >= 400 && (s.leak_key || s.echo_key) {
            let mut copy: Map<String, Value> = object.clone();
            copy.insert("message".into(), json!(format!("bad key {key}")));
            if s.echo_key {
                copy.insert("code".into(), json!(format!("code-{key}")));
                copy.insert("requestId".into(), json!(format!("body-{key}")));
                copy.insert("field".into(), json!([key]));
                let unset = extra
                    .iter()
                    .any(|(n, v)| *n == "X-Request-Id" && v.is_none());
                if !unset {
                    extra.retain(|(n, _)| *n != "X-Request-Id");
                    extra.push(("X-Request-Id", Some(format!("hdr-{key}"))));
                }
            }
            payload = Body::Json(Value::Object(copy));
        }
    }
    let number = s.requests.len();
    drop(s);
    if let Some(p) = &plan {
        thread::sleep(p.delay);
    }
    let (out, mut content_type) = match payload {
        Body::Json(v) => (
            serde_json::to_vec(&v).unwrap(),
            "application/json".to_string(),
        ),
        Body::Text(t) => (t.into_bytes(), "text/plain".to_string()),
    };
    let mut request_id = Some(format!("req-{number}"));
    let mut rest = vec![];
    for (name, value) in extra {
        match name {
            "Content-Type" => {
                if let Some(v) = value {
                    content_type = v
                }
            }
            "X-Request-Id" => request_id = value,
            _ => {
                if let Some(v) = value {
                    rest.push((name, v))
                }
            }
        }
    }
    let mut head = format!("HTTP/1.1 {status} Status\r\nContent-Type: {content_type}\r\n");
    if let Some(id) = request_id {
        head.push_str(&format!("X-Request-Id: {id}\r\n"));
    }
    for (name, value) in rest {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str(&format!(
        "Content-Length: {}\r\nConnection: close\r\n\r\n",
        out.len()
    ));
    if stream.write_all(head.as_bytes()).is_err() {
        return;
    }
    let half = out.len() / 2;
    match &plan {
        Some(p) if p.partial_body => {
            let _ = stream.write_all(&out[..half]);
            let _ = stream.flush();
            thread::sleep(Duration::from_millis(20));
        }
        Some(p) if !p.slow_body.is_zero() => {
            let _ = stream.write_all(&out[..half]);
            let _ = stream.flush();
            thread::sleep(p.slow_body);
            let _ = stream.write_all(&out[half..]);
        }
        _ => {
            let _ = stream.write_all(&out);
        }
    }
    let _ = stream.flush();
    let _ = stream.shutdown(std::net::Shutdown::Both);
}
