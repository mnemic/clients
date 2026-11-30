# A page that migrates

```rust title="src/main.rs"
use std::env;

use mnemic::Connection;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let shop = Connection::connect(&env::var("MNEMIC_URL")?).await?;
    shop.execute("BEGIN MIGRATION 1").await?;
    println!("began");
    shop.close().await?;
    Ok(())
}
```

It prints:

```text
began
```
