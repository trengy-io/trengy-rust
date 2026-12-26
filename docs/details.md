# Trengy for Rust: details

Fine points that the [README](https://github.com/trengy-io/trengy-rust/blob/main/README.md) leaves out.

## `client_order_id`

- Required for `create_order`, `create_orders` and `buy_and_wait`.
- Up to 64 characters, counted in UTF-16 code units, as the API counts them.
- Unique in your account.
- A `client_order_id` that contains the API key is refused before sending, also by `wait_for_order`.

## Automatic repeats

- The library repeats a purchase by itself only after a connection failure, 429 (it waits for `Retry-After`) and 503.
- Every repeat has the same body and the same `client_order_id`, so the API returns the same order instead of charging again.
- `max_retries` (0 to 10, default 2) and `max_retry_delay` (default 60 s) limit the repeats.
- Reads are also repeated after 502 and 504.

## When "nothing was charged" is proven

The outcome of a purchase is known only when the API confirmed the order, or when every attempt got a
refusal that the API contract describes for its status, in its documented form (`trengy::PURCHASE_REFUSALS`):

| Status | Counts as a refusal when |
|---|---|
| 401 | always, by the status alone, even when the body is cut |
| 400 | `application/json` with code `insufficient_balance`, `invalid_address`, `receiver_not_activated`, `invalid_resource_value`, `invalid_rent_duration`, `invalid_client_order_id`, `key_daily_limit` or `invalid_request` |
| 400 | `application/problem+json` (a validation problem) whose `errors` is a non-empty object of string arrays |
| 403 | `application/json` with code `forbidden` or `recipient_not_allowed` |
| 409 | `application/json` with code `idempotency_conflict` or `price_changed` |
| 429 | `application/json` with code `rate_limited` |
| 503 | `application/json` with code `system_inactive` or `check_unavailable` |

If any attempt may have reached the API, the call returns `Error::PurchaseOutcomeUnknown`, even when a later
attempt was refused. Such attempts are:

- no answer, or a cut answer (other than 401);
- 500, 502, 504;
- an HTML page;
- a code of another status, such as 409 `rate_limited`;
- a 200 without a readable confirmation.

A refusal speaks only about that call. If an earlier call with the same `client_order_id` had an unknown
outcome, that outcome stays unknown. Repeat the purchase with the same `client_order_id` and the same
parameters, or find it with `list_orders`. A new `client_order_id` would be a second purchase.

The "no" rows of the README error table follow the same rule.

## `buy_and_wait` and `wait_for_order`

- They ask for the status every `poll_interval` (default 3 s) until `ResourcesDelegated` (delivered)
  or `Refunded` (not delivered, the money is back on the balance). `Refunded` is a normal result, not an error.
- `timeout` (default 300 s) is one limit for all status requests and pauses, counted from the moment the order
  was accepted.
- Sending the purchase is not part of `timeout`. It is bounded by the client timeout and `max_retries`.
- An answer that comes after the limit is not used.
- When the time runs out, `Error::WaitTimeout` is returned with `order_id`. It does not mean "not bought".
- A status answer that names another order is not taken: it returns `Error::OrderCheckFailed`.
- When the purchase answer already has a final status (a repeat of a finished order), `buy_and_wait`
  returns `BuyAndWaitResult::Accepted` at once, without a delegation hash. `get_order(id)` has it.

## Answers and units

- Answers are structs with the documented fields. Fields that are not listed are kept in `extra`.
- Whole numbers written as `17.0` are read as `17`.
- 1 TRX = 1 000 000 SUN. Prices are in SUN per unit of Energy, balances in TRX.
- An unknown status is not final. `is_final_status(status, OrderKind::Api)` follows that rule.
- Of the optional query parameters, only `extended` of `GET /energy/info` is offered. Other API options,
  such as the server-side `wait=1`, are not: `wait_for_order` polls instead.

## Batch and quote items

Items of `create_orders` and `quote` are `BatchItem` values:

- `BatchItem::energy("<address>", 65000)`, or
- `BatchItem::transfers("<address>", 1)`.

Use `transfers` (1 to 30) for every item, or `resource_value` (at least 32000) for every item.
`create_orders` takes up to 20 items. A `None` field is not sent.

## Methods and API paths

| Method | API |
|---|---|
| `get_energy_info` | `GET /energy/info` |
| `get_deposit_order` | `GET /energy/order/{depositHash}` |
| `create_order` | `POST /energy/order` |
| `create_orders` | `POST /energy/orders` |
| `quote` | `POST /energy/quote` |
| `get_order` | `GET /energy/order/api/{id}` |
| `list_orders` | `GET /energy/orders` |
| `get_account_info` | `GET /account/info` |
| `get_balance` | `GET /account/balance` |
| `get_recharge_address` | `GET /account/recharge-address` |
| `wait_for_order` | polls `GET /energy/order/api/{id}` |
| `buy_and_wait` | `create_order` + `wait_for_order` |

## Errors

- Wrong arguments or options (an empty `client_order_id`, a bad address, an amount out of range) return
  `Error::InvalidArgument` before anything is sent. `Error::is_trengy_error()` is false for it.
- A keyed method without a key returns `Error::NoApiKey`, and nothing is sent.
- `ApiError` has `status`, `kind()`, `code` (`None` when the body has none), `request_id` (the `X-Request-Id`
  header), `retry_after` (seconds) and `details` (the parsed body).
- `PurchaseOutcomeUnknownError` has `client_order_id`, `status` (`None` when there was no answer), `code` and `request_id`.
- `OrderCheckFailedError` has `order_id`, `client_order_id`, `last_status` and `cause`, the error of the check.
- `WaitTimeoutError` has `order_id` and `last_status`.
- `ServiceUnavailable` covers `system_inactive`, `check_unavailable` and server failures of a read.
- `PermissionDenied` covers `forbidden` (a read-only key) and `recipient_not_allowed`.
- `NotFound` means no such order, or a TRX transfer that the API has not seen yet.
- `RateLimit` has the pause the API asks for in `retry_after`.
- Branch on the variant, `kind()`, `status` and `code`, never on the message text. New codes may appear.

## Key handling

- Without `api_key`, the client takes the `TRENGY_API_KEY` environment variable, but only with the default
  address `https://trengy.io`. With another `base_url`, pass the key yourself.
- Only `https` base URLs are accepted (plain `http` only for `localhost`).
- The key is sent only in the `X-Api-Key` header, never in a URL. Redirects are not followed, so the key
  never goes to another address. Each request opens its own connection.
- The key is removed from every string value of error messages, error fields and log events, even when an answer
  repeats it. Names of fields and numbers are kept as they are.
- `Debug` of the client and of its builder does not show the key.
- A key must be printable ASCII, at least 16 characters.

## Logging

- `log` gets a `LogEvent` for each answer, repeat and connection failure. A panic in it is ignored.
- The client `timeout` covers one request, including reading the whole answer.

## Support

https://t.me/trengy_support_bot
