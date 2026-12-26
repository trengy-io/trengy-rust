//! Keeps the request and the order state in a file (use your database in production).
//! Run it again after any crash: it never buys twice.
//!
//! TRENGY_API_KEY=... cargo run --example safe_purchase

use std::fs;

use serde_json::json;
use trengy::{CreateOrderRequest, Error, Trengy};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let trengy = Trengy::builder()
        .api_key(std::env::var("TRENGY_API_KEY")?)
        .build()?;

    // Keep the order outside the process (a file here, your database in production).
    let file = "order-2026-001.json";
    let saved: serde_json::Value = fs::read_to_string(file)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or(json!({}));
    let request: CreateOrderRequest = match saved.get("request") {
        Some(request) => serde_json::from_value(request.clone())?,
        None => CreateOrderRequest {
            receive_address: "<recipient address>".into(), // TRON address that gets the Energy
            resource_value: 65000,                         // Energy units
            client_order_id: "order-2026-001".into(),      // your own unique order number: required
            expected_price: Some(trengy.get_account_info()?.energy_unit_price_in_sun), // refuse if the price changed
        },
    };
    let save = |state: &str, order_id: Option<i64>| -> std::io::Result<()> {
        fs::write(
            file,
            json!({"request": request, "state": state, "order_id": order_id}).to_string(),
        )
    };

    let mut order_id = if saved["state"] == "accepted" {
        saved["order_id"].as_i64()
    } else {
        None
    };
    if order_id.is_none() {
        // Before every send: from here on it may be charged. Any error but Error::Api leaves "unknown":
        // run again later, the same request never charges twice.
        save("unknown", None)?;
        match trengy.create_order(&request) {
            Ok(accepted) => {
                save("accepted", Some(accepted.id))?;
                order_id = Some(accepted.id);
            }
            Err(error @ Error::Api(_)) => {
                // A proven refusal of this call. After an earlier unknown outcome it proves nothing.
                if saved["state"] != "unknown" {
                    save("refused", None)?;
                }
                return Err(error.into());
            }
            Err(error) => return Err(error.into()),
        }
    }

    // Accepted: never buy again, check the order by its number (wait_for_order waits for the final status).
    let order_id = order_id.expect("accepted");
    let order = trengy.get_order(order_id)?;
    if order.id != order_id {
        return Err(format!("Asked for order {order_id}, the answer is for {}", order.id).into());
    }
    println!("Order {} {}", order.id, order.status);
    Ok(())
}
