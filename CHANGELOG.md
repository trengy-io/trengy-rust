# Changelog

## 0.1.0 - 2026-12-26

- First release: every current method of Trengy API v1 (energy info, order by TRX transfer hash,
  purchase, batch purchase, quote, order status, order list, account info, balance, top-up address).
  The same methods and rules as the Python, JavaScript and PHP clients.
- `buy_and_wait` / `wait_for_order`: poll until `ResourcesDelegated` or `Refunded`; one time limit for all
  status requests and pauses, counted from acceptance. `Error::OrderCheckFailed` when the status check of an
  accepted order fails.
- Safe automatic repeats of purchases (same body, same `client_order_id`) after a connection failure, 429 and 503.
- `Error::PurchaseOutcomeUnknown` (with `client_order_id`, `status`, `code`, `request_id`) whenever a purchase
  may have reached the API and no answer proved the outcome; a 200 without a readable confirmation counts.
- Typed errors with HTTP status, `code` and `X-Request-Id`; the key is removed from every string value of errors
  and log events (names of fields are kept).
- `TRENGY_API_KEY` is used only with `https://trengy.io`; documented argument bounds are checked before sending.
- Blocking client on `ureq` 3 with rustls; `serde` types that keep unknown fields in `extra`.
