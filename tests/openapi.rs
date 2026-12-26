//! Checks that methods, fields, statuses, error codes and the refusal table of this library match openapi.json.
//! Uses the copy in tests/fixtures. The live spec is checked by the other SDKs (`TRENGY_LIVE_SPEC=1`).

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{json, Value};

fn spec() -> Value {
    serde_json::from_str(&std::fs::read_to_string("tests/fixtures/openapi.json").unwrap()).unwrap()
}

fn words(text: &str) -> Vec<String> {
    text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .filter(|w| !w.is_empty())
        .map(str::to_string)
        .collect()
}

/// `"GET", "/path"` and `"GET", &format!("/path...` pairs of the client source.
fn used_operations() -> BTreeSet<String> {
    let source = std::fs::read_to_string("src/client.rs").unwrap();
    let mut used = BTreeSet::new();
    for method in ["GET", "POST"] {
        let needle = format!("\"{method}\",");
        let mut rest = source.as_str();
        while let Some(at) = rest.find(&needle) {
            rest = &rest[at + needle.len()..];
            let tail = rest
                .trim_start()
                .trim_start_matches('&')
                .trim_start_matches("format!(");
            if let Some(path) = tail.strip_prefix('"').and_then(|t| t.split('"').next()) {
                if path.starts_with('/') {
                    let path = match path {
                        "/energy/order/{}" => "/energy/order/{depositHash}".to_string(),
                        p => p.replace("{order_id}", "{id}"),
                    };
                    used.insert(format!("{method} {path}"));
                }
            }
        }
    }
    used
}

#[test]
fn methods_match_the_spec() {
    let spec = spec();
    let mut current = BTreeSet::new();
    for (path, operations) in spec["paths"].as_object().unwrap() {
        for (method, op) in operations.as_object().unwrap() {
            if op.get("deprecated") != Some(&json!(true)) {
                current.insert(format!("{} {}", method.to_uppercase(), path));
            }
        }
    }
    current.remove("POST /account/recharge-address/regenerate");
    let used = used_operations();
    assert_eq!(used, current);
    for op in [
        "POST /energy/order/{depositHash}/claim",
        "GET /prices",
        "POST /account/recharge-address/regenerate",
    ] {
        assert!(!used.contains(op));
    }
}

#[test]
fn response_types_match_the_spec() {
    let spec = spec();
    let schemas = &spec["components"]["schemas"];
    let fields = |value: Value| -> BTreeSet<String> {
        value
            .as_object()
            .unwrap()
            .keys()
            .filter(|k| k.as_str() != "extra")
            .cloned()
            .collect()
    };
    let sample = |name: &str| -> Value {
        // A value of every listed field, so serde writes them all back.
        let mut object = serde_json::Map::new();
        for (field, schema) in schemas[name]["properties"].as_object().unwrap() {
            let kind = match &schema["type"] {
                Value::Array(types) => types[0].clone(),
                other => other.clone(),
            };
            let value = match kind.as_str().unwrap_or("") {
                "boolean" => json!(true),
                "integer" => json!(1),
                "number" => json!(1.5),
                "array" => json!([]),
                "object" => json!({"address": null, "ready": true, "nextChangeAllowedAt": "x"}),
                "null" => Value::Null,
                _ => json!("x"),
            };
            object.insert(field.clone(), value);
        }
        Value::Object(object)
    };
    macro_rules! check {
        ($name:literal, $type:ty) => {
            let value: $type = serde_json::from_value(sample($name)).expect($name);
            let names = fields(serde_json::to_value(&value).unwrap());
            let want: BTreeSet<String> = schemas[$name]["properties"]
                .as_object()
                .unwrap()
                .keys()
                .cloned()
                .collect();
            assert_eq!(names, want, $name);
        };
    }
    check!("EnergyInfo", trengy::EnergyInfo);
    check!("DepositOrder", trengy::DepositOrder);
    check!("CreateOrderResponse", trengy::CreateOrderResponse);
    check!("ApiOrder", trengy::ApiOrder);
    check!("RechargeAddress", trengy::RechargeAddress);
    check!("AccountInfo", trengy::AccountInfo);
    check!("AccountBalance", trengy::AccountBalance);
    check!("OrdersResponse", trengy::OrdersResponse);
    check!("OrdersPage", trengy::OrdersPage);
    check!("QuoteResponse", trengy::QuoteResponse);
    check!("BusinessError", trengy::BusinessError);
    let item = &schemas["BatchRequest"]["properties"]["items"]["items"]["properties"];
    let mine = serde_json::to_value(trengy::BatchItem {
        receive_address: "x".into(),
        resource_value: Some(1),
        transfers: Some(1),
    })
    .unwrap();
    assert_eq!(
        fields(mine),
        item.as_object().unwrap().keys().cloned().collect()
    );
    assert_eq!(
        schemas["CreateOrderRequest"]["properties"]["clientOrderId"]["maxLength"],
        64
    );
    assert_eq!(
        schemas["BatchRequest"]["properties"]["items"]["maxItems"],
        20
    );
}

