# A page listed after the one that migrates

```rust title="src/main.rs"
use std::env;

use mnemic::Connection;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let shop = Connection::connect(&env::var("MNEMIC_URL")?).await?;
    let things = shop
        .execute("FROM [Fixture].[Things] WHERE [Id] = 1")
        .await?;
    println!("{}", things.rows()[0].names().join(", "));
    shop.close().await?;
    Ok(())
}
```

It prints:

```text
Id, Name, Meta
```
