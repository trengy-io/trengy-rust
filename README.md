# Trengy for Rust

Rust client for [Trengy](https://trengy.io): rent TRON Energy for your USDT TRC-20 transfers.
API guide: https://trengy.io/developers

- Every method of API v1, with typed answers.
- Buy Energy and wait for delivery in one call: `buy_and_wait`.
- Safe repeats: the same order is never charged twice.
- Blocking client on [ureq](https://crates.io/crates/ureq) with rustls. Rust 1.85 or newer.

## Install

```bash
cargo add trengy
```

The client is blocking. In async code, call it from `spawn_blocking`.

## Quick start

Get the current price. No key is needed:

```rust
let trengy = trengy::Trengy::new()?;
let info = trengy.get_energy_info(false)?;
println!("{} {} {}", info.is_system_active, info.energy_unit_price_in_sun, info.min_energy_order_amount);
```

Example output. The price is in SUN per unit of Energy (1 TRX = 1 000 000 SUN):

```text
true 38 32000
```

## Buy Energy

1. Create an API key at https://trengy.io/account/api-keys.
2. Top up your balance: `get_recharge_address()` gives the address, `get_balance()` shows the balance.
3. Buy with `buy_and_wait`. It sends the order and waits until the Energy is delivered.

```rust
use trengy::{CreateOrderRequest, Error, Trengy, WaitOptions};

let trengy = Trengy::builder().api_key(std::env::var("TRENGY_API_KEY")?).build()?;
let request = CreateOrderRequest {
    receive_address: "<recipient address>".into(), // TRON address that gets the Energy
    resource_value: 65000,                          // Energy units
    client_order_id: "order-2026-001".into(),       // your own unique order number
    expected_price: Some(trengy.get_account_info()?.energy_unit_price_in_sun), // refuse if the price changed
};
// Save the request now, before it is sent.

match trengy.buy_and_wait(&request, &WaitOptions::default()) {
    // ResourcesDelegated: delivered. Refunded: not delivered, the money is back on the balance.
    Ok(result) => println!("Final status: {}", result.status()),
    // Accepted and paid. Do not buy again: check it later with get_order(e.order_id).
    Err(Error::WaitTimeout(e)) => println!("Accepted, check later: {}", e.order_id),
    Err(Error::OrderCheckFailed(e)) => println!("Accepted, check later: {}", e.order_id),
    // Maybe paid. Send the same request again, with the same client_order_id.
    Err(Error::PurchaseOutcomeUnknown(e)) => println!("Outcome unknown, repeat the same request: {}", e.client_order_id),
    // A refusal or a wrong argument: this call charged nothing.
    Err(e) => return Err(e.into()),
}
```

> **Rule:** save the request before you send it. If the outcome is unknown, send the **same request
> with the same `client_order_id`** again: you get the same order, never a second charge.
> A new `client_order_id` is a new purchase.

## Safe purchases in production

[`examples/safe_purchase.rs`](https://github.com/trengy-io/trengy-rust/blob/main/examples/safe_purchase.rs)
keeps the request and the order state in a file (use your database in production). Run it again after any
crash: it never buys twice. The core of it:

```rust
let mut order_id = if saved["state"] == "accepted" { saved["order_id"].as_i64() } else { None };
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
```

- Write the state `unknown` before every send. Write `accepted` and the order number after it.
- `accepted`: never buy again. Check the order by its number with `get_order` or `wait_for_order`.
- `unknown`: repeat the same saved request, or find the order with `list_orders`.
- `Error::Api` is a proven refusal of this call only. An earlier unknown outcome stays unknown.

## Methods

| Method | What it does | Key |
|---|---|---|
| `get_energy_info(extended)` | Price and limits | no |
| `get_deposit_order(deposit_hash)` | Order paid by a TRX transfer | no |
| `create_order(&CreateOrderRequest)` | Buy Energy for one address | can buy |
| `create_orders(&CreateOrdersRequest)` | Buy for up to 20 addresses | can buy |
| `buy_and_wait(&CreateOrderRequest, &WaitOptions)` | `create_order`, then wait for the final status | can buy |
| `quote(&[BatchItem])` | Price of a purchase | yes |
| `get_order(order_id)` | Order status | yes |
| `wait_for_order(order_id, &WaitOptions)` | Wait for the final status | yes |
| `list_orders(page, limit)` | Order history (`limit` up to 100) | yes |
| `get_account_info()` | Balance, price, top-up address | yes |
| `get_balance()` | Balance in TRX | yes |
| `get_recharge_address()` | Your top-up address | yes |

Answers are structs with the documented fields; fields that are not listed are kept in `extra`.
`WaitOptions::default()` waits up to 300 s and asks every 3 s.

## Client options

`Trengy::builder()...build()`:

| Option | Default | Meaning |
|---|---|---|
| `api_key` | `TRENGY_API_KEY` | Your key. The variable is read only with the default `base_url`. |
| `base_url` | `https://trengy.io/api/v1` | API address. `https` only (plain `http` only for `localhost`). |
| `timeout` | 20 s | Time for one request, including reading the answer. |
| `max_retries` | `2` | Automatic repeats (0 to 10). |
| `max_retry_delay` | 60 s | Longest pause between repeats. |
| `log` | none | A function that gets an event for each answer, repeat and connection failure. |

## Errors

Every method returns `Result<_, trengy::Error>`:

| Variant | When | Charged? |
|---|---|---|
| `Error::Api`, `kind()` `BadRequest` (400) | `insufficient_balance`, `invalid_address`, ... | no |
| `Error::Api`, `Authentication` (401) | no key, a wrong or revoked key | no |
| `Error::Api`, `PermissionDenied` (403) | read-only key, recipient not allowed | no |
| `Error::Api`, `NotFound` (404) | no such order | no |
| `Error::Api`, `Conflict` (409) | `price_changed`, `idempotency_conflict` | no |
| `Error::Api`, `RateLimit` (429) | too many requests | no |
| `Error::Api`, `ServiceUnavailable` (5xx) | sales are off, or a server failure | no |
| `Error::Connection` | a read got no answer | no |
| `Error::PurchaseOutcomeUnknown` | a purchase may have reached the API | maybe |
| `Error::WaitTimeout` | accepted, no final status in time | yes |
| `Error::OrderCheckFailed` | accepted, the status check failed | yes |

- "No" holds only for a documented refusal, and only for this call. Otherwise you get `Error::PurchaseOutcomeUnknown`.
- `ApiError` has `status`, `code`, `request_id` (for support), `retry_after` and `details`.
- Wrong arguments return `Error::InvalidArgument` before anything is sent.

## Key safety

- Keep the key on your server only.
- The key goes only in the `X-Api-Key` header. Redirects are not followed.
- The key is removed from error messages and logs.
- One key per program: "read only" where it does not buy, a 24-hour limit, allowed recipients.
- Revoke a leaked key at https://trengy.io/account/api-keys.

## Details

Exact refusal rules, time limits, key cleaning and other fine points:
https://github.com/trengy-io/trengy-rust/blob/main/docs/details.md

## Support

Questions and help: https://t.me/trengy_support_bot

## Links

- Trengy: https://trengy.io
- API guide: https://trengy.io/developers
- Source and issues: https://github.com/trengy-io/trengy-rust
- OpenAPI: https://trengy.io/api/v1/openapi.json

## License

MIT
