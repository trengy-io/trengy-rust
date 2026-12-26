//! TRENGY_API_KEY is used only with https://trengy.io. One test in its own binary: it changes the environment.

mod common;

use common::*;
use trengy::{Error, Trengy};

#[test]
fn environment_key_only_with_trengy_io() {
    let fake = Fake::start();
    std::env::set_var("TRENGY_API_KEY", TEST_KEY);
    let other = Trengy::builder().base_url(&fake.url).build().unwrap();
    assert!(!other.has_api_key());
    match other.get_balance().unwrap_err() {
        Error::NoApiKey(message) => assert!(message.contains("only with https://trengy.io")),
        e => panic!("{e:?}"),
    }
    assert!(fake.seen().is_empty());
    assert!(!Trengy::builder()
        .base_url("https://example.com/api/v1")
        .build()
        .unwrap()
        .has_api_key());
    for base in [
        "https://trengy.io/api/v1",
        "https://trengy.io/api/v1/",
        "https://trengy.io:443/api/v1",
    ] {
        assert!(
            Trengy::builder()
                .base_url(base)
                .build()
                .unwrap()
                .has_api_key(),
            "{base}"
        );
    }
    assert!(Trengy::new().unwrap().has_api_key());
    assert!(Trengy::builder()
        .api_key(TEST_KEY)
        .base_url(&fake.url)
        .build()
        .unwrap()
        .has_api_key());
    std::env::remove_var("TRENGY_API_KEY");
}