#[test]
fn error_codes_statuses_and_key() {
    let spec = spec();
    let schemas = &spec["components"]["schemas"];
    let description = schemas["BusinessError"]["properties"]["code"]["description"]
        .as_str()
        .unwrap();
    let documented: BTreeSet<String> = words(description)
        .into_iter()
        .filter(|w| {
            (w.contains('_') && w.chars().all(|c| c.is_ascii_lowercase() || c == '_'))
                || w == "forbidden"
        })
        .collect();
    let mine: BTreeSet<String> = trengy::ERROR_CODES.iter().map(|c| c.to_string()).collect();
    assert_eq!(mine, documented);
    let statuses = schemas["ApiOrder"]["properties"]["status"]["description"]
        .as_str()
        .unwrap();
    for status in ["Created", "Pending"]
        .iter()
        .chain(trengy::DEPOSIT_ORDER_FINAL_STATUSES)
    {
        assert!(statuses.contains(status), "{status}");
    }
    assert!(statuses.contains("Treat any other value as not final"));
    assert_eq!(
        spec["components"]["securitySchemes"]["ApiKey"]["in"],
        "header"
    );
    assert_eq!(
        spec["components"]["securitySchemes"]["ApiKey"]["name"],
        "X-Api-Key"
    );
    assert_eq!(spec["servers"][0]["url"], trengy::DEFAULT_BASE_URL);
}

/// The refusal table openapi.json describes for one purchase method: None - by status.
fn contract_table(spec: &Value, operation_id: &str) -> BTreeMap<u16, Option<Vec<String>>> {
    let description = spec["components"]["schemas"]["BusinessError"]["properties"]["code"]
        ["description"]
        .as_str()
        .unwrap();
    let first = description.split(". ").next().unwrap();
    let codes: Vec<String> = words(first)
        .into_iter()
        .filter(|w| {
            w.chars().next().is_some_and(|c| c.is_ascii_lowercase())
                && w.chars().all(|c| c.is_ascii_lowercase() || c == '_')
        })
        .collect();
    let named = |text: &str| -> Vec<String> {
        let present: BTreeSet<String> = words(text).into_iter().collect();
        let mut out: Vec<String> = codes
            .iter()
            .filter(|c| present.contains(*c))
            .cloned()
            .collect();
        out.sort();
        out
    };
    let mut elsewhere = BTreeSet::new();
    let mut operation = None;
    for operations in spec["paths"].as_object().unwrap().values() {
        for candidate in operations.as_object().unwrap().values() {
            let Some(responses) = candidate.get("responses").and_then(Value::as_object) else {
                continue;
            };
            if candidate["operationId"] == operation_id {
                operation = Some(candidate);
            }
            for (status, response) in responses {
                if status != "400" {
                    elsewhere.extend(named(response["description"].as_str().unwrap_or("")));
                }
            }
        }
    }
    let mut table = BTreeMap::new();
    for (status, response) in operation.expect(operation_id)["responses"]
        .as_object()
        .unwrap()
    {
        if status == "200" {
            continue;
        }
        let types: Vec<String> = response["content"]
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        let number: u16 = status.parse().unwrap();
        match status.as_str() {
            "401" => {
                table.insert(401, None);
            }
            "400" => {
                assert_eq!(types, vec!["application/json", "application/problem+json"]);
                let mut list: Vec<String> = codes
                    .iter()
                    .filter(|c| !elsewhere.contains(*c))
                    .cloned()
                    .collect();
                list.sort();
                table.insert(400, Some(list));
            }
            _ => {
                assert_eq!(types, vec!["application/json"]);
                table.insert(
                    number,
                    Some(named(response["description"].as_str().unwrap_or(""))),
                );
            }
        }
    }
    table
}

#[test]
fn refusal_table_matches_openapi() {
    let spec = spec();
    let mine: BTreeMap<u16, Option<Vec<String>>> = trengy::PURCHASE_REFUSALS
        .iter()
        .map(|(status, codes)| {
            (
                *status,
                codes.map(|c| {
                    let mut list: Vec<String> = c.iter().map(|s| s.to_string()).collect();
                    list.sort();
                    list
                }),
            )
        })
        .collect();
    assert_eq!(contract_table(&spec, "createOrder"), mine);
    assert_eq!(contract_table(&spec, "createOrders"), mine);
    assert_eq!(
        spec["components"]["schemas"]["ValidationProblem"]["properties"]["errors"]
            ["additionalProperties"],
        json!({"type": "array", "items": {"type": "string"}})
    );
}
