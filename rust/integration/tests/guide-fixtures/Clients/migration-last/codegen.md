# Code generation

## After a migration

```rust title="src/main.rs"
use std::env;

use mnemic::Connection;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let shop = Connection::connect(&env::var("MNEMIC_URL")?).await?;
    for statement in [
        "BEGIN MIGRATION 1",
        "ALTER COLLECTION [Fixture].[Things] ADD FIELD [Size] INT32 DEFAULT 0",
        "COMMIT MIGRATION",
    ] {
        shop.execute(statement).await?;
    }
    println!("schema level {}", shop.reset().await?);
    shop.close().await?;
    Ok(())
}
```

It prints:

```text
schema level 2
```
