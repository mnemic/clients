# A page that cuts a rate's validity

```rust title="src/main.rs"
use std::env;

use mnemic::Connection;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let shop = Connection::connect(&env::var("MNEMIC_URL")?).await?;
    shop.execute(
        "UPDATE [Fixture].[Rates]
         SET ([Rate]: 6)
         WHERE [Id] = 1
         VALID FROM '2099-01-01T00:00:00Z'",
    )
    .await?;
    shop.execute(
        "CANCEL VERSION AT '2099-01-01T00:00:00Z' FROM [Fixture].[Rates]
         WHERE [Id] = 1",
    )
    .await?;
    println!("called off, the rate ending in 2099");
    shop.close().await?;
    Ok(())
}
```

It prints:

```text
called off, the rate ending in 2099
```
