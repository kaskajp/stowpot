# Stowpot Rust SDK

After the crates.io release, add the async client to your project:

```sh
cargo add stowpot-client
```

```rust
use stowpot_client::{Client, ItemList};

let cms = Client::new(&base_url, &token)?;
let page = cms.list_items(&ItemList {
    q: Some("garage".to_owned()),
    limit: Some(20),
    ..ItemList::default()
}).await?;
```

Use a scoped token and a Tokio runtime. Pass the returned `next_cursor` to continue a list. Stowpot API failures use `Error::Api` with `status`, `code`, and `field`. For a checkout preview, use Cargo's `path` dependency. The client accepts HTTPS and HTTP on loopback and blocks redirects.
